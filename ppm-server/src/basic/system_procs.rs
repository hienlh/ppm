//! Processes on this machine: the details of one, and the guarded kill and signal.
//!
//! The table is read live on every request (`/proc` on Linux, `NtQuerySystemInformation(5)` on Windows).
//! A kill or signal never trusts what the caller saw: it reads the table again, checks the start time
//! the caller claims, then asks the guard about the *fresh* name before anything is sent.
use super::appearance::js_trim;
#[cfg_attr(windows, allow(unused_imports))]
use super::not_found;
use crate::api::{bad, ok, Failure, Reply};
use crate::metrics_full::{current_platform, supported_signals, win_collect::strip_executable_extension};
use crate::Server;
use super::protected_pids::{resolve_protected_pids, Input, ProtectedPids};
use axum::{
    body::Bytes,
    extract::Path,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;
#[cfg(not(windows))]
use std::time::{Duration, Instant};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/system/resources/process/{pid}", get(details))
        .route("/api/system/resources/kill", post(kill))
        .route("/api/system/resources/signal", post(signal))
}

const SIGNALS: [&str; 8] = ["TERM", "KILL", "STOP", "CONT", "HUP", "INT", "USR1", "USR2"];
const POSIX_CRITICAL: [&str; 5] = ["launchd", "kernel_task", "systemd", "init", "sshd"];
/// Matches `WINDOWS_CRITICAL_NAMES` in `kill-guard.ts` (`explorer` is deliberately killable).
const WINDOWS_CRITICAL: [&str; 13] = [
    "system",
    "registry",
    "memory compression",
    "secure system",
    "smss",
    "csrss",
    "wininit",
    "winlogon",
    "services",
    "lsass",
    "lsaiso",
    "svchost",
    "dwm",
];
const IDENTITY_TOLERANCE_MS: i64 = 2000;
#[cfg(not(windows))]
const GRACE: Duration = Duration::from_millis(3000);

// ---- the process table

#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub(crate) pid: i64,
    pub(crate) ppid: i64,
    pub(crate) name: String,
    pub(crate) command: Option<String>,
    /// Exact 100 ns Windows `FILETIME` creation ticks; 0 on non-Windows or when unknown.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) create_time_100ns: u64,
    pub(crate) started_at: i64,
}

#[cfg(not(windows))]
fn read(path: &str) -> Option<String> {
    std::fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// `/proc/<pid>/stat` split on the last `)`: the name, then the fields from the state on.
#[cfg(not(windows))]
fn stat_of(pid: i64) -> Option<(String, Vec<String>)> {
    let text = read(&format!("/proc/{pid}/stat"))?;
    let (open, close) = (text.find('(')?, text.rfind(')')?);
    if close < open {
        return None;
    }
    let fields = text[close + 1..].split_whitespace().map(str::to_string).collect();
    Some((text[open + 1..close].to_string(), fields))
}

#[cfg(not(windows))]
fn boot_ms() -> Option<i64> {
    let stat = read("/proc/stat")?;
    let line = stat.lines().find(|l| l.starts_with("btime"))?;
    line.split_whitespace().nth(1)?.parse::<i64>().ok().map(|s| s * 1000)
}

#[cfg(not(windows))]
fn table(_ai_chat: bool) -> Vec<Row> {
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
            create_time_100ns: 0,
            started_at: if boot > 0 { (boot as f64 + start_ticks / 100.0 * 1000.0).round() as i64 } else { 0 },
        });
    }
    rows
}

#[cfg(windows)]
fn table(ai_chat: bool) -> Vec<Row> {
    let Some(list) = crate::metrics_full::win_collect::read_windows_full_process_list() else {
        return Vec::new();
    };
    let me = std::process::id() as i64;
    list.into_iter()
        .map(|p| {
            // Only AI-chat requests inspect `command` (for direct child chat providers).
            let command = if ai_chat && p.ppid == me {
                u32::try_from(p.pid)
                    .ok()
                    .and_then(|pid| {
                        crate::metrics_full::win_collect::read_process_command_line(
                            pid,
                            p.create_time_100ns,
                        )
                    })
            } else {
                None
            };
            Row {
                pid: p.pid,
                ppid: p.ppid,
                name: p.name,
                command,
                create_time_100ns: p.create_time_100ns,
                started_at: p.started_at,
            }
        })
        .collect()
}

