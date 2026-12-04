//! The Issues tab (`log-issues.ts`): the last day's errors and warnings grouped by cause and labelled by AI as a likely PPM bug, a
//! setup problem, an upstream tool's problem, or expected noise.
//!
//! Grouping happens twice. First by fingerprint (`fingerprint.rs`): copies of one event become one pattern. Then the AI puts patterns
//! that share a cause into one issue. What it said is kept per fingerprint in `<ppm dir>/logs-issues.json` (the same file, in the same
//! shape, as the reference writes), so a later run only sends patterns no issue covers yet, and counts stay current without any AI:
//! they are recomputed from the logs on every read.
//!
//! "Auto" runs at most every ten minutes, and only when something reads the issues and there is a pattern no run has seen.
use super::{
    fingerprint::{level_bucket, log_fingerprint},
    index::{ts_json, Entry, SOURCES},
    redact::redact_log_text,
    store::{read_problems, restart_times},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex, OnceLock},
    time::Instant,
};

pub const ISSUE_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
const AUTO_EVERY_MS: i64 = 10 * 60 * 1000;
const MAX_PATTERNS_PER_RUN: usize = 60;
const KEEP_ISSUES_MS: i64 = 14 * 24 * 60 * 60 * 1000;
const VIEW_CACHE_MS: u128 = 15_000;
const LINES_PER_ISSUE: usize = 20;
pub const AI_MODEL: &str = "claude-haiku-4-5";
pub const AI_MODEL_NAME: &str = "Claude Haiku 4.5";
const CLASSES: [&str; 4] = ["bug", "setup", "upstream", "expected"];
const LABELS: [&str; 8] = ["AI & chat", "Shell & tools", "Server", "Extensions", "Files", "Automation", "Tunnel", "Browser"];

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// A time that may have been written as `1.7e12`: read as whole milliseconds.
fn de_ms<'de, D: serde::Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(f64::deserialize(d)? as i64)
}

