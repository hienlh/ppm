//! Processes on this machine: the details of one, and the guarded kill and signal.
//!
//! The table is read from `/proc` on every request. A kill or signal never trusts what the caller saw: it reads the table again, checks
//! the start time the caller claims, then asks the guard about the *fresh* name before anything is sent.
use super::appearance::js_trim;
use super::not_found;
use crate::api::{bad, ok, Failure, Reply};
use crate::Server;
use axum::{
    body::Bytes,
    extract::Path,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use regex::Regex;
use rustix::process::{kill_process, test_kill_process, Pid, Signal};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/system/resources/process/{pid}", get(details))
        .route("/api/system/resources/kill", post(kill))
        .route("/api/system/resources/signal", post(signal))
}

const SIGNALS: [&str; 8] = ["TERM", "KILL", "STOP", "CONT", "HUP", "INT", "USR1", "USR2"];
const POSIX_CRITICAL: [&str; 5] = ["launchd", "kernel_task", "systemd", "init", "sshd"];
const IDENTITY_TOLERANCE_MS: i64 = 2000;
const GRACE: Duration = Duration::from_millis(3000);

// ---- the process table

#[derive(Clone)]
pub(crate) struct Row {
    pub(crate) pid: i64,
    pub(crate) ppid: i64,
    pub(crate) name: String,
    pub(crate) command: Option<String>,
    pub(crate) started_at: i64,
}