#[derive(Debug)]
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
#[cfg(not(windows))]
fn tree_of(root: i64) -> Vec<i64> {
    let mut children: HashMap<i64, Vec<i64>> = HashMap::new();
    for row in table(false) {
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

/// Where the guard reads PPM's other processes from: the PPM folder's `status.json` (supervisor, edge, share host,
/// tunnels) and the preview tunnels this server spawned. Installed once at server start; empty (self and parent
/// only) until then.
#[derive(Clone, Default)]
pub(crate) struct ProtectSources {
    home: Option<std::path::PathBuf>,
    tunnels: Option<crate::network::tunnel_spawn::ActiveTunnels>,
}

impl ProtectSources {
    pub(crate) fn new(home: std::path::PathBuf, tunnels: crate::network::tunnel_spawn::ActiveTunnels) -> Self {
        Self { home: Some(home), tunnels: Some(tunnels) }
    }
}

static PROTECT_SOURCES: std::sync::Mutex<Option<ProtectSources>> = std::sync::Mutex::new(None);

pub(crate) fn install_protect_sources(sources: ProtectSources) {
    *PROTECT_SOURCES.lock().unwrap_or_else(|e| e.into_inner()) = Some(sources);
}

/// The processes the guard never lets go (`resolveProtectedPids`): this server, the supervisor from `status.json`
/// while it is alive and a PPM image, else the parent it was started by while that is alive and started no later than
/// this server (guarding against reused Windows PPIDs), plus the edge, share host, tunnels and preview tunnels.
pub(crate) fn protected_pids(maps: &Maps) -> ProtectedPids {
    let sources = PROTECT_SOURCES.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let status = sources.home.as_deref().map_or_else(|| json!({}), crate::network::supervisor_state::read_status);
    let port_tunnels: Vec<i64> = sources
        .tunnels
        .as_ref()
        .map(|t| t.snapshot().into_iter().map(|i| i64::from(i.pid)).collect())
        .unwrap_or_default();
    let me = std::process::id() as i64;
    let ppid = maps.ppid(me).unwrap_or(0);
    let parent = if maps.by_pid.contains_key(&ppid) && plausible(maps.started(ppid), maps.started(me)) { ppid } else { 0 };
    resolve_protected_pids(&Input {
        status: &status,
        self_pid: me,
        parent_pid: parent,
        port_tunnel_pids: &port_tunnels,
        is_alive: &|pid| maps.by_pid.contains_key(&pid),
        name_of: &|pid| maps.by_pid.get(&pid).map(|r| normal(&r.name)),
    })
}

pub(crate) fn protected(maps: &Maps) -> HashSet<i64> {
    protected_pids(maps).pids
}

/// The guard's verdict for an explicit platform and protected set (`checkKillAllowed` in `kill-guard.ts`).
pub(crate) fn allowed_for_platform(
    pid: i64,
    name: &str,
    tree: bool,
    maps: &Maps,
    platform: &str,
    protected_pids: &HashSet<i64>,
) -> Result<(), String> {
    if pid <= 0 {
        return Err("Invalid PID".into());
    }
    if protected_pids.contains(&pid) {
        return Err(format!("{name} is a PPM process and cannot be ended"));
    }
    if platform == "win32" {
        if pid == 4 {
            return Err("Cannot kill an OS kernel process".into());
        }
        if WINDOWS_CRITICAL.contains(&normal(name).as_str()) {
            return Err(format!("{name} is an OS-critical process"));
        }
    } else {
        if pid <= 1 {
            return Err("Cannot kill init".into());
        }
        if POSIX_CRITICAL.contains(&name.to_lowercase().as_str()) {
            return Err(format!("{name} is an OS-critical process"));
        }
    }
    for p in protected_pids {
        if is_ancestor_of(pid, *p, maps) {
            return Err(format!("Ending {name} would also end the PPM server"));
        }
    }
    if tree {
        let below = descendants(pid, maps);
        if protected_pids.iter().any(|p| below.contains(p)) {
            return Err("Ending this process tree would also end PPM".into());
        }
    }
    Ok(())
}

/// The guard's verdict, the same one for a kill and a signal; Err carries the reason.
pub(crate) fn allowed(pid: i64, name: &str, tree: bool, maps: &Maps) -> Result<(), String> {
    let protected_pids = protected(maps);
    allowed_for_platform(pid, name, tree, maps, current_platform(), &protected_pids)
}

/// Matches `normalizeProcessName` in `chat-provider-pids.ts`: trims, strips Windows executable
/// extensions (`.exe`, `.com`, `.scr`, `.bat`, `.cmd`), and lowercases.
fn normal(name: &str) -> String {
    strip_executable_extension(name.trim()).to_lowercase()
}

fn check_signal_supported(signal: &str, platform: &str) -> Result<(), String> {
    if supported_signals(platform).contains(&signal) {
        Ok(())
    } else {
        Err(format!("This host cannot deliver SIG{signal}"))
    }
}

fn supports_process_details(platform: &str) -> bool {
    platform != "win32"
}

fn parse_details_request(raw: &str, platform: &str) -> Result<i64, Failure> {
    let pid = raw
        .parse::<f64>()
        .ok()
        .filter(|n| raw.bytes().all(|b| b.is_ascii_digit()) && !raw.is_empty() && *n > 0.0);
    let Some(pid) = pid else {
        return Err(bad("PID must be a positive integer"));
    };
    if !supports_process_details(platform) {
        return Err(Failure(
            StatusCode::NOT_IMPLEMENTED,
            "PPM cannot read process details on this host yet".into(),
        ));
    }
    Ok(pid as i64)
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

/// Everything a kill and a signal check before sending anything; Ok carries the fresh live row.
fn vet(req: &Request, ai_chat: bool) -> Result<(Row, Maps), (StatusCode, Json<Value>)> {
    let maps = Maps::of(table(ai_chat));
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
    Ok((live, maps))
}

#[cfg(not(windows))]
fn send(pid: i64, signal_name: &str) -> Result<(), String> {
    let target =
        crate::platform::ProcessId::from_i64(pid).ok_or_else(|| format!("Invalid PID {pid}"))?;
    crate::platform::send_named_signal(target, signal_name).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn alive(pid: i64) -> bool {
    crate::platform::ProcessId::from_i64(pid).is_some_and(crate::platform::pid_is_alive)
}

/// Never init and never this server, whatever the caller passes.
#[cfg(not(windows))]
fn killable(pids: &[i64]) -> Vec<i64> {
    pids.iter().copied().filter(|p| *p > 1 && *p != std::process::id() as i64).collect()
}

/// Ends a vetted Windows process (and optionally its creation-time-verified lineage subtree)
/// strictly through a pinned root handle + `verified_descendant_targets`. Never reopens the root
/// PID after pinning and never terminates any PID whose creation ticks fail to match.
#[cfg(windows)]
fn execute_windows_terminate(
    live: &Row,
    tree: bool,
    maps: &Maps,
    action: &str,
) -> Result<Vec<i64>, (StatusCode, Json<Value>)> {
    use crate::terminal::proc_id::win::PinnedProcess;
    use crate::win_proc_tree::lineage::{verified_descendant_targets, ProcInfo};

    let Ok(root_pid) = u32::try_from(live.pid) else {
        return Err(answer(StatusCode::BAD_REQUEST, "Invalid PID"));
    };
    if live.create_time_100ns == 0 {
        return Err(answer(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to {action} PID {}: could not verify process creation time", live.pid),
        ));
    }
    let pinned = match PinnedProcess::open(root_pid, false) {
        Ok(p) => p,
        Err(e) if e.raw_os_error() == Some(87) => {
            return Err(answer(
                StatusCode::NOT_FOUND,
                format!("PID {} is no longer running", live.pid),
            ));
        }
        Err(e) => {
            return Err(answer(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to {action} PID {}: {e}", live.pid),
            ));
        }
    };
    if pinned.creation_time_100ns() != Some(live.create_time_100ns) {
        return Err(answer(
            StatusCode::CONFLICT,
            format!("PID {} was recycled — refresh and try again", live.pid),
        ));
    }

    let mut terminated_children = Vec::new();
    if tree {
        // Hold `pinned` open throughout snapshot + descendant termination so `root_pid` cannot be
        // reused while walking its lineage.
        let mut protect_set: HashSet<u32> = protected(maps)
            .into_iter()
            .filter_map(|p| u32::try_from(p).ok())
            .collect();
        protect_set.insert(4);
        for row in maps.by_pid.values() {
            if WINDOWS_CRITICAL.contains(&normal(&row.name).as_str()) {
                if let Ok(p) = u32::try_from(row.pid) {
                    protect_set.insert(p);
                }
            }
        }
        if let Some(fresh) = crate::metrics_full::win_collect::read_windows_full_process_list() {
            let mut proc_map: HashMap<u32, ProcInfo> = HashMap::with_capacity(fresh.len());
            for entry in fresh {
                let Ok(pid) = u32::try_from(entry.pid) else { continue };
                let ppid = u32::try_from(entry.ppid).unwrap_or(0);
                if WINDOWS_CRITICAL.contains(&normal(&entry.name).as_str()) {
                    protect_set.insert(pid);
                }
                proc_map.insert(
                    pid,
                    ProcInfo {
                        ppid,
                        ticks: if entry.create_time_100ns > 0 {
                            entry.create_time_100ns.to_string()
                        } else {
                            String::new()
                        },
                    },
                );
            }
            let protect_vec: Vec<u32> = protect_set.into_iter().collect();
            let descendants = verified_descendant_targets(
                root_pid,
                Some(live.create_time_100ns),
                Some(&proc_map),
                &protect_vec,
                std::process::id(),
            );
            for (child_pid, child_ticks) in descendants.into_iter().rev() {
                if PinnedProcess::terminate_if_matches(child_pid, child_ticks) {
                    terminated_children.push(i64::from(child_pid));
                }
            }
            terminated_children.reverse();
        }
    }

    if let Err(e) = pinned.terminate_checked() {
        return Err(answer(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to {action} PID {}: {e}", live.pid),
        ));
    }

    let mut out = Vec::with_capacity(1 + terminated_children.len());
    out.push(live.pid);
    out.extend(terminated_children);
    Ok(out)
}

async fn kill(headers: HeaderMap, ext: axum::http::Extensions, body: Bytes) -> (StatusCode, Json<Value>) {
    if let Some(message) = refusal(&headers) {
        return answer(StatusCode::BAD_REQUEST, message);
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(&body) else { return answer(StatusCode::BAD_REQUEST, "Invalid JSON body") };
    let Some(req) = parse(&parsed, false) else {
        return answer(StatusCode::BAD_REQUEST, "Body must be {pid: positive integer, startedAt: epoch ms, tree?: boolean, expectName?: string}");
    };
    let ai_chat = crate::chat_cli_token::from_ai_chat(&headers, &ext);

    #[cfg(windows)]
    {
        let tree = req.tree;
        let pid = req.pid;
        let outcome = tokio::task::spawn_blocking(move || {
            let (live, maps) = vet(&req, ai_chat)?;
            execute_windows_terminate(&live, req.tree, &maps, "end")
        })
        .await;
        return match outcome {
            Ok(Ok(killed)) => (
                StatusCode::OK,
                ok(json!({"pid": pid, "tree": tree, "method": "signal", "killed": killed})),
            ),
            Ok(Err(refused)) => refused,
            Err(e) => answer(StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to end PID {pid}: {e}")),
        };
    }

    #[cfg(not(windows))]
    {
        if let Err(refused) = vet(&req, ai_chat) {
            return refused;
        }
        let result = if req.tree {
            // Listed before anything is signalled: once the root dies its children are no longer found below it.
            let pids = tree_of(req.pid);
            let targets = killable(&pids);
            for p in targets.iter().rev() {
                let _ = send(*p, "TERM");
            }
            let deadline = Instant::now() + GRACE;
            while Instant::now() < deadline && targets.iter().any(|p| alive(*p)) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            for p in targets.iter().rev() {
                let _ = send(*p, "KILL");
            }
            json!({"pid": req.pid, "tree": true, "method": "signal", "killed": pids})
        } else {
            if let Err(e) = send(req.pid, "TERM") {
                return answer(StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to end PID {}: {e}", req.pid));
            }
            let deadline = Instant::now() + GRACE;
            while Instant::now() < deadline && alive(req.pid) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if alive(req.pid) {
                let _ = send(req.pid, "KILL");
            }
            json!({"pid": req.pid, "tree": false, "method": "signal", "killed": [req.pid]})
        };
        (StatusCode::OK, ok(result))
    }
}

async fn signal(headers: HeaderMap, ext: axum::http::Extensions, body: Bytes) -> (StatusCode, Json<Value>) {
    if let Some(message) = refusal(&headers) {
        return answer(StatusCode::BAD_REQUEST, message);
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(&body) else { return answer(StatusCode::BAD_REQUEST, "Invalid JSON body") };
    let Some(req) = parse(&parsed, true) else {
        return answer(StatusCode::BAD_REQUEST, format!("Body must be {{pid, startedAt, signal: one of {}, tree?, expectName?}}", SIGNALS.join("|")));
    };
    let name = req.signal.clone().unwrap_or_default();
    if let Err(msg) = check_signal_supported(&name, current_platform()) {
        return answer(StatusCode::BAD_REQUEST, msg);
    }
    let ai_chat = crate::chat_cli_token::from_ai_chat(&headers, &ext);

    #[cfg(windows)]
    {
        let tree = req.tree;
        let pid = req.pid;
        let outcome = tokio::task::spawn_blocking(move || {
            let (live, maps) = vet(&req, ai_chat)?;
            execute_windows_terminate(&live, req.tree, &maps, "signal")
        })
        .await;
        return match outcome {
            Ok(Ok(signalled)) => (
                StatusCode::OK,
                ok(json!({"pid": pid, "signal": name, "tree": tree, "method": "signal", "signalled": signalled})),
            ),
            Ok(Err(refused)) => refused,
            Err(e) => answer(StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to signal PID {pid}: {e}")),
        };
    }

    #[cfg(not(windows))]
    {
        if let Err(refused) = vet(&req, ai_chat) {
            return refused;
        }
        let signalled: Vec<i64> = if req.tree {
            let mut sent = Vec::new();
            // Children first, so a parent cannot start a replacement during the sweep. A process that already went is simply not listed.
            for p in tree_of(req.pid).into_iter().rev() {
                if p > 0 && send(p, &name).is_ok() {
                    sent.push(p);
                }
            }
            sent.reverse();
            sent
        } else {
            if let Err(e) = send(req.pid, &name) {
                return answer(StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to signal PID {}: {e}", req.pid));
            }
            vec![req.pid]
        };
        (StatusCode::OK, ok(json!({"pid": req.pid, "signal": name, "tree": req.tree, "method": "signal", "signalled": signalled})))
    }
}

// ---- the details of one

#[cfg(not(windows))]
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

/// macOS has no `/proc`: its Details come from `ps` and `lsof` (`readProcessDetailsDarwin`), so a live process is not
/// reported as gone.
#[cfg(not(windows))]
fn details_of(pid: i64) -> Option<Value> {
    if cfg!(target_os = "macos") {
        return super::process_details_darwin::read(pid, super::process_details_darwin::run);
    }
    details_from_proc(pid)
}

#[cfg(not(windows))]
fn details_from_proc(pid: i64) -> Option<Value> {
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
    let pid = parse_details_request(&raw, current_platform())?;
    #[cfg(windows)]
    {
        let _ = pid;
        Err(Failure(
            StatusCode::NOT_IMPLEMENTED,
            "PPM cannot read process details on this host yet".into(),
        ))
    }
    #[cfg(not(windows))]
    {
        match tokio::task::spawn_blocking(move || details_of(pid)).await {
            Ok(Some(found)) => Ok(ok(found)),
            _ => Err(not_found(format!("PID {pid} is no longer running"))),
        }
    }
}

#[allow(dead_code)]
fn unused() -> Failure {
    Failure(StatusCode::OK, String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: i64, ppid: i64, name: &str, started_at: i64) -> Row {
        Row {
            pid,
            ppid,
            name: name.into(),
            command: None,
            create_time_100ns: 0,
            started_at,
        }
    }

    #[test]
    fn windows_kill_guard_protects_pid4_and_critical_names_but_allows_explorer() {
        let maps = Maps::of(vec![
            row(4, 0, "System", 1),
            row(200, 4, "svchost", 2),
            row(300, 200, "explorer", 3),
            row(400, 300, "WindowsTerminal", 4),
            row(500, 400, "ppm-server", 5),
            row(600, 500, "node", 6),
        ]);
        let protected_pids = HashSet::from([500]);

        // PID 4 is refused as OS kernel process on Windows.
        assert_eq!(
            allowed_for_platform(4, "System", false, &maps, "win32", &protected_pids),
            Err("Cannot kill an OS kernel process".into())
        );
        // All 13 Windows critical names (case-insensitive, with or without .exe) are refused.
        for name in [
            "System",
            "Registry",
            "Memory Compression",
            "Secure System",
            "smss.exe",
            "CSRSS.EXE",
            "wininit",
            "winlogon",
            "services",
            "lsass.exe",
            "LsaIso",
            "svchost.exe",
            "dwm",
        ] {
            let err = allowed_for_platform(200, name, false, &maps, "win32", &protected_pids)
                .expect_err(name);
            assert_eq!(err, format!("{name} is an OS-critical process"));
        }
        // Explorer is deliberately killable on Windows (unless it is an ancestor of PPM!).
        let no_ppm = HashSet::from([9999]);
        assert_eq!(
            allowed_for_platform(300, "explorer", false, &maps, "win32", &no_ppm),
            Ok(())
        );
        assert_eq!(
            allowed_for_platform(300, "Explorer.exe", false, &maps, "win32", &no_ppm),
            Ok(())
        );
        // Explorer as ancestor of PPM server IS refused because ending it ends PPM.
        assert_eq!(
            allowed_for_platform(300, "explorer", false, &maps, "win32", &protected_pids),
            Err("Ending explorer would also end the PPM server".into())
        );
        // Tree kill reaching protected PPM server is refused.
        assert_eq!(
            allowed_for_platform(400, "WindowsTerminal", true, &maps, "win32", &protected_pids),
            Err("Ending WindowsTerminal would also end the PPM server".into())
        );
        // Ordinary non-ancestor child is allowed.
        assert_eq!(
            allowed_for_platform(600, "node", true, &maps, "win32", &protected_pids),
            Ok(())
        );
    }

    #[test]
    fn windows_signal_support_details_501_and_extension_normalization_match_ts_oracle() {
        assert_eq!(check_signal_supported("TERM", "win32"), Ok(()));
        assert_eq!(check_signal_supported("KILL", "win32"), Ok(()));
        for sig in ["STOP", "CONT", "HUP", "INT", "USR1", "USR2"] {
            assert_eq!(
                check_signal_supported(sig, "win32"),
                Err(format!("This host cannot deliver SIG{sig}"))
            );
            assert_eq!(check_signal_supported(sig, "linux"), Ok(()));
        }

        // Process details: invalid PID -> 400 on all platforms; valid PID -> 501 on win32.
        let bad_win = parse_details_request("abc", "win32").unwrap_err();
        assert_eq!(bad_win.0, StatusCode::BAD_REQUEST);
        assert_eq!(bad_win.1, "PID must be a positive integer");
        let zero_win = parse_details_request("0", "win32").unwrap_err();
        assert_eq!(zero_win.0, StatusCode::BAD_REQUEST);

        let win_501 = parse_details_request("1234", "win32").unwrap_err();
        assert_eq!(win_501.0, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(win_501.1, "PPM cannot read process details on this host yet");
        assert_eq!(parse_details_request("1234", "linux").unwrap(), 1234);

        // Extension normalization matches TS `stripExecutableExtension`.
        assert_eq!(normal("  Node.EXE "), "node");
        assert_eq!(normal("script.CMD"), "script");
        assert_eq!(normal("run.bat"), "run");
        assert_eq!(normal("tool.com"), "tool");
        assert_eq!(normal("saver.SCR"), "saver");
    }

    #[test]
    fn protected_ignores_recycled_parent_started_after_self() {
        let me = i64::from(std::process::id());
        let fake_parent = me + 10_000;
        let maps = Maps::of(vec![
            row(me, fake_parent, "ppm-server", 1000),
            // Unrelated process that reused dead parent's PID AFTER `me` started.
            row(fake_parent, 1, "notepad", 5000),
        ]);
        let p = protected(&maps);
        assert!(p.contains(&me));
        assert!(!p.contains(&fake_parent), "younger reused PPID must not be protected");

        // Real parent started before `me` IS protected.
        let maps_real = Maps::of(vec![
            row(me, fake_parent, "ppm-server", 5000),
            row(fake_parent, 1, "supervisor", 1000),
        ]);
        assert!(protected(&maps_real).contains(&fake_parent));
    }

    #[cfg(windows)]
    #[test]
    fn windows_live_kill_and_signal_terminate_tree_refuse_protected_and_block_pid_reuse() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let wait_exit = |child: &mut std::process::Child| -> bool {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if child.try_wait().ok().flatten().is_some() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            false
        };

        // 1. Spawn a disposable `cmd -> ping` tree.
        let mut parent = Command::new("cmd.exe")
            .args(["/C", "ping -n 30 127.0.0.1 >nul"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn cmd tree");
        let root_pid = i64::from(parent.id());

        // Wait until `ping` child appears in the live table.
        let mut found_child: Option<i64> = None;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let rows = table(false);
            if let Some(c) = rows.iter().find(|r| r.ppid == root_pid) {
                found_child = Some(c.pid);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let child_pid = found_child.expect("ping child should appear under cmd");

        // 2. Vet refusals: wrong startedAt -> 409, wrong expectName -> 409, PID 4 -> 403.
        let maps = Maps::of(table(false));
        let live = maps.by_pid.get(&root_pid).expect("root in table").clone();
        assert!(live.create_time_100ns > 0);

        let bad_time = vet(
            &Request {
                pid: root_pid,
                started_at: (live.started_at + 60_000) as f64,
                tree: false,
                expect: None,
                signal: None,
            },
            false,
        )
        .unwrap_err();
        assert_eq!(bad_time.0, StatusCode::CONFLICT);

        let bad_name = vet(
            &Request {
                pid: root_pid,
                started_at: live.started_at as f64,
                tree: false,
                expect: Some("notepad".into()),
                signal: None,
            },
            false,
        )
        .unwrap_err();
        assert_eq!(bad_name.0, StatusCode::CONFLICT);

        if maps.by_pid.contains_key(&4) {
            let sys_err = vet(
                &Request {
                    pid: 4,
                    started_at: 0.0,
                    tree: false,
                    expect: None,
                    signal: None,
                },
                false,
            )
            .unwrap_err();
            assert_eq!(sys_err.0, StatusCode::FORBIDDEN);
        }

        // 3. Simulated PID reuse between vet and execute: wrong creation ticks -> 409 and process stays alive!
        let mut reused_row = live.clone();
        reused_row.create_time_100ns = live.create_time_100ns.saturating_add(1);
        let reuse_err = execute_windows_terminate(&reused_row, true, &maps, "end").unwrap_err();
        assert_eq!(reuse_err.0, StatusCode::CONFLICT);
        assert!(parent.try_wait().unwrap().is_none(), "reused-ticks refusal must leave process alive");

        // 4. Real tree kill terminates BOTH cmd and ping and reports both PIDs.
        let (vetted, vetted_maps) = vet(
            &Request {
                pid: root_pid,
                started_at: live.started_at as f64,
                tree: true,
                expect: Some("CMD.EXE".into()),
                signal: None,
            },
            false,
        )
        .expect("vet tree kill");
        let killed = execute_windows_terminate(&vetted, true, &vetted_maps, "end")
            .expect("execute tree kill");
        assert!(killed.contains(&root_pid), "killed={killed:?}");
        assert!(killed.contains(&child_pid), "killed={killed:?}");
        assert!(wait_exit(&mut parent), "cmd root should exit");
        let after = table(false);
        assert!(
            !after.iter().any(|r| r.pid == child_pid),
            "child ping PID {child_pid} should be gone after tree kill"
        );

        // 5. Real single-process signal (`TERM`) terminates a disposable child.
        let mut solo = Command::new("ping.exe")
            .args(["-n", "30", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn ping");
        let solo_pid = i64::from(solo.id());
        let (vetted_solo, solo_maps) = vet(
            &Request {
                pid: solo_pid,
                started_at: 0.0,
                tree: false,
                expect: Some("PING.cmd".into()),
                signal: Some("TERM".into()),
            },
            false,
        )
        .expect("vet solo TERM");
        let signalled = execute_windows_terminate(&vetted_solo, false, &solo_maps, "signal")
            .expect("execute solo TERM");
        assert_eq!(signalled, vec![solo_pid]);
        assert!(wait_exit(&mut solo), "ping child should exit");
    }
}
