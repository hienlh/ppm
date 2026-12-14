//! Restart news (`src/services/restart-news/`): after a server start, one wake turn tells the main Assistant session
//! why PPM restarted, which chats the restart cut off mid-turn and which chats' background work it stopped.
//!
//! This file ports the parts that decide what is told and when: the run log (`server-run-log.ts`: every run, start to
//! clean stop, kept in the settings row `server_run_log`), the supervisor's start reason from the environment
//! (`start-reason.ts`), the ordered-stop note (`ordered-stop-note.ts`), the pending-news store with its merge rules
//! (`assistant_restart_news`, `restart-news-source.ts`) and the wake source with its re-check, 24 h expiry, retry limit
//! and switch. News holds restarts oldest first and the chats they cut off; the payload is `serde_json::Value`, shaped
//! as `src/shared/restart-news.ts` (camelCase), so the shared-context entry the chat engine builds can read it.
//!
//! Live restart scanning (`interrupted-chats.ts` and `background-work-chats.ts`) lives in `assistant::restart_scan`
//! and is injected into `StartDeps::scan` / `still_cut_off` from `assistant/startup.rs`. The validation
//! `parseRestartNews` applies to stored news is lenient here: restarts need `at`/`kind`/`toVersion`, and chat lists
//! must be arrays of objects.
use super::wake::{WakeItem, WakeSource};
use serde_json::{json, Map, Value};
#[cfg(test)]
use std::sync::Mutex;
use std::{path::Path, sync::Arc};

pub const RESTART_SOURCE_NAME: &str = "restart";
pub const RESTART_NEWS_ROW: &str = "assistant_restart_news";
pub const SERVER_RUN_LOG_ROW: &str = "server_run_log";
pub const RESTART_NEWS_MAX_RESTARTS: usize = 10;
pub const RESTART_NEWS_MAX_AGE_MS: i64 = 24 * 3_600_000;
const MAX_ATTEMPTS: u64 = 3;
const MAX_CHATS_KEPT: usize = 30;
const MAX_TASKS_KEPT: usize = 5;
const MAX_RUNS: usize = 20;
const DETAIL_MAX: usize = 200;
pub const START_REASON_KINDS: [&str; 8] = ["boot", "upgrade", "manual", "watchdog", "recycle", "crash", "oom", "unknown"];
pub const UPGRADE_FAILED_DETAIL: &str = "the upgrade failed, so the previous version was started again";

/// A settings row: `load` the text, `save` it back.
pub trait RowStore: Send + Sync {
    fn load(&self) -> Option<String>;
    fn save(&self, json: &str);
}

#[cfg(test)]
#[derive(Default)]
pub struct MemoryStore(Mutex<Option<String>>);
#[cfg(test)]
impl RowStore for MemoryStore {
    fn load(&self) -> Option<String> {
        self.0.lock().unwrap().clone()
    }
    fn save(&self, json: &str) {
        *self.0.lock().unwrap() = Some(json.to_owned());
    }
}

// ── Start reason (`start-reason.ts`) ──────────────────────────────────────────

pub const START_REASON_ENV: &str = "PPM_START_REASON";
pub const START_DETAIL_ENV: &str = "PPM_START_DETAIL";
pub const START_REQUESTED_BY_ENV: &str = "PPM_START_REQUESTED_BY";

#[derive(Clone, Debug, PartialEq)]
pub struct StartReason {
    pub kind: String,
    pub detail: Option<String>,
    pub requested_by: Option<String>,
}

/// Control and format characters (`\p{Cc}`, `\p{Cf}`), which `char` cannot name by category: the format ones that
/// matter (soft hyphen, zero-width and direction marks, word joiners, isolates, BOM) are listed.
fn is_format(c: char) -> bool {
    matches!(c, '\u{00AD}' | '\u{0600}'..='\u{0605}' | '\u{061C}' | '\u{06DD}' | '\u{070F}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
}

/// One line, printable, capped: this text ends up in a model's context and in a log line.
pub fn clean_detail(text: &str) -> Option<String> {
    let spaced: String = text.chars().map(|c| if c.is_control() || is_format(c) { ' ' } else { c }).collect();
    let one = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    (!one.is_empty()).then(|| one.chars().take(DETAIL_MAX).collect())
}

/// What the supervisor said, or None when the server was not started by one.
pub fn read_start_reason_env(get: impl Fn(&str) -> Option<String>) -> Option<StartReason> {
    let kind = get(START_REASON_ENV).filter(|k| START_REASON_KINDS.contains(&k.as_str()))?;
    Some(StartReason {
        kind,
        detail: get(START_DETAIL_ENV).and_then(|d| clean_detail(&d)),
        requested_by: get(START_REQUESTED_BY_ENV).and_then(|d| clean_detail(&d)),
    })
}

fn is_upgrade_failed(r: Option<&StartReason>) -> bool {
    r.is_some_and(|r| r.kind == "upgrade" && r.detail.as_deref() == Some(UPGRADE_FAILED_DETAIL))
}

// ── Ordered stop (`ordered-stop-note.ts`) ─────────────────────────────────────

const STOP_PREFIX: &str = ".server-stop.";
pub const ORDERED_STOP_MAX_AGE_MS: i64 = 24 * 3_600_000;

/// Why the supervisor stopped run `pid` that started at `started_at`, consumed; None when it left no note for it. Stale
/// notes for other pids are removed on the way.
pub fn take_ordered_stop(ppm_dir: &Path, pid: i64, started_at: i64, now: i64) -> Option<String> {
    let mut found = None;
    for entry in std::fs::read_dir(ppm_dir).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(STOP_PREFIX) || !name.ends_with(".json") {
            continue;
        }
        let file = entry.path();
        if name == format!("{STOP_PREFIX}{pid}.json") {
            if let Some(note) = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
                // A note older than the run is a previous holder of the same pid's.
                if note["pid"].as_i64() == Some(pid) && note["at"].as_i64().is_some_and(|at| at >= started_at) {
                    found = Some(note["why"].as_str().and_then(clean_detail).unwrap_or_else(|| "stopped by the supervisor".into()));
                }
            }
            let _ = std::fs::remove_file(&file);
            continue;
        }
        let old = std::fs::metadata(&file)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .is_some_and(|d| now - d.as_millis() as i64 > ORDERED_STOP_MAX_AGE_MS);
        if old {
            let _ = std::fs::remove_file(&file);
        }
    }
    found
}