fn read(path: &str) -> Option<String> {
    std::fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// `/proc/<pid>/stat` split on the last `)`: the name, then the fields from the state on.
fn stat_of(pid: i64) -> Option<(String, Vec<String>)> {
    let text = read(&format!("/proc/{pid}/stat"))?;
    let (open, close) = (text.find('(')?, text.rfind(')')?);
    if close < open {
        return None;
    }
    let fields = text[close + 1..].split_whitespace().map(str::to_string).collect();
    Some((text[open + 1..close].to_string(), fields))
}

fn boot_ms() -> Option<i64> {
    let stat = read("/proc/stat")?;
    let line = stat.lines().find(|l| l.starts_with("btime"))?;
    line.split_whitespace().nth(1)?.parse::<i64>().ok().map(|s| s * 1000)
}

fn table() -> Vec<Row> {
    let boot = boot_ms().unwrap_or(0);
    let mut rows = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc") else { return rows };
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<i64>() else { continue };
        let Some((comm, fields)) = stat_of(pid) else { continue };
        let Some(ppid) = fields.get(1).and_then(|f| f.parse::<i64>().ok()) else { continue };
        let start_ticks = fields.get(19).and_then(|f| f.parse::<f64>().ok()).unwrap_or(0.0);
        let args = read(&format!("/proc/{pid}/cmdline")).map(|c| c.split('\0').filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")).unwrap_or_default();
        rows.push(Row {
            pid,
            ppid,
            name: comm,
            command: (!args.is_empty()).then_some(args),
            started_at: if boot > 0 { (boot as f64 + start_ticks / 100.0 * 1000.0).round() as i64 } else { 0 },
        });
    }
    rows
}

pub(crate) struct Maps {
    pub(crate) by_pid: HashMap<i64, Row>,
}

impl Maps {
    pub(crate) fn of(rows: Vec<Row>) -> Maps {
        let mut by_pid = HashMap::new();
        for row in rows {
            by_pid.entry(row.pid).or_insert(row);
        }
        Maps { by_pid }
    }
    fn started(&self, pid: i64) -> Option<i64> {
        self.by_pid.get(&pid).map(|r| r.started_at)
    }
    fn ppid(&self, pid: i64) -> Option<i64> {
        self.by_pid.get(&pid).map(|r| r.ppid)
    }
}

/// A parent cannot have started after its child; an unknown (0) start time proves nothing.
fn plausible(parent: Option<i64>, child: Option<i64>) -> bool {
    match (parent, child) {
        (Some(p), Some(c)) if p != 0 && c != 0 => p <= c,
        _ => true,
    }
}

fn is_ancestor_of(target: i64, pid: i64, maps: &Maps) -> bool {
    let mut seen: HashSet<i64> = HashSet::from([pid]);
    let mut cur = pid;
    loop {
        let Some(parent) = maps.ppid(cur) else { return false };
        if parent < 0 || seen.contains(&parent) || !plausible(maps.started(parent), maps.started(cur)) {
            return false;
        }
        if parent == target {
            return true;
        }
        seen.insert(parent);
        cur = parent;
    }
}

pub(crate) fn descendants(root: i64, maps: &Maps) -> HashSet<i64> {
    let mut children: HashMap<i64, Vec<i64>> = HashMap::new();
    for (pid, row) in &maps.by_pid {
        children.entry(row.ppid).or_default().push(*pid);
    }
    let mut out = HashSet::new();
    let mut seen: HashSet<i64> = HashSet::from([root]);
    let mut queue = VecDeque::from([root]);
    while let Some(cur) = queue.pop_front() {
        for child in children.get(&cur).into_iter().flatten() {
            if seen.contains(child) || !plausible(maps.started(cur), maps.started(*child)) {
                continue;
            }
            seen.insert(*child);
            out.insert(*child);
            queue.push_back(*child);
        }
    }
    out
}

/// `pid` and everything below it by parent links, parents first.
fn tree_of(root: i64) -> Vec<i64> {
    let mut children: HashMap<i64, Vec<i64>> = HashMap::new();
    for row in table() {
        children.entry(row.ppid).or_default().push(row.pid);
    }
    let mut seen: HashSet<i64> = HashSet::from([root]);
    let mut order = vec![root];
    let mut queue = VecDeque::from([root]);
    while let Some(cur) = queue.pop_front() {
        for child in children.get(&cur).into_iter().flatten() {
            if seen.insert(*child) {
                order.push(*child);
                queue.push_back(*child);
            }
        }
    }
    order
}

/// The processes the guard never lets go: this server, and the parent it was started by while that is alive.
pub(crate) fn protected(maps: &Maps) -> HashSet<i64> {
    let me = std::process::id() as i64;
    let mut pids = HashSet::from([me]);
    let parent = maps.ppid(me).unwrap_or(0);
    if parent > 0 && maps.by_pid.contains_key(&parent) {
        pids.insert(parent);
    }
    pids
}

/// The guard's verdict, the same one for a kill and a signal; Err carries the reason.
pub(crate) fn allowed(pid: i64, name: &str, tree: bool, maps: &Maps) -> Result<(), String> {
    let protected = protected(maps);
    if pid <= 0 {
        return Err("Invalid PID".into());
    }
    if protected.contains(&pid) {
        return Err(format!("{name} is a PPM process and cannot be ended"));
    }
    if pid <= 1 {
        return Err("Cannot kill init".into());
    }
    if POSIX_CRITICAL.contains(&name.to_lowercase().as_str()) {
        return Err(format!("{name} is an OS-critical process"));
    }
    for p in &protected {
        if is_ancestor_of(pid, *p, maps) {
            return Err(format!("Ending {name} would also end the PPM server"));
        }
    }
    if tree {
        let below = descendants(pid, maps);
        if protected.iter().any(|p| below.contains(p)) {
            return Err("Ending this process tree would also end PPM".into());
        }
    }
    Ok(())
}

fn normal(name: &str) -> String {
    let t = name.trim().to_lowercase();
    t.strip_suffix(".exe").map(str::to_string).unwrap_or(t)
}

/// A chat's AI provider: a direct child of this server that is the Claude CLI or `codex`.
fn provider_pids(maps: &Maps) -> HashSet<i64> {
    static COMMAND: OnceLock<Regex> = OnceLock::new();
    let command = COMMAND.get_or_init(|| Regex::new(r"(?i)claude-agent-sdk[\\/]+cli\.js|@anthropic-ai[\\/]+claude-code|@openai[\\/]+codex").expect("pattern"));
    let me = std::process::id() as i64;
    maps.by_pid
        .values()
        .filter(|r| r.ppid == me && (matches!(normal(&r.name).as_str(), "claude" | "codex") || r.command.as_deref().is_some_and(|c| command.is_match(c))))
        .map(|r| r.pid)
        .collect()
}

// ---- request parsing shared by kill and signal

fn refusal(headers: &HeaderMap) -> Option<&'static str> {
    let content_type = headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !content_type.to_lowercase().starts_with("application/json") {
        return Some("Content-Type must be application/json");
    }
    if headers.get("x-ppm-request").and_then(|v| v.to_str().ok()) != Some("1") {
        return Some("Missing X-PPM-Request header");
    }
    None
}