fn de_ms_opt<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(Option::<f64>::deserialize(d)?.map(|v| v as i64))
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct StoredIssue {
    id: String,
    cls: String,
    title: String,
    area: String,
    why: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
    fingerprints: Vec<String>,
    #[serde(rename = "createdAt", deserialize_with = "de_ms")]
    created_at: i64,
    #[serde(rename = "lastSeen", deserialize_with = "de_ms")]
    last_seen: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct LastRun {
    lines: u64,
    patterns: u64,
    tokens: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct State {
    version: u32,
    auto: bool,
    issues: Vec<StoredIssue>,
    /// Fingerprint → when it was dismissed. An issue is hidden when all of its patterns are.
    dismissed: Map<String, Value>,
    /// Patterns a run was given and put in no issue; Auto does not send them again.
    skipped: Map<String, Value>,
    #[serde(rename = "analyzedAt", default, deserialize_with = "de_ms_opt")]
    analyzed_at: Option<i64>,
    #[serde(rename = "attemptedAt", default, deserialize_with = "de_ms_opt")]
    attempted_at: Option<i64>,
    #[serde(rename = "lastRun", default)]
    last_run: Option<LastRun>,
    #[serde(default)]
    error: Option<String>,
}

impl State {
    fn default_state() -> State {
        State { version: 1, auto: true, issues: vec![], dismissed: Map::new(), skipped: Map::new(), analyzed_at: None, attempted_at: None, last_run: None, error: None }
    }
}

fn state_path(home: &Path) -> PathBuf {
    home.join("logs-issues.json")
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);
static VIEW: Mutex<Option<(Instant, Arc<View>)>> = Mutex::new(None);
static EVENTS: OnceLock<tokio::sync::broadcast::Sender<String>> = OnceLock::new();
static MINIMAL: AtomicBool = AtomicBool::new(false);

/// Where "the issues changed" goes: the `/ws/global` feed, set by the first request that touches the issues.
pub fn init(s: &crate::Server) {
    MINIMAL.store(s.minimal_mode, Ordering::SeqCst);
    let _ = EVENTS.set(s.events.clone());
}

fn changed() {
    *VIEW.lock().unwrap() = None;
    if MINIMAL.load(Ordering::SeqCst) {
        return;
    }
    if let Some(events) = EVENTS.get() {
        let _ = events.send(json!({"type": "logs:issues-changed"}).to_string());
    }
}

fn with_state<T>(home: &Path, f: impl FnOnce(&mut State) -> T) -> T {
    let mut guard = STATE.lock().unwrap();
    if guard.is_none() {
        let loaded = std::fs::read_to_string(state_path(home))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .filter(|v| v["version"] == 1)
            .and_then(|v| serde_json::from_value::<State>(v).ok());
        *guard = Some(loaded.unwrap_or_else(State::default_state));
    }
    f(guard.as_mut().unwrap())
}

fn save(home: &Path) {
    with_state(home, |s| {
        let now = now_ms();
        s.issues.retain(|i| now - i.last_seen < KEEP_ISSUES_MS);
        s.dismissed.retain(|_, at| now - at.as_f64().unwrap_or(0.0) as i64 <= 2 * KEEP_ISSUES_MS);
        s.skipped.retain(|_, at| now - at.as_f64().unwrap_or(0.0) as i64 <= KEEP_ISSUES_MS);
        let tmp = format!(
            "{}.{}.{}.tmp",
            state_path(home).display(),
            std::process::id(),
            uuid::Uuid::new_v4()
        );
        let text = serde_json::to_string(&*s).unwrap_or_default();
        let wrote = {
            use std::io::Write;
            crate::storage::platform_win::open_private_create_new(Path::new(&tmp))
                .and_then(|mut f| f.write_all(text.as_bytes()))
        };
        if wrote.is_ok() {
            if std::fs::rename(&tmp, state_path(home)).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    });
}

pub struct Group {
    fp: String,
    src: u8,
    tag: String,
    lv: &'static str,
    entries: Vec<Entry>,
}

pub struct View {
    result: Map<String, Value>,
    groups: Vec<Group>,
    at: HashMap<String, usize>,
    /// Patterns no issue covers and no run has skipped: what Auto would send.
    pending: usize,
}

fn group_problems(entries: Vec<Entry>) -> (Vec<Group>, HashMap<String, usize>) {
    let mut groups: Vec<Group> = vec![];
    let mut at: HashMap<String, usize> = HashMap::new();
    for e in entries {
        let bucket = level_bucket(e.lv);
        if bucket != "error" && bucket != "warn" {
            continue;
        }
        let fp = log_fingerprint(&e);
        match at.get(&fp) {
            Some(&i) => groups[i].entries.push(e),
            None => {
                at.insert(fp.clone(), groups.len());
                groups.push(Group { fp, src: e.src, tag: e.tag.clone(), lv: bucket, entries: vec![e] });
            }
        }
    }
    (groups, at)
}

fn most_common_source(entries: &[&Entry]) -> u8 {
    let mut counts: Vec<(u8, usize)> = vec![];
    for e in entries {
        match counts.iter_mut().find(|(s, _)| *s == e.src) {
            Some((_, n)) => *n += 1,
            None => counts.push((e.src, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1));
    counts.first().map(|c| c.0).unwrap_or(2)
}

fn class_order(cls: &str) -> usize {
    CLASSES.iter().position(|c| *c == cls).unwrap_or(0)
}

fn compute_view(home: &Path, force: bool) -> Arc<View> {
    if !force {
        if let Some((at, view)) = &*VIEW.lock().unwrap() {
            if at.elapsed().as_millis() < VIEW_CACHE_MS {
                return view.clone();
            }
        }
    }
    let window_from = now_ms() - ISSUE_WINDOW_MS;
    let (groups, at) = group_problems(read_problems(home, window_from as f64));
    let view = with_state(home, |s| {
        let mut covered: std::collections::HashSet<String> = Default::default();
        let mut issues: Vec<(String, i64, Value)> = vec![];
        for si in s.issues.iter_mut() {
            let gs: Vec<&Group> = si.fingerprints.iter().filter_map(|fp| at.get(fp).map(|i| &groups[*i])).collect();
            for fp in &si.fingerprints {
                covered.insert(fp.clone());
            }
            if gs.is_empty() {
                continue;
            }
            let mut all: Vec<&Entry> = gs.iter().flat_map(|g| g.entries.iter()).collect();
            all.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
            let last = all.last().unwrap().ts;
            si.last_seen = si.last_seen.max(last as i64);
            let skip = all.len().saturating_sub(LINES_PER_ISSUE);
            let mut issue = json!({
                "id": si.id, "cls": si.cls, "title": si.title, "area": si.area, "src": SOURCES[most_common_source(&all) as usize], "why": si.why,
            });
            if let Some(fix) = si.fix.as_ref().filter(|f| !f.is_empty()) {
                issue["fix"] = json!(fix);
            }
            issue["count"] = json!(all.len());
            issue["errors"] = json!(all.iter().filter(|e| level_bucket(e.lv) == "error").count());
            issue["warnings"] = json!(all.iter().filter(|e| e.lv == 2).count());
            issue["last"] = ts_json(last);
            issue["lines"] = json!(all[skip..].iter().map(|e| e.json()).collect::<Vec<_>>());
            issue["dismissed"] = json!(gs.iter().all(|g| s.dismissed.contains_key(&g.fp)));
            issues.push((si.cls.clone(), last as i64, issue));
        }
        issues.sort_by(|a, b| class_order(&a.0).cmp(&class_order(&b.0)).then(b.1.cmp(&a.1)));
        let (mut unsorted, mut pending) = (0usize, 0usize);
        for g in &groups {
            if covered.contains(&g.fp) {
                continue;
            }
            unsorted += g.entries.len();
            if !s.skipped.contains_key(&g.fp) {
                pending += 1;
            }
        }
        let mut result = Map::new();
        result.insert("issues".into(), Value::Array(issues.into_iter().map(|i| i.2).collect()));
        result.insert("unsorted".into(), json!(unsorted));
        result.insert("analyzedAt".into(), json!(s.analyzed_at));
        result.insert("model".into(), json!(AI_MODEL_NAME));
        result.insert("lastRun".into(), serde_json::to_value(&s.last_run).unwrap_or(Value::Null));
        result.insert("running".into(), json!(RUNNING.load(Ordering::SeqCst)));
        result.insert("auto".into(), json!(s.auto));
        result.insert("error".into(), json!(s.error));
        result.insert("windowFrom".into(), json!(window_from));
        (result, pending)
    });
    let view = Arc::new(View { result: view.0, groups, at, pending: view.1 });
    *VIEW.lock().unwrap() = Some((Instant::now(), view.clone()));
    view
}

/// Starts a run when Auto is on, nothing runs, a pattern is waiting and the last attempt is over ten minutes old.
fn maybe_auto(s: &crate::Server, view: &View) {
    let go = with_state(&s.home, |st| st.auto && !RUNNING.load(Ordering::SeqCst) && view.pending != 0 && st.attempted_at.is_none_or(|at| now_ms() - at >= AUTO_EVERY_MS));
    if go {
        start_analyze(s.clone(), false);
    }
}

pub fn get_issues(s: &crate::Server) -> Value {
    let view = compute_view(&s.home, false);
    maybe_auto(s, &view);
    let mut result = view.result.clone();
    result.insert("running".into(), json!(RUNNING.load(Ordering::SeqCst)));
    Value::Object(result)
}

pub fn get_summary(s: &crate::Server) -> Value {
    let view = compute_view(&s.home, false);
    maybe_auto(s, &view);
    let bugs = view.result["issues"].as_array().map(|a| a.iter().filter(|i| i["cls"] == "bug" && i["dismissed"] == false).count()).unwrap_or(0);
    json!({"likelyBugs": bugs, "running": RUNNING.load(Ordering::SeqCst)})
}

const SYSTEM_PROMPT: &str = r#"You sort the errors and warnings in the logs of PPM, a self-hosted web IDE (a Bun server and a React web app) that runs Claude Code and Codex chats, terminals, a file explorer, git tools, remote desktop and tunnels on the user's own machine. The lines come from ppm.log (the server, tagged by subsystem), cloudflared.log (the tunnel) and the browser consoles of open PPM tabs.

Put patterns that share one cause into one issue: a restart that makes the tunnel and the browsers lose the server for a few seconds is one issue, not three. Classify each issue:
- "bug": most likely a defect in PPM itself that its author should fix.
- "setup": caused by the user's machine, configuration, permissions, accounts or network; the user can fix it.
- "upstream": a problem in a tool PPM runs or talks to (Claude Code / the Claude Agent SDK, the Codex CLI, cloudflared, git, a language server, the browser) that PPM only passes through.
- "expected": normal operation that happens to be logged as a warning or error: a restart, a client that went away, a retry that worked.

Write for the person running PPM, in plain English: "title" at most 80 characters; "why" at most two sentences that name the evidence; "fix" at most two sentences, only for setup or upstream issues and only when there is something concrete to do; "area" one to three words naming the part of PPM ("Accounts", "Tunnel", "Codex CLI").

Answer with JSON only:
{"issues":[{"patterns":["P1","P4"],"cls":"bug","title":"…","area":"…","why":"…","fix":"…"}],"attach":[{"pattern":"P7","issue":"<id of a known issue>"}]}
Put every pattern either in exactly one new issue or attach it to a known issue with the same cause."#;

fn hhmmss(ts: f64) -> String {
    chrono::DateTime::from_timestamp_millis(ts as i64).map(|d| d.format("%H:%M:%S").to_string()).unwrap_or_default()
}

/// `clip` of the reference: trimmed, and cut with an ellipsis past `max` UTF-16 units.
pub fn clip(text: Option<&str>, max: usize) -> String {
    let s = crate::basic::appearance::js_trim(text.unwrap_or(""));
    if super::jsutil::js_len(s) > max {
        format!("{}…", super::jsutil::js_slice(s, max - 1))
    } else {
        s.to_string()
    }
}

fn clip_value(v: Option<&Value>, max: usize) -> String {
    clip(v.and_then(Value::as_str), max)
}

fn pattern_text(n: usize, g: &Group) -> String {
    let e = g.entries.last().unwrap();
    let r = redact_log_text;
    let head = format!("P{n} · {} · {} · {} · {}× · last {}", LABELS[g.src as usize], g.tag, g.lv.to_uppercase(), g.entries.len(), hhmmss(e.ts));
    let more: Vec<String> = e.more.iter().flatten().filter(|l| !crate::basic::appearance::js_trim(l).is_empty()).take(4).map(|l| format!("    {}", clip(Some(&r(l)), 160))).collect();
    let mut lines = vec![head, format!("  {}", clip(Some(&r(&e.msg)), 400))];
    lines.extend(more);
    lines.join("\n")
}

/// The JSON object in an answer, which may come wrapped in a code fence or a sentence.
pub fn extract_json(text: &str) -> Result<Value, String> {
    let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) else { return Err("The answer held no JSON".into()) };
    if end <= start {
        return Err("The answer held no JSON".into());
    }
    serde_json::from_str(&text[start..=end]).map_err(|e| format!("JSON Parse error: {e}"))
}

fn os_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default()
}

pub type Answer = (String, u64);

/// The real call: Claude Haiku on the person's own account, no tools, no project.
pub async fn ask_claude(s: &crate::Server, system: &str, prompt: &str) -> Result<Answer, String> {
    let picked = crate::accounts::claude_one_shot_login(s.clone()).await?;
    let cwd = s.home.join("one-shot");
    std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    let login = crate::accounts::CliLogin {
        token: picked.as_ref().map(|(_, token)| token.clone()),
        ..Default::default()
    };
    let request = json!({"model": AI_MODEL, "prompt": prompt, "system": system, "timeoutMs": 120_000});
    match crate::claude::one_shot_completion(Path::new(&cli), &cwd, &login, &request).await {
        Ok(r) => {
            if let Some((id, _)) = picked {
                crate::accounts::record_claude_success(s.clone(), id).await;
            }
            Ok((
                r["text"].as_str().unwrap_or("").to_string(),
                r["inputTokens"].as_u64().unwrap_or(0) + r["outputTokens"].as_u64().unwrap_or(0),
            ))
        }
        Err((msg, problem)) => {
            if let (Some((id, _)), Some(problem)) = (picked, problem) {
                crate::accounts::record_claude_problem(s.clone(), id, problem).await;
            }
            Err(msg)
        }
    }
}

/// One run: send the patterns no issue covers and keep what the AI says. `full` re-sorts every pattern in the window from scratch.
async fn run<F, Fut>(home: &Path, full: bool, ask: F) -> Result<(), String>
where
    F: FnOnce(String, String) -> Fut,
    Fut: Future<Output = Result<Answer, String>>,
{
    let home_buf = home.to_path_buf();
    let view = tokio::task::spawn_blocking(move || compute_view(&home_buf, true)).await.map_err(|e| e.to_string())?;
    let (covered, skipped): (std::collections::HashSet<String>, Map<String, Value>) =
        with_state(home, |s| (if full { Default::default() } else { s.issues.iter().flat_map(|i| i.fingerprints.clone()).collect() }, s.skipped.clone()));
    let mut fresh: Vec<&Group> = view.groups.iter().filter(|g| !covered.contains(&g.fp) && (full || !skipped.contains_key(&g.fp))).collect();
    fresh.sort_by(|a, b| {
        let rank = |g: &Group| if g.lv == "error" { 0 } else { 1 };
        rank(a).cmp(&rank(b)).then(b.entries.len().cmp(&a.entries.len()))
    });
    fresh.truncate(MAX_PATTERNS_PER_RUN);
    if fresh.is_empty() {
        with_state(home, |s| {
            s.analyzed_at = Some(now_ms());
            s.error = None;
        });
        return Ok(());
    }
    let window_from = view.result["windowFrom"].as_i64().unwrap_or(0);
    let known: Vec<StoredIssue> = if full { vec![] } else { with_state(home, |s| s.issues.iter().filter(|i| i.fingerprints.iter().any(|fp| view.at.contains_key(fp))).cloned().collect()) };
    let restarts = restart_times(home, window_from as f64);
    let prompt = [
        format!("PPM v{} on linux {}. Times are UTC; the lines are from the last 24 hours.", crate::ops::upgrade::VERSION, os_release()),
        if restarts.is_empty() { "PPM did not restart in this window.".to_string() } else { format!("PPM restarted at {}.", restarts.iter().map(|t| hhmmss(*t)).collect::<Vec<_>>().join(", ")) },
        String::new(),
        if known.is_empty() {
            String::new()
        } else {
            format!("Known issues (attach a new pattern to one when it has the same cause):\n{}\n", known.iter().map(|i| format!("- {} [{}] {}", i.id, i.cls, i.title)).collect::<Vec<_>>().join("\n"))
        },
        "New patterns:".to_string(),
        fresh.iter().enumerate().map(|(n, g)| pattern_text(n + 1, g)).collect::<Vec<_>>().join("\n"),
    ]
    .join("\n");
    let (text, tokens) = ask(SYSTEM_PROMPT.to_string(), prompt).await?;
    let parsed = extract_json(&text)?;
    apply_answer(home, full, &view, &fresh, known, &parsed, tokens);
    Ok(())
}

/// Puts the AI's issues and attachments into the state.
fn apply_answer(home: &Path, full: bool, view: &View, fresh: &[&Group], mut known: Vec<StoredIssue>, parsed: &Value, tokens: u64) {
    let by_label: HashMap<String, &Group> = fresh.iter().enumerate().map(|(n, g)| (format!("P{}", n + 1), *g)).collect();
    let mut placed: std::collections::HashSet<String> = Default::default();
    let mut created: Vec<StoredIssue> = vec![];
    let now = now_ms();
    let as_label = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    for raw in parsed["issues"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        let groups: Vec<&Group> = raw["patterns"]
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or(&[])
            .iter()
            .filter_map(|p| by_label.get(&as_label(p)).copied())
            .filter(|g| !placed.contains(&g.fp))
            .collect();
        let cls = raw["cls"].as_str().filter(|c| CLASSES.contains(c));
        if groups.is_empty() || cls.is_none() || clip_value(raw.get("title"), 100).is_empty() {
            continue;
        }
        let cls = cls.unwrap();
        for g in &groups {
            placed.insert(g.fp.clone());
        }
        let fix = clip_value(raw.get("fix"), 300);
        let area = clip_value(raw.get("area"), 40);
        created.push(StoredIssue {
            id: format!("i{}", &uuid::Uuid::new_v4().to_string()[..8]),
            cls: cls.to_string(),
            title: clip_value(raw.get("title"), 100),
            area: if area.is_empty() { LABELS[groups[0].src as usize].to_string() } else { area },
            why: clip_value(raw.get("why"), 400),
            fix: (!fix.is_empty() && cls != "bug" && cls != "expected").then_some(fix),
            fingerprints: groups.iter().map(|g| g.fp.clone()).collect(),
            created_at: now,
            last_seen: groups.iter().map(|g| g.entries.last().unwrap().ts as i64).max().unwrap_or(now),
        });
    }
    let mut attached: Vec<(String, String)> = vec![];
    for raw in parsed["attach"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        let Some(g) = by_label.get(&as_label(&raw["pattern"])).copied() else { continue };
        let Some(target) = known.iter_mut().find(|i| raw["issue"].as_str() == Some(i.id.as_str())) else { continue };
        if placed.contains(&g.fp) {
            continue;
        }
        placed.insert(g.fp.clone());
        target.fingerprints.push(g.fp.clone());
        attached.push((target.id.clone(), g.fp.clone()));
    }
    with_state(home, |s| {
        // `known` held copies: the attachments go to the stored issues.
        for (id, fp) in &attached {
            if let Some(i) = s.issues.iter_mut().find(|i| &i.id == id) {
                i.fingerprints.push(fp.clone());
            }
        }
        if full {
            s.issues.retain(|i| !i.fingerprints.iter().any(|fp| view.at.contains_key(fp)));
        }
        s.issues.extend(created);
        for g in fresh {
            if placed.contains(&g.fp) {
                s.skipped.shift_remove(&g.fp);
            } else {
                s.skipped.insert(g.fp.clone(), json!(now));
            }
        }
        s.analyzed_at = Some(now);
        s.last_run = Some(LastRun { lines: fresh.iter().map(|g| g.entries.len() as u64).sum(), patterns: fresh.len() as u64, tokens });
        s.error = None;
    });
}

/// Starts a run, unless one is going. The attempt is recorded and announced at once; the rest happens in the background.
pub fn start_analyze(s: crate::Server, full: bool) {
    let home = (*s.home).clone();
    start_analyze_with(home, full, move |system, prompt| {
        let s = s.clone();
        async move { ask_claude(&s, &system, &prompt).await }
    });
}

fn start_analyze_with<F, Fut>(home: PathBuf, full: bool, ask: F)
where
    F: FnOnce(String, String) -> Fut + Send + 'static,
    Fut: Future<Output = Result<Answer, String>> + Send + 'static,
{
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    with_state(&home, |s| s.attempted_at = Some(now_ms()));
    save(&home);
    changed();
    tokio::spawn(async move {
        let outcome = run(&home, full, ask).await;
        if let Err(message) = outcome {
            with_state(&home, |s| s.error = Some(message));
        }
        let finishing = home.clone();
        let _ = tokio::task::spawn_blocking(move || save(&finishing)).await;
        RUNNING.store(false, Ordering::SeqCst);
        changed();
    });
}

pub fn set_auto(home: &Path, on: bool) {
    with_state(home, |s| s.auto = on);
    save(home);
    changed();
}

/// Hide an issue (or bring it back): its patterns are marked, so a re-sort keeps it hidden.
pub fn set_dismissed(home: &Path, id: &str, dismissed: bool) -> bool {
    let found = with_state(home, |s| {
        let Some(issue) = s.issues.iter().find(|i| i.id == id).cloned() else { return false };
        let now = now_ms();
        for fp in issue.fingerprints {
            if dismissed {
                s.dismissed.insert(fp, json!(now));
            } else {
                s.dismissed.shift_remove(&fp);
            }
        }
        true
    });
    if found {
        save(home);
        changed();
    }
    found
}

pub fn undismiss_all(home: &Path) {
    with_state(home, |s| s.dismissed = Map::new());
    save(home);
    changed();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(tag: &str, lv: u8, msg: &str, ts: f64) -> Entry {
        Entry { id: format!("p.{ts}"), ts, lv, src: 2, tag: tag.into(), msg: msg.into(), more: None, sid: None }
    }

    #[test]
    fn copies_of_one_event_become_one_pattern_and_info_is_left_out() {
        let (groups, at) = group_problems(vec![
            entry("sdk", 2, "retry 1 of 3 for account a1", 1.0),
            entry("sdk", 2, "retry 2 of 3 for account a2", 2.0),
            entry("git", 3, "fatal: not a repository", 3.0),
            entry("git", 1, "fine", 4.0),
            entry("tunnel", 4, "gone", 5.0),
        ]);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].entries.len(), 2);
        assert_eq!(groups[2].lv, "error");
        assert!(at.contains_key("server|sdk|warn|retry <n> of <n> for account <n>"));
    }

    #[test]
    fn the_json_in_an_answer_may_be_fenced_or_wrapped_in_a_sentence() {
        assert_eq!(extract_json("Sure:\n```json\n{\"a\":1}\n```").unwrap()["a"], 1);
        assert!(extract_json("no braces").is_err());
    }

    #[test]
    fn clip_trims_and_ends_a_long_text_with_an_ellipsis() {
        assert_eq!(clip(Some("  abc  "), 10), "abc");
        assert_eq!(clip(Some("abcdefghij"), 5), "abcd…");
        assert_eq!(clip(None, 5), "");
    }
}