// ── Run log (`server-run-log.ts`) ─────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ServerRun {
    pub pid: i64,
    pub version: String,
    /// The commit the binary was built from (`ops::upgrade::BUILD_SHA`); `None` for a run recorded before builds were
    /// named, or a binary that names none.
    pub build: Option<String>,
    pub started_at: i64,
    pub start_reason: Option<String>,
    /// What the supervisor, or the `--reason` of the command that restarted PPM, said about this start.
    pub start_detail: Option<String>,
    /// Who asked for this start (`ppm restart` from a chat, a script, the watchdog…), when it was recorded.
    pub requested_by: Option<String>,
    pub stopped_at: Option<i64>,
    pub stop_trigger: Option<String>,
}

impl ServerRun {
    fn to_json(&self) -> Value {
        let mut v = json!({"pid": self.pid, "version": self.version, "startedAt": self.started_at});
        if let Some(b) = &self.build {
            v["build"] = json!(b);
        }
        if let Some(r) = &self.start_reason {
            v["startReason"] = json!(r);
        }
        if let Some(d) = &self.start_detail {
            v["startDetail"] = json!(d);
        }
        if let Some(by) = &self.requested_by {
            v["requestedBy"] = json!(by);
        }
        if let Some(t) = self.stopped_at {
            v["stoppedAt"] = json!(t);
        }
        if let Some(t) = &self.stop_trigger {
            v["stopTrigger"] = json!(t);
        }
        v
    }
    fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            pid: v["pid"].as_i64()?,
            version: v["version"].as_str()?.to_owned(),
            build: v["build"].as_str().map(str::to_owned),
            started_at: v["startedAt"].as_i64()?,
            start_reason: v["startReason"].as_str().map(str::to_owned),
            start_detail: v["startDetail"].as_str().map(str::to_owned),
            requested_by: v["requestedBy"].as_str().map(str::to_owned),
            stopped_at: v["stoppedAt"].as_i64(),
            stop_trigger: v["stopTrigger"].as_str().map(str::to_owned),
        })
    }
}

#[derive(Clone, Debug)]
pub struct ServerStart {
    pub run: ServerRun,
    /// The run before it, as it was left; None on the first recorded start.
    pub previous: Option<ServerRun>,
    /// What the Assistant is told about this start (`RestartEntry`).
    pub restart: Value,
}

fn read_runs(store: &dyn RowStore) -> Vec<ServerRun> {
    parse_runs(store.load().as_deref())
}

/// The runs a `server_run_log` row holds, oldest first; nothing for a missing or unknown row (`ppm status --runs`).
pub fn parse_runs(text: Option<&str>) -> Vec<ServerRun> {
    let raw: Option<Value> = text.and_then(|t| serde_json::from_str(t).ok());
    match raw {
        Some(v) if v["version"] == 1 => v["runs"].as_array().map(|a| a.iter().filter_map(ServerRun::from_json).collect()).unwrap_or_default(),
        _ => vec![],
    }
}

fn write_runs(store: &dyn RowStore, runs: &[ServerRun]) {
    let kept = &runs[runs.len().saturating_sub(MAX_RUNS)..];
    store.save(&json!({"version": 1, "runs": kept.iter().map(ServerRun::to_json).collect::<Vec<_>>()}).to_string());
}

/// The restart this start amounts to, from what the supervisor said and what the last run left. `ordered_stop` is the
/// supervisor's note that it stopped the previous run on purpose. `build` is this binary's commit: told as `toBuild`,
/// and the previous run's as `fromBuild` when it differs, so two builds sharing a version are still told apart.
pub fn describe_start(now: i64, version: &str, build: Option<&str>, given: Option<&StartReason>, previous: Option<&ServerRun>, ordered_stop: Option<&str>) -> Value {
    let wrote_stop = previous.map(|p| p.stopped_at.is_some());
    // "Not clean" is only said of a stop nothing explains: no stop written and none ordered.
    let clean_stop = previous.map(|_| wrote_stop == Some(true) || ordered_stop.is_some());
    let mut kind = given.map(|g| g.kind.clone()).unwrap_or_else(|| "unknown".into());
    let mut detail = given.and_then(|g| g.detail.clone());
    // Nobody said why, and the last run left no stop behind: it died.
    if given.is_none() && previous.is_some() && clean_stop != Some(true) {
        kind = "crash".into();
        detail = Some("the previous run stopped without shutting down (crash, kill or power loss; cause unknown)".into());
    }
    let mut r = Map::new();
    r.insert("at".into(), json!(now));
    r.insert("kind".into(), json!(kind));
    r.insert("toVersion".into(), json!(version));
    if let Some(d) = detail {
        r.insert("detail".into(), json!(d));
    }
    if let Some(by) = given.and_then(|g| g.requested_by.as_ref()) {
        r.insert("requestedBy".into(), json!(by));
    }
    if let Some(p) = previous.filter(|p| p.version != version) {
        r.insert("fromVersion".into(), json!(p.version));
    }
    if let Some(b) = build {
        r.insert("toBuild".into(), json!(b));
    }
    if let Some(b) = previous.and_then(|p| p.build.as_deref()).filter(|b| Some(*b) != build) {
        r.insert("fromBuild".into(), json!(b));
    }
    if let Some(c) = clean_stop {
        r.insert("cleanStop".into(), json!(c));
    }
    if let (Some(p), Some(o)) = (previous, ordered_stop) {
        if p.stopped_at.is_none() {
            r.insert("stopOrderedBy".into(), json!(o.chars().take(100).collect::<String>()));
        }
    }
    if is_upgrade_failed(given) {
        r.insert("upgradeFailed".into(), json!(true));
    }
    if let Some(t) = previous.and_then(|p| p.stopped_at) {
        r.insert("stoppedAt".into(), json!(t));
    }
    if let Some(t) = previous.and_then(|p| p.stop_trigger.as_ref()) {
        r.insert("stopTrigger".into(), json!(t));
    }
    Value::Object(r)
}