struct Request {
    pid: i64,
    started_at: f64,
    tree: bool,
    expect: Option<String>,
    signal: Option<String>,
}

fn whole(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite() && n.fract() == 0.0)
}

fn parse(body: &Value, with_signal: bool) -> Option<Request> {
    let b = body.as_object()?;
    let pid = whole(b.get("pid")?).filter(|n| *n > 0.0)?;
    let started_at = b.get("startedAt")?.as_f64().filter(|n| n.is_finite() && *n >= 0.0)?;
    let tree = match b.get("tree") {
        None => false,
        Some(Value::Bool(t)) => *t,
        Some(_) => return None,
    };
    let signal = if with_signal {
        let s = b.get("signal")?.as_str()?;
        if !SIGNALS.contains(&s) {
            return None;
        }
        Some(s.to_string())
    } else {
        None
    };
    let expect = match b.get("expectName") {
        None => None,
        Some(Value::String(s)) => {
            let name = js_trim(s);
            if name.is_empty() || super::appearance::utf16_len(name) > 256 {
                return None;
            }
            Some(name.to_string())
        }
        Some(_) => return None,
    };
    Some(Request { pid: pid as i64, started_at, tree, expect, signal })
}

fn answer(status: StatusCode, message: impl Into<String>) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"ok": false, "error": message.into()})))
}

/// Everything a kill and a signal check before sending anything; Ok carries the fresh name.
fn vet(req: &Request, ai_chat: bool) -> Result<(String, Maps), (StatusCode, Json<Value>)> {
    let maps = Maps::of(table());
    let Some(live) = maps.by_pid.get(&req.pid).cloned() else { return Err(answer(StatusCode::NOT_FOUND, format!("PID {} is no longer running", req.pid))) };
    let claimed = req.started_at as i64;
    if claimed != 0 && live.started_at != 0 && (claimed - live.started_at).abs() > IDENTITY_TOLERANCE_MS {
        return Err(answer(StatusCode::CONFLICT, format!("PID {} was recycled — refresh and try again", req.pid)));
    }
    if let Some(expected) = &req.expect {
        if normal(expected) != normal(&live.name) {
            return Err(answer(StatusCode::CONFLICT, format!("PID {} is \"{}\", not \"{expected}\" — nothing was done", live.pid, live.name)));
        }
    }
    if ai_chat {
        let providers = provider_pids(&maps);
        let hit = if providers.contains(&live.pid) { Some(live.pid) } else if req.tree { descendants(live.pid, &maps).into_iter().find(|p| providers.contains(p)) } else { None };
        if let Some(hit) = hit {
            let what = if hit == live.pid { format!("{} (PID {}) is", live.name, live.pid) } else { format!("this process tree holds PID {hit}, which is") };
            return Err(answer(StatusCode::FORBIDDEN, format!("{what} a chat's AI provider; ending it would cut that chat's turn off — use chat_stop to stop a chat.")));
        }
    }
    if let Err(reason) = allowed(live.pid, &live.name, req.tree, &maps) {
        return Err(answer(StatusCode::FORBIDDEN, reason));
    }
    Ok((live.name, maps))
}

fn send(pid: i64, signal: Signal) -> Result<(), String> {
    let target = Pid::from_raw(pid as i32).ok_or_else(|| format!("Invalid PID {pid}"))?;
    kill_process(target, signal).map_err(|e| e.to_string())
}

fn alive(pid: i64) -> bool {
    Pid::from_raw(pid as i32).is_some_and(|p| test_kill_process(p).is_ok())
}

fn signal_of(name: &str) -> Signal {
    match name {
        "TERM" => Signal::TERM,
        "KILL" => Signal::KILL,
        "STOP" => Signal::STOP,
        "CONT" => Signal::CONT,
        "HUP" => Signal::HUP,
        "INT" => Signal::INT,
        "USR1" => Signal::USR1,
        _ => Signal::USR2,
    }
}

/// Never init and never this server, whatever the caller passes.
fn killable(pids: &[i64]) -> Vec<i64> {
    pids.iter().copied().filter(|p| *p > 1 && *p != std::process::id() as i64).collect()
}