/// Records this run's start; a log that cannot be written must not stop the server.
#[allow(clippy::too_many_arguments)]
pub fn record_server_start(
    store: &dyn RowStore,
    now: i64,
    pid: i64,
    version: &str,
    build: Option<&str>,
    given: Option<&StartReason>,
    ordered_stop_of: impl Fn(&ServerRun) -> Option<String>,
) -> ServerStart {
    let mut runs = read_runs(store);
    let previous = runs.last().cloned();
    let ordered = previous.as_ref().and_then(|p| ordered_stop_of(p));
    let restart = describe_start(now, version, build, given, previous.as_ref(), ordered.as_deref());
    let text = |k: &str| restart[k].as_str().map(str::to_owned);
    let run = ServerRun {
        pid,
        version: version.to_owned(),
        build: build.map(str::to_owned),
        started_at: now,
        start_reason: text("kind"),
        start_detail: text("detail"),
        requested_by: text("requestedBy"),
        stopped_at: None,
        stop_trigger: None,
    };
    runs.push(run.clone());
    write_runs(store, &runs);
    ServerStart { run, previous, restart }
}

/// Records a clean stop of the run that started at `started_at`.
pub fn record_server_stop(store: &dyn RowStore, started_at: i64, now: i64, trigger: &str) {
    let mut runs = read_runs(store);
    let Some(run) = runs.iter_mut().rev().find(|r| r.started_at == started_at) else { return };
    run.stopped_at = Some(now);
    if let Some(t) = clean_detail(trigger) {
        run.stop_trigger = Some(t.chars().take(100).collect());
    }
    write_runs(store, &runs);
}

// ── Pending news (`restart-news-source.ts`) ───────────────────────────────────

#[derive(Clone, Debug, PartialEq, Default)]
pub struct News {
    pub restarts: Vec<Value>,
    pub chats: Vec<Value>,
    pub more_chats: u64,
    pub background: Vec<Value>,
    pub more_background: u64,
    pub attempts: u64,
}

fn valid_restart(r: &Value) -> bool {
    r["at"].is_number() && r["kind"].as_str().is_some_and(|k| START_REASON_KINDS.contains(&k)) && r["toVersion"].is_string()
}
fn objects(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::Null => Some(vec![]),
        Value::Array(a) if a.iter().all(Value::is_object) => Some(a.clone()),
        _ => None,
    }
}

pub fn read_news(store: &dyn RowStore) -> News {
    let Some(raw) = store.load().and_then(|t| serde_json::from_str::<Value>(&t).ok()).filter(|v| v["version"] == 1) else { return News::default() };
    let restarts = raw["restarts"].as_array().filter(|a| !a.is_empty() && a.iter().all(valid_restart));
    let (Some(restarts), Some(chats), Some(background)) = (restarts, objects(&raw["chats"]), objects(&raw["backgroundChats"])) else { return News::default() };
    News {
        restarts: restarts.clone(),
        chats,
        more_chats: raw["moreChats"].as_u64().unwrap_or(0),
        background,
        more_background: raw["moreBackgroundChats"].as_u64().unwrap_or(0),
        attempts: raw["attempts"].as_u64().unwrap_or(0),
    }
}

pub fn payload_of(n: &News) -> Value {
    let mut p = json!({"restarts": n.restarts, "chats": n.chats});
    if n.more_chats > 0 {
        p["moreChats"] = json!(n.more_chats);
    }
    if !n.background.is_empty() {
        p["backgroundChats"] = json!(n.background);
    }
    if n.more_background > 0 {
        p["moreBackgroundChats"] = json!(n.more_background);
    }
    p
}

pub fn write_news(store: &dyn RowStore, n: &News) {
    if n.restarts.is_empty() {
        store.save(&json!({"version": 1, "restarts": [], "chats": []}).to_string());
        return;
    }
    let mut v = payload_of(n);
    v["version"] = json!(1);
    v["attempts"] = json!(n.attempts);
    store.save(&v.to_string());
}

/// Whether news holding these chats starts a turn in quiet hours: any chat to get going again makes it urgent.
pub fn restart_news_urgent(chats: usize, more_chats: u64, background: u64) -> bool {
    chats as u64 + more_chats + background > 0
}

fn n(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap_or(0)
}
fn sid(v: &Value) -> &str {
    v["sessionId"].as_str().unwrap_or("")
}

/// One entry per session id, the newer one winning (in the older one's place), newest first.
fn merge_chats(older: &[Value], newer: &[Value]) -> Vec<Value> {
    let mut all: Vec<Value> = older.to_vec();
    for c in newer {
        match all.iter().position(|o| sid(o) == sid(c)) {
            Some(i) => all[i] = c.clone(),
            None => all.push(c.clone()),
        }
    }
    all.sort_by_key(|c| std::cmp::Reverse(n(c, "lastAt")));
    all
}

/// Like `merge_chats`, but a chat whose background work two restarts stopped keeps the tasks of both, each once.
fn merge_background(older: &[Value], newer: &[Value]) -> Vec<Value> {
    let merged: Vec<Value> = newer
        .iter()
        .map(|c| {
            let Some(before) = older.iter().find(|o| sid(o) == sid(c)) else { return c.clone() };
            let mut tasks: Vec<Value> = before["tasks"].as_array().cloned().unwrap_or_default();
            for t in c["tasks"].as_array().into_iter().flatten() {
                match tasks.iter().position(|o| o["taskId"] == t["taskId"]) {
                    Some(i) => tasks[i] = t.clone(),
                    None => tasks.push(t.clone()),
                }
            }
            tasks.sort_by_key(|t| std::cmp::Reverse(n(t, "startedAt")));
            let more = before["moreTasks"].as_i64().unwrap_or(0) + c["moreTasks"].as_i64().unwrap_or(0) + (tasks.len() as i64 - MAX_TASKS_KEPT as i64).max(0);
            let mut out = c.clone();
            out.as_object_mut().unwrap().remove("moreTasks");
            out["tasks"] = json!(tasks.into_iter().take(MAX_TASKS_KEPT).collect::<Vec<_>>());
            if more > 0 {
                out["moreTasks"] = json!(more);
            }
            out
        })
        .collect();
    merge_chats(older, &merged)
}

#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub chats: Vec<Value>,
    /// Chats left out of the list.
    pub more: u64,
}

/// Adds one server start to the pending news. A start already recorded changes nothing. A chat cut off again replaces
/// its older entry; a chat whose background work was stopped again keeps the stopped tasks of both.
pub fn add_restart_news(store: &dyn RowStore, restart: &Value, scan: &Scan, background: &Scan) {
    let mut news = read_news(store);
    if news.restarts.iter().any(|r| r["at"] == restart["at"]) {
        return;
    }
    // A self-replace that failed after its new version briefly ran: that run's "upgraded" line is no longer true.
    let superseded = |r: &Value| {
        restart["upgradeFailed"] == true
            && r["kind"] == "upgrade"
            && r["upgradeFailed"] != true
            && restart["fromVersion"].is_string()
            && r["toVersion"] == restart["fromVersion"]
            && n(r, "at") < n(restart, "at")
    };
    let mut restarts: Vec<Value> = news.restarts.iter().filter(|r| !superseded(r)).cloned().collect();
    restarts.push(restart.clone());
    restarts.sort_by_key(|r| n(r, "at"));
    news.restarts = restarts[restarts.len().saturating_sub(RESTART_NEWS_MAX_RESTARTS)..].to_vec();
    // A chat in both lists is told once, as the later restart found it; one restart never puts a chat in both.
    let cut_all = merge_chats(&news.chats, &scan.chats);
    let bg_all = merge_background(&news.background, &background.chats);
    let cut_at = |id: &str| cut_all.iter().find(|c| sid(c) == id).map(|c| n(c, "restartAt"));
    let bg_at = |id: &str| bg_all.iter().find(|c| sid(c) == id).map(|c| n(c, "restartAt"));
    let cut: Vec<Value> = cut_all.iter().filter(|c| !(bg_at(sid(c)).unwrap_or(i64::MIN) > n(c, "restartAt"))).cloned().collect();
    let bg: Vec<Value> = bg_all.iter().filter(|c| !(cut_at(sid(c)).unwrap_or(i64::MIN) >= n(c, "restartAt"))).cloned().collect();
    news.more_chats += scan.more + cut.len().saturating_sub(MAX_CHATS_KEPT) as u64;
    news.chats = cut.into_iter().take(MAX_CHATS_KEPT).collect();
    news.more_background += background.more + bg.len().saturating_sub(MAX_CHATS_KEPT) as u64;
    news.background = bg.into_iter().take(MAX_CHATS_KEPT).collect();
    news.attempts = 0;
    write_news(store, &news);
}

/// The chats of `project` in the restart news that the Assistant session's running wake turn carries, by session id:
/// those cut off mid-turn, then those whose background work stopped — what a message to that project's manager may ask
/// to resume. Empty for any other project, and outside such a turn.
pub fn restart_chats_carried(items: &[WakeItem], project: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for list in ["chats", "backgroundChats"] {
        for i in items {
            for c in i.news.as_ref().and_then(|n| n["restart"][list].as_array()).into_iter().flatten() {
                if c["projectName"] == project && !out.iter().any(|o| o == sid(c)) {
                    out.push(sid(c).to_owned());
                }
            }
        }
    }
    out
}

/// The text PPM wrote into the restart news that the running wake turn carries, for chats of `project`: titles, cut-off
/// prompts and background task descriptions and commands.
pub fn restart_text_carried(items: &[WakeItem], project: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut push = |s: Option<&str>| {
        if let Some(s) = s.filter(|s| !s.is_empty()) {
            if !out.iter().any(|o| o == s) {
                out.push(s.to_owned());
            }
        }
    };
    for i in items {
        let Some(r) = i.news.as_ref().map(|n| &n["restart"]).filter(|r| r.is_object()) else { continue };
        for c in r["chats"].as_array().into_iter().flatten().filter(|c| c["projectName"] == project) {
            push(c["title"].as_str());
            push(c["prompt"].as_str());
            for t in c["killedTasks"].as_array().into_iter().flatten() {
                push(t["description"].as_str());
                push(t["command"].as_str());
            }
        }
        for c in r["backgroundChats"].as_array().into_iter().flatten().filter(|c| c["projectName"] == project) {
            push(c["title"].as_str());
            for t in c["tasks"].as_array().into_iter().flatten() {
                push(t["description"].as_str());
                push(t["command"].as_str());
            }
        }
    }
    out
}

pub type TaskOutputProbe = Arc<dyn Fn(&str, &str, i64) -> bool + Send + Sync>;

/// A chat's background tasks whose state is `unknown` become `alive` when their output was written since the restart.
fn refresh_task_states(chat: &Value, written_since: &TaskOutputProbe) -> Value {
    let mut changed = false;
    let tasks: Vec<Value> = chat["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            if t["state"] != "unknown" || !written_since(sid(chat), t["taskId"].as_str().unwrap_or(""), n(chat, "restartAt")) {
                return t.clone();
            }
            changed = true;
            let mut t = t.clone();
            t["state"] = json!("alive");
            t
        })
        .collect();
    if !changed {
        return chat.clone();
    }
    let mut out = chat.clone();
    out["tasks"] = json!(tasks);
    out
}

pub struct SourceDeps {
    pub store: Arc<dyn RowStore>,
    pub main_session: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// Session ids compare equal across a provider's rename.
    pub canonical: Arc<dyn Fn(&str) -> String + Send + Sync>,
    /// Every project's manager chat, read when the news goes out.
    pub managers: Arc<dyn Fn() -> Result<Vec<(String, String)>, String> + Send + Sync>,
    /// Whether a listed chat still waits to be resumed; None: every chat is taken as still cut off.
    pub still_cut_off: Option<Arc<dyn Fn(&Value) -> bool + Send + Sync>>,
    pub task_output_probe: Option<Arc<dyn Fn() -> TaskOutputProbe + Send + Sync>>,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Settings → PPM Assistant → restart news. Switched off, news already waiting is dropped too.
    pub enabled: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

pub struct RestartNewsSource(SourceDeps);

pub fn create_source(deps: SourceDeps) -> Arc<dyn WakeSource> {
    Arc::new(RestartNewsSource(deps))
}

impl RestartNewsSource {
    fn waiting(&self, list: &[Value]) -> Vec<Value> {
        match &self.0.still_cut_off {
            Some(f) => list.iter().filter(|c| f(c)).cloned().collect(),
            None => list.to_vec(),
        }
    }