async fn kill(headers: HeaderMap, body: Bytes) -> (StatusCode, Json<Value>) {
    if let Some(message) = refusal(&headers) {
        return answer(StatusCode::BAD_REQUEST, message);
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(&body) else { return answer(StatusCode::BAD_REQUEST, "Invalid JSON body") };
    let Some(req) = parse(&parsed, false) else {
        return answer(StatusCode::BAD_REQUEST, "Body must be {pid: positive integer, startedAt: epoch ms, tree?: boolean, expectName?: string}");
    };
    let ai_chat = headers.get("x-ppm-ai-chat").and_then(|v| v.to_str().ok()) == Some("1");
    if let Err(refused) = vet(&req, ai_chat) {
        return refused;
    }
    let result = if req.tree {
        // Listed before anything is signalled: once the root dies its children are no longer found below it.
        let pids = tree_of(req.pid);
        let targets = killable(&pids);
        for p in targets.iter().rev() {
            let _ = send(*p, Signal::TERM);
        }
        let deadline = Instant::now() + GRACE;
        while Instant::now() < deadline && targets.iter().any(|p| alive(*p)) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for p in targets.iter().rev() {
            let _ = send(*p, Signal::KILL);
        }
        json!({"pid": req.pid, "tree": true, "method": "signal", "killed": pids})
    } else {
        if let Err(e) = send(req.pid, Signal::TERM) {
            return answer(StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to end PID {}: {e}", req.pid));
        }
        let deadline = Instant::now() + GRACE;
        while Instant::now() < deadline && alive(req.pid) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if alive(req.pid) {
            let _ = send(req.pid, Signal::KILL);
        }
        json!({"pid": req.pid, "tree": false, "method": "signal", "killed": [req.pid]})
    };
    (StatusCode::OK, ok(result))
}

async fn signal(headers: HeaderMap, body: Bytes) -> (StatusCode, Json<Value>) {
    if let Some(message) = refusal(&headers) {
        return answer(StatusCode::BAD_REQUEST, message);
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(&body) else { return answer(StatusCode::BAD_REQUEST, "Invalid JSON body") };
    let Some(req) = parse(&parsed, true) else {
        return answer(StatusCode::BAD_REQUEST, format!("Body must be {{pid, startedAt, signal: one of {}, tree?, expectName?}}", SIGNALS.join("|")));
    };
    let ai_chat = headers.get("x-ppm-ai-chat").and_then(|v| v.to_str().ok()) == Some("1");
    if let Err(refused) = vet(&req, ai_chat) {
        return refused;
    }
    let name = req.signal.clone().unwrap_or_default();
    let sig = signal_of(&name);
    let signalled: Vec<i64> = if req.tree {
        let mut sent = Vec::new();
        // Children first, so a parent cannot start a replacement during the sweep. A process that already went is simply not listed.
        for p in tree_of(req.pid).into_iter().rev() {
            if p > 0 && send(p, sig).is_ok() {
                sent.push(p);
            }
        }
        sent.reverse();
        sent
    } else {
        if let Err(e) = send(req.pid, sig) {
            return answer(StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to signal PID {}: {e}", req.pid));
        }
        vec![req.pid]
    };
    (StatusCode::OK, ok(json!({"pid": req.pid, "signal": name, "tree": req.tree, "method": "signal", "signalled": signalled})))
}

// ---- the details of one

const STATES: [(&str, &str); 10] = [
    ("R", "Running"),
    ("S", "Sleeping"),
    ("D", "Uninterruptible sleep"),
    ("Z", "Zombie"),
    ("T", "Stopped"),
    ("t", "Tracing stop"),
    ("X", "Dead"),
    ("I", "Idle"),
    ("W", "Paging"),
    ("K", "Wakekill"),
];

/// `redactSecrets`: the same rules, in the same order, as the reference's shared redactor.
pub(crate) fn redact_secrets(text: &str) -> String {
    static RULES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        [
            (r"(?i)Token:\s*\S+", "Token: [REDACTED]"),
            (r"(?i)Bearer\s+\S+", "Bearer [REDACTED]"),
            (r#"(?i)password['":\s]+\S+"#, "password: [REDACTED]"),
            (r#"(?i)api[_-]?key['":\s]+\S+"#, "api_key: [REDACTED]"),
            (r"(?i)ANTHROPIC_API_KEY=\S+", "ANTHROPIC_API_KEY=[REDACTED]"),
            (r#"(?i)secret['":\s]+\S+"#, "secret: [REDACTED]"),
            (r"(?i)((?:token|api[_-]?key|secret|password)=)\S+", "${1}[REDACTED]"),
            (r"(?i)(--?(?:token|api[_-]?key|secret|password)\s+)\S+", "${1}[REDACTED]"),
            (r"(://[^/\s:@]+:)[^@\s]+@", "${1}[REDACTED]@"),
            (r"(\d{6,}):[A-Za-z0-9_-]{30,}", "${1}:[REDACTED]"),
            (r#"(?i)(publish to ")[^"]*""#, "${1}[topic]\""),
            (r"\bs[0-9a-f]{32}\b", "[stream]"),
        ]
        .into_iter()
        .map(|(pattern, with)| (Regex::new(pattern).expect("pattern"), with))
        .collect()
    });
    let mut out = text.to_string();
    for (re, with) in rules {
        out = re.replace_all(&out, *with).into_owned();
    }
    out
}

fn details_of(pid: i64) -> Option<Value> {
    let (comm, fields) = stat_of(pid)?;
    let ppid = fields.get(1)?.parse::<i64>().ok()?;
    let status = read(&format!("/proc/{pid}/status"));
    let line = |key: &str| status.as_deref().and_then(|s| s.lines().find_map(|l| l.strip_prefix(key))).map(str::to_string);
    let name = line("Name:").map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or(comm);
    let uid = line("Uid:").and_then(|l| l.split_whitespace().next().and_then(|u| u.parse::<i64>().ok()));
    let user = uid.and_then(|uid| read("/etc/passwd").and_then(|p| p.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() > 2 && f[2].parse::<i64>().ok() == Some(uid)).then(|| f[0].to_string())
    })));
    let started = match (boot_ms(), fields.get(19).and_then(|f| f.parse::<f64>().ok())) {
        (Some(boot), Some(ticks)) => ((boot as f64 / 1000.0 + ticks / 100.0) * 1000.0).round() as i64,
        _ => 0,
    };
    let argv = read(&format!("/proc/{pid}/cmdline")).unwrap_or_default().split('\0').filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    let link = |what: &str| std::fs::read_link(format!("/proc/{pid}/{what}")).ok().map(|p| p.to_string_lossy().into_owned());
    let state = fields.first().filter(|s| !s.is_empty()).map(|code| STATES.iter().find(|(c, _)| c == code).map_or(code.clone(), |(c, word)| format!("{c} ({word})")));
    let number = |i: usize| fields.get(i).and_then(|f| f.parse::<i64>().ok());
    let cgroup = read(&format!("/proc/{pid}/cgroup")).and_then(|text| {
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        let chosen = lines.iter().find(|l| l.starts_with("0::")).map(|l| l[3..].to_string());
        if let Some(path) = chosen {
            return Some(path).filter(|p| !p.is_empty());
        }
        let line = lines.iter().find(|l| l.contains(":name=systemd:")).or(lines.first())?;
        let first = line.find(':')?;
        let second = line[first + 1..].find(':')? + first + 1;
        Some(line[second + 1..].to_string()).filter(|p| !p.is_empty())
    });
    Some(json!({
        "pid": pid, "ppid": ppid, "name": name, "startedAt": started,
        "command": if argv.is_empty() { Value::Null } else { json!(redact_secrets(&argv)) },
        "exe": link("exe"), "cwd": link("cwd"), "user": user, "state": state,
        "threads": number(17), "nice": number(16), "cgroup": cgroup,
    }))
}

async fn details(Path(raw): Path<String>) -> Reply {
    let pid = raw.parse::<f64>().ok().filter(|n| raw.bytes().all(|b| b.is_ascii_digit()) && !raw.is_empty() && *n > 0.0);
    let Some(pid) = pid else { return Err(bad("PID must be a positive integer")) };
    let pid = pid as i64;
    match tokio::task::spawn_blocking(move || details_of(pid)).await {
        Ok(Some(found)) => Ok(ok(found)),
        _ => Err(not_found(format!("PID {pid} is no longer running"))),
    }
}

#[allow(dead_code)]
fn unused() -> Failure {
    Failure(StatusCode::OK, String::new())
}