    /// The listed chats that still wait, with background tasks whose output was written since the restart marked
    /// alive; the pending row is rewritten when anything changed.
    fn recheck(&self, news: News) -> News {
        if news.chats.len() + news.background.len() + news.more_chats as usize + news.more_background as usize == 0 {
            return news;
        }
        let still = self.waiting(&news.chats);
        let still_bg = self.waiting(&news.background);
        let unknown = still_bg.iter().any(|c| c["tasks"].as_array().is_some_and(|t| t.iter().any(|t| t["state"] == "unknown")));
        let probe = self.0.task_output_probe.as_ref().filter(|_| unknown).map(|p| p());
        let background: Vec<Value> = match &probe {
            Some(p) => still_bg.iter().map(|c| refresh_task_states(c, p)).collect(),
            None => still_bg.clone(),
        };
        let dropped = news.chats.len() - still.len() + news.background.len() - background.len();
        let orphaned = (still.is_empty() && news.more_chats > 0) || (background.is_empty() && news.more_background > 0);
        if dropped == 0 && !orphaned && background.iter().zip(&news.background).all(|(a, b)| a == b) {
            return news;
        }
        // An unlisted count cannot be re-checked, and goes with the last listed chat of its list.
        let more_chats = if still.is_empty() { 0 } else { news.more_chats };
        let more_background = if background.is_empty() { 0 } else { news.more_background };
        let next = News { chats: still, more_chats, background, more_background, ..news };
        write_news(&*self.0.store, &next);
        next
    }

    /// Off unless the switch says on; a switch that cannot be read leaves the news as it is.
    fn switched_off(&self) -> bool {
        self.0.enabled.as_ref().is_some_and(|f| !f())
    }

    /// Clears what `items` carried: restarts and chats up to its time; anything merged in since stays.
    fn clear(&self, items: &[WakeItem]) {
        let up_to = items.iter().map(|i| i.at).max().unwrap_or(0);
        let news = read_news(&*self.0.store);
        let restarts: Vec<Value> = news.restarts.iter().filter(|r| n(r, "at") > up_to).cloned().collect();
        let told = |k: &str| items.iter().map(|i| i.news.as_ref().and_then(|n| n["restart"][k].as_u64()).unwrap_or(0)).sum::<u64>();
        let keep = |list: &[Value]| -> Vec<Value> { if restarts.is_empty() { vec![] } else { list.iter().filter(|c| n(c, "restartAt") > up_to).cloned().collect() } };
        write_news(
            &*self.0.store,
            &News {
                chats: keep(&news.chats),
                more_chats: if restarts.is_empty() { 0 } else { news.more_chats.saturating_sub(told("moreChats")) },
                background: keep(&news.background),
                more_background: if restarts.is_empty() { 0 } else { news.more_background.saturating_sub(told("moreBackgroundChats")) },
                restarts,
                attempts: 0,
            },
        );
    }
}

impl WakeSource for RestartNewsSource {
    fn name(&self) -> &'static str {
        RESTART_SOURCE_NAME
    }
    fn sessions(&self) -> Vec<String> {
        if read_news(&*self.0.store).restarts.is_empty() {
            return vec![];
        }
        (self.0.main_session)().into_iter().collect()
    }
    fn pending(&self, session_id: &str) -> Vec<WakeItem> {
        let Some(main) = (self.0.main_session)() else { return vec![] };
        if (self.0.canonical)(session_id) != (self.0.canonical)(&main) {
            return vec![];
        }
        // A pump the queue starts on its own skips the tick's expiry: day-old news must not go out then either.
        self.expire();
        let stored = read_news(&*self.0.store);
        if stored.restarts.is_empty() {
            return vec![];
        }
        let news = self.recheck(stored);
        let at = news.restarts.last().map(|r| n(r, "at")).unwrap_or(0);
        let projects: Vec<&str> = news.chats.iter().chain(&news.background).filter_map(|c| c["projectName"].as_str()).collect();
        let managers: Vec<Value> = match (self.0.managers)() {
            Ok(list) => list.into_iter().filter(|(p, _)| projects.contains(&p.as_str())).map(|(p, s)| json!({"projectName": p, "sessionId": s})).collect(),
            Err(e) => {
                log_warn!("assistant-wake", "restart news: the manager chats could not be read: {e}");
                vec![]
            }
        };
        let mut restart = payload_of(&news);
        if !managers.is_empty() {
            restart["managers"] = json!(managers);
        }
        let key = format!("restart:{at}");
        // Never held by the hourly cap: every restart not yet told is merged into this one item.
        vec![WakeItem {
            urgent: restart_news_urgent(news.chats.len(), news.more_chats, news.background.len() as u64 + news.more_background),
            cap_exempt: true,
            news: Some(json!({"kind": "restart", "key": key, "project": "", "sessionId": "", "at": at, "restart": restart})),
            key,
            at,
            watch: None,
        }]
    }
    /// Drops restarts (and the chats they found) older than 24 h, and all of it once the switch is off.
    fn expire(&self) {
        let news = read_news(&*self.0.store);
        if news.restarts.is_empty() {
            return;
        }
        if self.switched_off() {
            log_info!("assistant-wake", "restart news is switched off: dropping the {} restart(s) still waiting to be told", news.restarts.len());
            write_news(&*self.0.store, &News::default());
            return;
        }
        let cutoff = (self.0.now)() - RESTART_NEWS_MAX_AGE_MS;
        let restarts: Vec<Value> = news.restarts.iter().filter(|r| n(r, "at") >= cutoff).cloned().collect();
        if restarts.len() == news.restarts.len() {
            return;
        }
        let fresh = |list: &[Value]| -> Vec<Value> { list.iter().filter(|c| n(c, "restartAt") >= cutoff).cloned().collect() };
        write_news(
            &*self.0.store,
            &if restarts.is_empty() { News::default() } else { News { chats: fresh(&news.chats), background: fresh(&news.background), restarts, ..news } },
        );
    }
    fn delivered(&self, _: &str, items: &[WakeItem], _: &str) {
        self.clear(items);
    }
    fn ended(&self, _: &str, items: &[WakeItem], _: &str) {
        self.clear(items);
    }
    fn failed(&self, _: &str, items: &[WakeItem], _: &str) -> bool {
        let mut news = read_news(&*self.0.store);
        if news.restarts.is_empty() {
            return false;
        }
        news.attempts += 1;
        if news.attempts >= MAX_ATTEMPTS {
            log_warn!("assistant-wake", "restart news: the Assistant could not be told after {} tries; dropping it", news.attempts);
            self.clear(items);
            return false;
        }
        write_news(&*self.0.store, &news);
        true
    }
}

// ── Startup (`restart-news-lifecycle.ts`) ─────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct Scans {
    pub cut_off: Scan,
    pub background: Scan,
}

/// Turns this server start into news: nothing on the first recorded run, nothing when switched off; otherwise the
/// restart and what `scan` found are merged into the pending news. Returns whether news was queued.
pub fn queue_start(start: &ServerStart, store: &dyn RowStore, enabled: impl Fn() -> bool, scan: impl Fn(&ServerStart) -> Result<Scans, String>) -> bool {
    // The first run this database ever recorded: there is no previous run to report on.
    if start.previous.is_none() || !enabled() {
        return false;
    }
    let scans = scan(start).unwrap_or_else(|e| {
        log_warn!("restart-news", "could not read which chats the restart cut off: {e}");
        Scans { cut_off: Scan::default(), background: Scan::default() }
    });
    add_restart_news(store, &start.restart, &scans.cut_off, &scans.background);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::wake::{tests as wt, WakeQueue};
    use std::sync::atomic::{AtomicI64, Ordering};

    fn restart(at: i64, kind: &str) -> Value {
        json!({"at": at, "kind": kind, "toVersion": "1.0.0"})
    }
    fn chat(id: &str, project: &str, last: i64, restart_at: i64) -> Value {
        json!({"sessionId": id, "providerId": "claude", "projectName": project, "title": id, "lastAt": last, "restartAt": restart_at})
    }
    fn bg(id: &str, project: &str, last: i64, restart_at: i64, tasks: &[(&str, i64)]) -> Value {
        json!({"sessionId": id, "providerId": "claude", "projectName": project, "title": id, "lastAt": last, "restartAt": restart_at,
               "tasks": tasks.iter().map(|(t, s)| json!({"taskId": t, "tool": "Bash", "startedAt": s, "state": "unknown"})).collect::<Vec<_>>()})
    }
    fn scan(chats: Vec<Value>) -> Scan {
        Scan { chats, more: 0 }
    }

    #[test]
    fn the_run_log_says_crash_clean_or_ordered_and_a_stop_is_recorded() {
        let store = MemoryStore::default();
        let first = record_server_start(&store, 100, 11, "1.0.0", None, None, |_| None);
        assert!(first.previous.is_none());
        assert_eq!(first.restart, json!({"at":100,"kind":"unknown","toVersion":"1.0.0"}));
        // Nothing wrote a stop and nobody said why: a crash.
        let crash = record_server_start(&store, 200, 12, "1.0.0", None, None, |_| None);
        assert_eq!(crash.restart["kind"], "crash");
        assert_eq!(crash.restart["cleanStop"], false);
        // The supervisor ordered the stop: explained, and named.
        let ordered = record_server_start(&store, 300, 13, "1.1.0", None, None, |_| Some("restart".into()));
        assert_eq!(ordered.restart["kind"], "unknown");
        assert_eq!((ordered.restart["cleanStop"].clone(), ordered.restart["stopOrderedBy"].clone(), ordered.restart["fromVersion"].clone()), (json!(true), json!("restart"), json!("1.0.0")));
        // A run that wrote its own stop.
        record_server_stop(&store, 300, 350, "SIGTERM\u{200b}\n now");
        let given = StartReason { kind: "upgrade".into(), detail: Some(UPGRADE_FAILED_DETAIL.into()), requested_by: Some("ppm upgrade".into()) };
        let upgraded = record_server_start(&store, 400, 14, "1.1.0", None, Some(&given), |_| None);
        assert_eq!(upgraded.previous.as_ref().unwrap().stop_trigger.as_deref(), Some("SIGTERM now"));
        assert_eq!((upgraded.restart["stoppedAt"].clone(), upgraded.restart["upgradeFailed"].clone(), upgraded.restart["requestedBy"].clone()), (json!(350), json!(true), json!("ppm upgrade")));
        assert_eq!(read_runs(&store).len(), 4);
    }

    /// A dev build installed before its version was bumped reports the release's version: only the build tells the
    /// two apart, and the run log keeps why each run started and who asked.
    #[test]
    fn a_new_build_of_the_same_version_is_named_and_the_runs_keep_their_reason() {
        let store = MemoryStore::default();
        record_server_start(&store, 100, 1, "0.28.0-beta.2", Some("1111aaaa2"), None, |_| None);
        record_server_stop(&store, 100, 150, "ppm stop --kill");
        let given = StartReason {
            kind: "upgrade".into(),
            detail: Some("install build 7d104e6a4 (task ppm/283, card e9bcb482)".into()),
            requested_by: Some("ppm start from chat 7f12d5c2".into()),
        };
        let swap = record_server_start(&store, 200, 2, "0.28.0-beta.2", Some("7d104e6a4"), Some(&given), |_| None);
        assert!(swap.restart.get("fromVersion").is_none(), "the version did not change");
        assert_eq!((swap.restart["toBuild"].clone(), swap.restart["fromBuild"].clone()), (json!("7d104e6a4"), json!("1111aaaa2")));
        assert_eq!(swap.restart["detail"], "install build 7d104e6a4 (task ppm/283, card e9bcb482)");
        let runs = read_runs(&store);
        assert_eq!(runs[1].build.as_deref(), Some("7d104e6a4"));
        assert_eq!(runs[1].start_detail.as_deref(), Some("install build 7d104e6a4 (task ppm/283, card e9bcb482)"));
        assert_eq!(runs[1].requested_by.as_deref(), Some("ppm start from chat 7f12d5c2"));
        // The same build started again: no "from" build, and a run recorded before builds were named has none either.
        let again = record_server_start(&store, 300, 3, "0.28.0-beta.2", Some("7d104e6a4"), None, |_| None);
        assert!(again.restart.get("fromBuild").is_none() && again.restart["toBuild"] == "7d104e6a4");
        let old = MemoryStore::default();
        old.save(r#"{"version":1,"runs":[{"pid":9,"version":"0.28.0-beta.1","startedAt":5,"stoppedAt":6}]}"#);
        let first = record_server_start(&old, 400, 4, "0.28.0-beta.2", Some("7d104e6a4"), None, |_| None);
        assert!(first.restart.get("fromBuild").is_none() && first.restart["fromVersion"] == "0.28.0-beta.1");
    }

    #[test]
    fn the_supervisors_reason_is_read_cleaned_and_an_ordered_stop_note_is_consumed() {
        let env = |k: &str| match k {
            START_REASON_ENV => Some("watchdog".to_owned()),
            START_DETAIL_ENV => Some("  killed\u{202e} after\n 3 strikes ".to_owned()),
            _ => None,
        };
        let r = read_start_reason_env(env).unwrap();
        assert_eq!((r.kind.as_str(), r.detail.as_deref()), ("watchdog", Some("killed after 3 strikes")));
        assert!(read_start_reason_env(|_| Some("nonsense".into())).is_none());
        let dir = tempfile::tempdir().unwrap();
        let note = |pid: i64, at: i64| std::fs::write(dir.path().join(format!(".server-stop.{pid}.json")), json!({"pid": pid, "at": at, "why": "restart"}).to_string()).unwrap();
        note(7, 50);
        assert_eq!(take_ordered_stop(dir.path(), 7, 100, 1000), None, "a note older than the run belongs to an earlier holder of the pid");
        note(7, 150);
        assert_eq!(take_ordered_stop(dir.path(), 7, 100, 1000).as_deref(), Some("restart"));
        assert_eq!(take_ordered_stop(dir.path(), 7, 100, 1000), None, "taken once");
    }

    #[test]
    fn restarts_merge_into_one_news_and_a_chat_is_told_once_as_the_later_restart_found_it() {
        let store = MemoryStore::default();
        add_restart_news(&store, &restart(100, "crash"), &scan(vec![chat("c1", "shop", 90, 100), chat("c2", "shop", 95, 100)]), &Scan::default());
        add_restart_news(&store, &restart(100, "crash"), &scan(vec![chat("zzz", "x", 1, 100)]), &Scan::default());
        let again = read_news(&store);
        assert_eq!((again.restarts.len(), again.chats.len()), (1, 2), "the same start twice changes nothing");
        // c1 cut off again, c2 now idle with background work, a newer restart.
        add_restart_news(&store, &restart(200, "manual"), &scan(vec![chat("c1", "shop", 190, 200)]), &Scan { chats: vec![bg("c2", "shop", 195, 200, &[("t1", 10)])], more: 2 });
        let news = read_news(&store);
        assert_eq!(news.restarts.len(), 2);
        assert_eq!(news.chats.iter().map(|c| (sid(c).to_owned(), n(c, "restartAt"))).collect::<Vec<_>>(), [("c1".to_owned(), 200)]);
        assert_eq!(news.background.iter().map(|c| sid(c).to_owned()).collect::<Vec<_>>(), ["c2"]);
        assert_eq!((news.more_background, news.attempts), (2, 0));
        // Background work stopped twice keeps both restarts' tasks, newest first.
        add_restart_news(&store, &restart(300, "manual"), &Scan::default(), &Scan { chats: vec![bg("c2", "shop", 295, 300, &[("t2", 20), ("t1", 10)])], more: 0 });
        assert_eq!(read_news(&store).background[0]["tasks"].as_array().unwrap().len(), 2);
        // The ten-restart cap, and a failed upgrade replacing the "upgraded" line it supersedes.
        let store = MemoryStore::default();
        for at in 0..12 {
            add_restart_news(&store, &restart(at, "manual"), &Scan::default(), &Scan::default());
        }
        assert_eq!(read_news(&store).restarts.first().unwrap()["at"], 2);
        let store = MemoryStore::default();
        add_restart_news(&store, &json!({"at": 10, "kind": "upgrade", "toVersion": "2.0.0"}), &Scan::default(), &Scan::default());
        add_restart_news(&store, &json!({"at": 20, "kind": "upgrade", "toVersion": "1.0.0", "fromVersion": "2.0.0", "upgradeFailed": true}), &Scan::default(), &Scan::default());
        assert_eq!(read_news(&store).restarts.len(), 1);
    }

    struct Rig {
        source: Arc<dyn WakeSource>,
        store: Arc<MemoryStore>,
        clock: Arc<AtomicI64>,
        still: Arc<Mutex<Vec<String>>>,
        enabled: Arc<Mutex<bool>>,
    }
    fn rig(main: Option<&str>) -> Rig {
        let store = Arc::new(MemoryStore::default());
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let (still, enabled) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(true)));
        let (c, s, e) = (clock.clone(), still.clone(), enabled.clone());
        let main = main.map(str::to_owned);
        let source = create_source(SourceDeps {
            store: store.clone(),
            main_session: Arc::new(move || main.clone()),
            canonical: Arc::new(|id| id.to_owned()),
            managers: Arc::new(|| Ok(vec![("shop".into(), "m1".into()), ("other".into(), "m2".into())])),
            still_cut_off: Some(Arc::new(move |c| !s.lock().unwrap().iter().any(|id| id == sid(c)))),
            task_output_probe: None,
            now: Arc::new(move || c.load(Ordering::SeqCst)),
            enabled: Some(Arc::new(move || *e.lock().unwrap())),
        });
        Rig { source, store, clock, still, enabled }
    }

    #[test]
    fn pending_is_one_urgent_cap_exempt_item_for_the_main_session_with_its_managers() {
        let r = rig(Some("main"));
        assert!(r.source.sessions().is_empty());
        add_restart_news(&*r.store, &restart(999_000, "crash"), &scan(vec![chat("c1", "shop", 990_000, 999_000)]), &Scan::default());
        assert_eq!(r.source.sessions(), ["main"]);
        assert!(r.source.pending("someone else").is_empty());
        let items = r.source.pending("main");
        assert_eq!(items.len(), 1);
        let i = &items[0];
        assert_eq!((i.key.as_str(), i.at, i.urgent, i.cap_exempt), ("restart:999000", 999_000, true, true));
        assert_eq!(i.news.as_ref().unwrap()["restart"]["managers"], json!([{"projectName": "shop", "sessionId": "m1"}]));
        assert_eq!(i.news.as_ref().unwrap()["kind"], "restart");
        assert_eq!(restart_chats_carried(&items, "shop"), ["c1"]);
        assert!(restart_chats_carried(&items, "other").is_empty());
        assert_eq!(restart_text_carried(&items, "shop"), ["c1"]);
        // No chat cut off: told, but never urgent and no manager.
        let r2 = rig(Some("main"));
        add_restart_news(&*r2.store, &restart(999_000, "manual"), &Scan::default(), &Scan::default());
        let i = &r2.source.pending("main")[0];
        assert!(!i.urgent && i.news.as_ref().unwrap()["restart"].get("managers").is_none());
        assert!(rig(None).source.sessions().is_empty());
    }

    #[test]
    fn a_chat_that_ran_again_is_not_told_of_and_its_unlisted_count_goes_with_it() {
        let r = rig(Some("main"));
        add_restart_news(&*r.store, &restart(999_000, "crash"), &Scan { chats: vec![chat("c1", "shop", 1, 999_000), chat("c2", "shop", 2, 999_000)], more: 3 }, &Scan::default());
        r.still.lock().unwrap().push("c1".into());
        let i = &r.source.pending("main")[0];
        assert_eq!(i.news.as_ref().unwrap()["restart"]["chats"].as_array().unwrap().len(), 1);
        assert_eq!(i.news.as_ref().unwrap()["restart"]["moreChats"], 3);
        r.still.lock().unwrap().push("c2".into());
        let i = &r.source.pending("main")[0];
        assert!(!i.urgent, "every listed chat ran again: nothing to get going, and the bare count is dropped");
        assert!(i.news.as_ref().unwrap()["restart"].get("moreChats").is_none());
        assert_eq!(read_news(&*r.store).more_chats, 0);
    }

    #[test]
    fn day_old_news_expires_and_a_switched_off_source_drops_everything() {
        let r = rig(Some("main"));
        add_restart_news(&*r.store, &restart(100_000, "manual"), &scan(vec![chat("c1", "shop", 1, 100_000)]), &Scan::default());
        add_restart_news(&*r.store, &restart(900_000, "manual"), &scan(vec![chat("c2", "shop", 2, 900_000)]), &Scan::default());
        r.clock.store(100_000 + RESTART_NEWS_MAX_AGE_MS + 1, Ordering::SeqCst);
        r.source.expire();
        let news = read_news(&*r.store);
        assert_eq!((news.restarts.len(), news.chats.iter().map(|c| sid(c).to_owned()).collect::<Vec<_>>()), (1, vec!["c2".to_owned()]));
        r.clock.store(900_000 + RESTART_NEWS_MAX_AGE_MS + 1, Ordering::SeqCst);
        assert!(r.source.pending("main").is_empty(), "a pump that skipped the tick must not tell day-old news");
        add_restart_news(&*r.store, &restart(r.clock.load(Ordering::SeqCst), "manual"), &Scan::default(), &Scan::default());
        *r.enabled.lock().unwrap() = false;
        r.source.expire();
        assert!(read_news(&*r.store).restarts.is_empty());
    }

    #[test]
    fn delivery_clears_only_what_was_told_and_three_failures_give_up() {
        let r = rig(Some("main"));
        add_restart_news(&*r.store, &restart(100, "manual"), &scan(vec![chat("c1", "shop", 1, 100)]), &Scan::default());
        let items = r.source.pending("main");
        // A restart merged in while the turn ran stays.
        add_restart_news(&*r.store, &restart(200, "manual"), &scan(vec![chat("c9", "shop", 9, 200)]), &Scan::default());
        r.source.delivered("main", &items, "told");
        let news = read_news(&*r.store);
        assert_eq!((news.restarts.len(), news.chats.iter().map(|c| sid(c).to_owned()).collect::<Vec<_>>()), (1, vec!["c9".to_owned()]));
        let items = r.source.pending("main");
        assert!(r.source.failed("main", &items, "x") && r.source.failed("main", &items, "x"));
        assert_eq!(read_news(&*r.store).attempts, 2);
        assert!(!r.source.failed("main", &items, "x"));
        assert!(read_news(&*r.store).restarts.is_empty());
        add_restart_news(&*r.store, &restart(300, "manual"), &Scan::default(), &Scan::default());
        let items = r.source.pending("main");
        r.source.ended("main", &items, "user");
        assert!(read_news(&*r.store).restarts.is_empty(), "a stopped turn closes the news");
    }

    #[test]
    fn startup_queues_nothing_on_the_first_run_or_when_off_and_tolerates_a_failed_scan() {
        let store = MemoryStore::default();
        let first = record_server_start(&store, 100, 1, "1.0.0", None, None, |_| None);
        let news = MemoryStore::default();
        assert!(!queue_start(&first, &news, || true, |_| panic!("no previous run: no scan")));
        let second = record_server_start(&store, 200, 2, "1.0.0", None, None, |_| None);
        assert!(!queue_start(&second, &news, || false, |_| panic!("off: no scan")));
        assert!(read_news(&news).restarts.is_empty());
        assert!(queue_start(&second, &news, || true, |_| Err("trace unreadable".into())));
        assert_eq!(read_news(&news).restarts[0]["kind"], "crash");
        let third = record_server_start(&store, 300, 3, "1.0.0", None, None, |_| None);
        assert!(queue_start(&third, &news, || true, |s| Ok(Scans { cut_off: scan(vec![chat("c1", "shop", 250, s.run.started_at)]), background: Scan::default() })));
        assert_eq!(read_news(&news).chats.len(), 1);
    }

    #[tokio::test]
    async fn one_wake_turn_tells_a_restart_past_the_hourly_cap_and_clears_it_on_an_answer() {
        let wake = wt::rig();
        let r = rig(Some("a1"));
        wake.queue.add_source(r.source.clone());
        add_restart_news(&*r.store, &restart(999_000, "crash"), &scan(vec![chat("c1", "shop", 990_000, 999_000)]), &Scan::default());
        *wake.quiet.lock().unwrap() = true;
        wake.queue.pump("a1").await;
        let sent = wake.control.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "urgent through quiet hours");
        assert_eq!((sent[0].1, sent[0].2, sent[0].3), (crate::assistant::wake::RESTART_OPENER, 0, 1));
        wake.tx.send(wt::done("Resumed c1")).unwrap();
        for _ in 0..6 {
            tokio::task::yield_now().await;
            tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        }
        assert!(read_news(&*r.store).restarts.is_empty());
        let _: Option<WakeQueue> = None;
    }
}
