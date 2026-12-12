//! Which chats a restart cut off mid-turn, and which chats between turns had background work it stopped, read from the
//! session trace (`interrupted-chats.ts`, `background-work-chats.ts`, `background-command-text.ts`, `task-output-file.ts`).
//!
//! The trace file is shared by every database in one PPM folder, so a trace counts only when this database places its
//! session in a registered project. The Assistant's own sessions, design sessions and the turns no manager may resume
//! (`proxy`, `browser`, `cli`, `extension`) are left out.
use crate::logs::redact::{redact_secrets_only, WS};
use regex::{Captures, Regex};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::LazyLock;

use super::restart_news::Scan;
use crate::basic::sessions::{live_id, row_of_provider_id, ALIASES_OF_P1};

/// Most chats listed by name; the rest are counted.
pub const MAX_INTERRUPTED_LISTED: usize = 30;
pub const MAX_BACKGROUND_LISTED: usize = MAX_INTERRUPTED_LISTED;
/// How far back a cut-off turn is looked for, at most, whatever the previous run's start.
pub const INTERRUPTED_LOOKBACK_MS: i64 = 24 * 60 * 60_000;
/// How long before the previous run's end a killed task is taken as killed by the shutdown.
pub const SHUTDOWN_KILL_WINDOW_MS: i64 = 60_000;
/// Tasks listed per chat; the rest are counted.
pub const MAX_TASKS_LISTED: usize = 5;

/// Rows of one trace that close a turn.
const TURN_END_TYPES: [&str; 5] = ["done", "run_failed", "error", "turn_aborted", "run_closed"];
/// Rows only a running turn writes.
const TURN_WORK_TYPES: [&str; 3] = ["tool_use", "text", "thinking"];
/// Origins of a cut-off turn that no manager may be told to resume.
pub const NOT_RESUMABLE_ORIGINS: [&str; 4] = ["proxy", "browser", "cli", "extension"];
const TERMINAL_STATUSES: [&str; 4] = ["completed", "failed", "stopped", "killed"];
/// Terminal statuses a process killed from outside leaves (`stopped` is the chat's own TaskStop).
const KILLED_STATUSES: [&str; 2] = ["failed", "killed"];
/// Rows that mean the CLI holding the session's tasks was closed.
const CLI_CLOSED_TYPES: [&str; 3] = ["run_closed", "run_failed", "turn_aborted"];
/// Tools whose task runs inside the chat's Claude process, which ends with the server.
const IN_PROCESS_TOOLS: [&str; 4] = ["Agent", "Task", "SendMessage", "Skill"];

const CANDIDATES_SQL: &str = "SELECT trace_id, MAX(ts) AS last_ts FROM session_events
  WHERE ts >= ? AND ts < ? AND source <> 'browser' GROUP BY trace_id ORDER BY last_ts DESC LIMIT 500";
const NEWEST_SQL: &str = "SELECT ts FROM session_events WHERE trace_id = ? AND source <> 'browser' ORDER BY seq DESC LIMIT 1";
const TURN_ROWS_SQL: &str = "SELECT ts, type, origin, provider_id, turn_id,
    CASE WHEN type = 'user_message' THEN substr(json_extract(payload_json, '$.text'), 1, 600) END AS text,
    CASE WHEN type IN ('tool_use', 'approval_request') THEN json_extract(payload_json, '$.tool') END AS tool,
    CASE WHEN type IN ('approval_request', 'approval_resolved') THEN json_extract(payload_json, '$.requestId') END AS request_id
  FROM session_events
  WHERE trace_id = ? AND ts < ? AND source <> 'browser' AND type <> 'tool_result'
    AND json_extract(payload_json, '$.parentToolUseId') IS NULL
  ORDER BY seq DESC LIMIT 400";
const FIRST_PROMPT_SQL: &str = "SELECT substr(json_extract(payload_json, '$.text'), 1, 600) AS text FROM session_events
  WHERE trace_id = ? AND type = 'user_message' AND json_extract(payload_json, '$.parentToolUseId') IS NULL ORDER BY seq ASC LIMIT 1";
const TASK_CANDIDATES_SQL: &str = "SELECT trace_id, MAX(ts) AS last_ts FROM session_events
  WHERE ts >= ? AND ts < ? AND type = 'system' AND source <> 'browser' AND json_extract(payload_json, '$.subtype') = 'task_started'
  GROUP BY trace_id ORDER BY last_ts DESC LIMIT 500";
const TASK_ROWS_SQL: &str = "SELECT ts, type, origin, provider_id,
    json_extract(payload_json, '$.subtype') AS subtype,
    json_extract(payload_json, '$.taskId') AS task_id,
    json_extract(payload_json, '$.taskStatus') AS status,
    json_extract(payload_json, '$.taskToolUseId') AS tool_use_id
  FROM session_events
  WHERE trace_id = ? AND ts >= ? AND ts < ? AND source <> 'browser'
    AND (type IN ('run_closed', 'run_failed', 'turn_aborted', 'done')
      OR (type = 'system' AND json_extract(payload_json, '$.subtype') IN ('task_started', 'task_updated', 'task_notification')))
  ORDER BY seq ASC";
const TOOL_SQL: &str = "SELECT json_extract(payload_json, '$.tool') AS tool,
    substr(json_extract(payload_json, '$.input.description'), 1, 600) AS description,
    substr(json_extract(payload_json, '$.input.command'), 1, 2000) AS command,
    substr(json_extract(payload_json, '$.input.to'), 1, 100) AS recipient
  FROM session_events
  WHERE trace_id = ? AND type = 'tool_use' AND ts >= ? AND ts <= ? AND json_extract(payload_json, '$.toolUseId') = ?
  ORDER BY seq DESC LIMIT 1";
const RUN_END_SQL: &str = "SELECT MAX(ts) AS ts FROM session_events WHERE ts >= ? AND ts < ? AND source <> 'browser' AND origin <> 'cli'";

/// What the scans ask of this database about a session.
pub trait ScanDeps {
    /// The id the session goes by now (a Codex chat is renamed on its first turn).
    fn session_of(&self, trace_id: &str) -> String;
    /// Where this database recorded the session; None for one it never recorded (another instance's).
    fn project_path_of(&self, session: &str) -> Option<String>;
    /// The registered project at that path.
    fn project_name_of(&self, path: &str) -> Option<String>;
    fn provider_of(&self, session: &str) -> Option<String>;
    /// The title the chat was given; None when it never was.
    fn title_of(&self, session: &str) -> Option<String>;
    fn is_assistant(&self, session: &str, path: &str) -> bool;
    fn is_design(&self, session: &str) -> bool;
    /// The session id of the project's manager chat.
    fn manager_of(&self, path: &str) -> Option<String>;
    fn parent_of(&self, session: &str) -> Option<String>;
    fn open_cards_of(&self, session: &str) -> u64;
    /// Whether the task's output file was written after `since`; false when not known.
    fn task_output_written_since(&self, _session: &str, _task: &str, _since: i64) -> bool {
        false
    }
}

fn is_js_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// A person's words leave their chat here, so secrets are taken out first; names and paths stay.
pub fn without_secrets(text: Option<&str>) -> Option<String> {
    text.map(|t| if t.is_empty() { String::new() } else { redact_secrets_only(t) })
}

/// The first non-blank line, trimmed, cut to `max` characters with an ellipsis.
pub fn first_line(text: Option<&str>, max: usize) -> Option<String> {
    let line = text.unwrap_or("").split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l).trim_matches(is_js_space)).find(|l| !l.is_empty())?;
    let chars: Vec<char> = line.chars().collect();
    Some(if chars.len() > max { format!("{}…", chars[..max - 1].iter().collect::<String>()) } else { line.to_owned() })
}

const R: &str = "[REDACTED]";

fn rx(pattern: String) -> Regex {
    Regex::new(&pattern).unwrap_or_else(|e| panic!("{pattern}: {e}"))
}

/// The reference's command rules, with JavaScript's `\s`, `\S`, `\w` and `\b` spelled out.
static COMMAND_SECRETS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let s = format!("[{WS}]");
    let ns = format!("[^{WS}]");
    let b = r"(?-u:\b)";
    let w = "[A-Za-z0-9_]";
    let value = format!(r#"("[^"]*"|'[^']*'|{ns}+)"#);
    vec![
        rx(format!(r"(://[^{WS}:/@]+:)[^{WS}@/]+@")),
        rx(format!(r"(?i)((?:^|{s})(?:-u|--user){s}+[^{WS}:]+:){ns}+")),
        rx(format!(r"(?i)((?:^|{s})--?(?:password|passwd|pass|pwd|token|secret|api[-_]?key|access[-_]?key|client[-_]?secret|auth(?:[-_]?token)?|key|credentials?)(?:{s}+|=|:)){value}")),
        rx(format!(r"(?i)({b}sshpass{s}+-p{s}*){ns}+")),
        rx(format!(r"(?i)({b}login{b}[^|;&\n]*?{s}-p{s}+){ns}+")),
        rx(format!(r"(?i)({b}{w}*(?:token|secret|password|passwd|pass|pwd|api_?key|access_?key|credentials?){w}*{s}*={s}*){value}")),
        rx(format!(r#"(?i)(authorization:{s}*(?:bearer|basic|token)?{s}*)[^{WS}"']+"#)),
    ]
});
static GLUED_PASSWORD_TOOLS: LazyLock<Regex> = LazyLock::new(|| rx(r"(?i)(?-u:\b)(?:mysql|mysqldump|mysqladmin|mariadb|mariadb-dump)(?-u:\b)".into()));
static GLUED_PASSWORD: LazyLock<Regex> = LazyLock::new(|| rx(format!("((?:^|[{WS}])-p)([^{WS}]+)")));

/// A background task's command line as the restart news may quote it: the log redaction, then every value that follows
/// a credential-looking flag, assignment or header.
pub fn scrub_command(command: &str) -> String {
    let mut out = redact_secrets_only(command);
    for (i, rule) in COMMAND_SECRETS.iter().enumerate() {
        // The first rule keeps the `@` it matched up to.
        let tail = if i == 0 { "@" } else { "" };
        out = rule.replace_all(&out, |c: &Captures| format!("{}{R}{tail}", &c[1])).into_owned();
    }
    if GLUED_PASSWORD_TOOLS.is_match(&out) {
        out = GLUED_PASSWORD.replace_all(&out, |c: &Captures| if c[2].starts_with(R) { c[0].to_owned() } else { format!("{}{R}", &c[1]) }).into_owned();
    }
    out
}

struct TurnRow {
    ts: i64,
    kind: String,
    origin: String,
    provider_id: Option<String>,
    turn_id: Option<String>,
    text: Option<String>,
    tool: Option<String>,
    request_id: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct CutOff {
    pub prompt: Option<String>,
    pub activity: String,
    pub last_at: i64,
    pub pending_approval: Option<String>,
    pub origin: String,
    pub provider_id: Option<String>,
    pub continued: bool,
}

fn activity_of(row: &TurnRow) -> String {
    match row.kind.as_str() {
        "tool_use" => row.tool.as_ref().map_or("running a tool".into(), |t| format!("running tool {t}")),
        "approval_request" => row.tool.as_ref().map_or("waiting for an approval".into(), |t| format!("waiting for approval of {t}")),
        "approval_resolved" => "just answered an approval".into(),
        "text" => "writing its answer".into(),
        "thinking" => "thinking".into(),
        "user_message" | "context_added" => "starting the turn".into(),
        "system" => "between steps".into(),
        other => other.replace('_', " "),
    }
}

/// What the last turn was doing when the rows (newest first) stop, or None when that turn ended or there is none.
fn cut_off_turn(rows: &[TurnRow]) -> Option<CutOff> {
    let newest = rows.first()?;
    let common = |pending: &Option<String>| (activity_of(newest), newest.ts, pending.clone());
    let mut resolved: HashSet<&str> = HashSet::new();
    let mut pending: Option<String> = None;
    let mut worked = false;
    let mut work_turn: Option<&str> = None;
    for (i, row) in rows.iter().enumerate() {
        // An error the model went on past did not end the turn; one with nothing after it did.
        if row.kind == "error" && i != 0 {
            continue;
        }
        if TURN_END_TYPES.contains(&row.kind.as_str()) {
            if !worked {
                return None;
            }
            let (activity, last_at, pending_approval) = common(&pending);
            if let Some(turn) = work_turn {
                // A follow-up queued while the previous turn ran: its message sits before that turn's end.
                let opener = rows[i + 1..].iter().find(|r| r.kind == "user_message" && r.turn_id.as_deref() == Some(turn));
                let prompt = opener.and_then(|o| first_line(without_secrets(o.text.as_deref()).as_deref(), 160));
                return Some(CutOff {
                    prompt,
                    activity,
                    last_at,
                    pending_approval,
                    origin: opener.map_or(newest.origin.clone(), |o| o.origin.clone()),
                    provider_id: opener.map_or(newest.provider_id.clone(), |o| o.provider_id.clone()),
                    continued: false,
                });
            }
            // The previous turn ended, and a turn nobody opened ran after it without ending.
            return Some(CutOff { prompt: None, activity, last_at, pending_approval, origin: newest.origin.clone(), provider_id: newest.provider_id.clone(), continued: true });
        }
        if TURN_WORK_TYPES.contains(&row.kind.as_str()) {
            if !worked {
                work_turn = row.turn_id.as_deref();
            }
            worked = true;
        }
        if row.kind == "approval_resolved" {
            if let Some(id) = row.request_id.as_deref().filter(|id| !id.is_empty()) {
                resolved.insert(id);
            }
        }
        if row.kind == "approval_request" && pending.is_none() && row.request_id.as_deref().filter(|id| !id.is_empty()).is_none_or(|id| !resolved.contains(id)) {
            pending = Some(row.tool.clone().unwrap_or_else(|| "a tool".into()));
        }
        if row.kind == "user_message" {
            let (activity, last_at, pending_approval) = common(&pending);
            return Some(CutOff {
                prompt: first_line(without_secrets(row.text.as_deref()).as_deref(), 160),
                activity,
                last_at,
                pending_approval,
                origin: row.origin.clone(),
                provider_id: row.provider_id.clone().or_else(|| newest.provider_id.clone()),
                continued: false,
            });
        }
    }
    // The turn's opening message is older than the rows read: still a turn nothing ended.
    let (activity, last_at, pending_approval) = common(&pending);
    Some(CutOff { prompt: None, activity, last_at, pending_approval, origin: newest.origin.clone(), provider_id: newest.provider_id.clone(), continued: false })
}

/// A chat's title as the chat list shows it: a renamed chat's title, else its own first prompt, else `fallback`, else its id.
fn title_for(db: &Connection, deps: &dyn ScanDeps, trace_id: &str, session: &str, fallback: Option<&str>) -> rusqlite::Result<String> {
    if let Some(renamed) = first_line(deps.title_of(session).as_deref(), 120) {
        return Ok(renamed);
    }
    let first: Option<String> = db.query_row(FIRST_PROMPT_SQL, [trace_id], |r| r.get(0)).optional()?.flatten();
    Ok(first_line(without_secrets(first.as_deref()).as_deref(), 120)
        .or_else(|| fallback.map(str::to_owned))
        .unwrap_or_else(|| format!("Session {}", session.chars().take(8).collect::<String>())))
}

fn newest_ts(db: &Connection, trace_id: &str) -> rusqlite::Result<Option<i64>> {
    db.query_row(NEWEST_SQL, [trace_id], |r| r.get(0)).optional()
}

/// Whether any of these traces has a row (other than a browser's) written at or after `since`.
pub fn traces_written_since(db: &Connection, trace_ids: &[String], since: i64) -> rusqlite::Result<bool> {
    for id in trace_ids {
        if newest_ts(db, id)?.is_some_and(|ts| ts >= since) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug, Default)]
pub struct InterruptedScan {
    pub chats: Vec<Value>,
    pub more: u64,
    /// Every cut-off chat found, listed or not.
    pub all_ids: Vec<String>,
}

fn insert_optional(out: &mut serde_json::Map<String, Value>, deps: &dyn ScanDeps, session: &str, path: &str) {
    let cards = deps.open_cards_of(session);
    if cards > 0 {
        out.insert("openCards".into(), json!(cards));
    }
    if deps.manager_of(path).as_deref() == Some(session) {
        out.insert("manager".into(), json!(true));
    }
    if let Some(parent) = deps.parent_of(session) {
        out.insert("parentSessionId".into(), json!(parent));
    }
}

/// Every chat whose last turn of the previous run was left unfinished, newest first. `restart_at` is the new run's start.
pub fn find_interrupted_chats(db: &Connection, deps: &dyn ScanDeps, since: i64, restart_at: i64) -> rusqlite::Result<InterruptedScan> {
    let since = since.max(restart_at - INTERRUPTED_LOOKBACK_MS);
    let candidates: Vec<String> = db.prepare(CANDIDATES_SQL)?.query_map(params![since, restart_at], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut turn_q = db.prepare(TURN_ROWS_SQL)?;
    let mut found: Vec<(i64, Value)> = vec![];
    let mut seen: HashSet<String> = HashSet::new();
    for trace_id in candidates {
        if newest_ts(db, &trace_id)?.is_some_and(|ts| ts >= restart_at) {
            continue; // the new run has taken it up
        }
        let rows: Vec<TurnRow> = turn_q
            .query_map(params![trace_id, restart_at], |r| {
                Ok(TurnRow {
                    ts: r.get(0)?,
                    kind: r.get(1)?,
                    origin: r.get(2)?,
                    provider_id: r.get(3)?,
                    turn_id: r.get(4)?,
                    text: r.get(5)?,
                    tool: r.get(6)?,
                    request_id: r.get(7)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let Some(turn) = cut_off_turn(&rows) else { continue };
        if NOT_RESUMABLE_ORIGINS.contains(&turn.origin.as_str()) {
            continue;
        }
        let session = deps.session_of(&trace_id);
        if !seen.insert(session.clone()) {
            continue;
        }
        // A session this database never recorded, or one outside every registered project, is not ours to report.
        let Some(path) = deps.project_path_of(&session) else { continue };
        if deps.is_assistant(&session, &path) || deps.is_design(&session) {
            continue;
        }
        let Some(project) = deps.project_name_of(&path) else { continue };
        let mut out = serde_json::Map::new();
        out.insert("sessionId".into(), json!(session));
        out.insert("providerId".into(), json!(deps.provider_of(&session).or(turn.provider_id.clone()).unwrap_or_else(|| "claude".into())));
        out.insert("projectName".into(), json!(project));
        out.insert("title".into(), json!(title_for(db, deps, &trace_id, &session, turn.prompt.as_deref())?));
        if let Some(prompt) = &turn.prompt {
            out.insert("prompt".into(), json!(prompt));
        }
        out.insert("activity".into(), json!(turn.activity));
        out.insert("lastAt".into(), json!(turn.last_at));
        if let Some(p) = &turn.pending_approval {
            out.insert("pendingApproval".into(), json!(p));
        }
        if turn.continued {
            out.insert("continued".into(), json!(true));
        }
        insert_optional(&mut out, deps, &session, &path);
        out.insert("restartAt".into(), json!(restart_at));
        found.push((turn.last_at, Value::Object(out)));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let more = found.len().saturating_sub(MAX_INTERRUPTED_LISTED) as u64;
    let all_ids = found.iter().filter_map(|(_, c)| c["sessionId"].as_str().map(str::to_owned)).collect();
    Ok(InterruptedScan { chats: found.into_iter().take(MAX_INTERRUPTED_LISTED).map(|(_, c)| c).collect(), more, all_ids })
}

#[derive(Clone)]
struct TaskRow {
    ts: i64,
    kind: String,
    origin: String,
    provider_id: Option<String>,
    subtype: Option<String>,
    task_id: Option<String>,
    status: Option<String>,
    tool_use_id: Option<String>,
}

#[derive(Clone, Debug)]
struct RunningTask {
    task_id: String,
    started_at: i64,
    tool_use_id: Option<String>,
    origin: String,
    provider_id: Option<String>,
    killed_at_shutdown: bool,
}

/// The CLI's task ids; anything else is not stored, so one odd id cannot void the news.
fn task_id_ok(id: &str) -> bool {
    (1..=100).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// An insertion-ordered map, as the reference's `Map` is: a key set again moves to the end only after a delete.
#[derive(Default)]
struct Ordered(Vec<RunningTask>);
impl Ordered {
    fn take(&mut self, id: &str) -> Option<RunningTask> {
        self.0.iter().position(|t| t.task_id == id).map(|i| self.0.remove(i))
    }
}

/// The tasks a trace's rows (oldest first) leave running, oldest first: started, and neither ended by a terminal status
/// nor by the CLI being closed. With `killed_from`, a task that ended `failed`/`killed` at or after it still counts.
fn running_tasks(rows: &[TaskRow], killed_from: Option<i64>) -> Vec<RunningTask> {
    let (mut running, mut killed) = (Ordered::default(), Ordered::default());
    for row in rows {
        if CLI_CLOSED_TYPES.contains(&row.kind.as_str()) {
            running.0.clear();
            killed.0.clear();
            continue;
        }
        if row.kind == "done" {
            killed.0.clear();
            continue;
        }
        let Some(id) = row.task_id.as_deref().filter(|id| task_id_ok(id)) else { continue };
        if row.status.as_deref().is_some_and(|s| TERMINAL_STATUSES.contains(&s)) {
            let task = running.take(id);
            if let (Some(task), Some(from)) = (task, killed_from) {
                if row.ts >= from && KILLED_STATUSES.contains(&row.status.as_deref().unwrap_or("")) {
                    killed.take(id);
                    killed.0.push(RunningTask { killed_at_shutdown: true, ..task });
                }
            }
            continue;
        }
        // An agent woken again by SendMessage starts the same task id again: it runs from then on.
        if row.subtype.as_deref() == Some("task_started") {
            running.take(id);
            killed.take(id);
            running.0.push(RunningTask { task_id: id.to_owned(), started_at: row.ts, tool_use_id: row.tool_use_id.clone(), origin: row.origin.clone(), provider_id: row.provider_id.clone(), killed_at_shutdown: false });
        }
    }
    let mut out: Vec<RunningTask> = running.0.into_iter().chain(killed.0).collect();
    out.sort_by_key(|t| t.started_at);
    out
}

/// What a task's state is after the restart, by the evidence there is.
fn task_state(tool: &str, output_written: bool) -> &'static str {
    if output_written {
        "alive"
    } else if IN_PROCESS_TOOLS.contains(&tool) {
        "stopped"
    } else {
        "unknown"
    }
}

#[derive(Debug, Default)]
pub struct BackgroundScan {
    pub chats: Vec<Value>,
    /// For chats listed as cut off, the background work the shutdown killed, by session id.
    pub killed_in_cut_off: HashMap<String, Vec<Value>>,
    pub more: u64,
}

/// Every chat that was between turns with background work running when the previous run ended, newest first. `skip`
/// holds the chats listed as cut off. `run_end` is when the previous run stopped, when it wrote its stop.
pub fn find_background_work_chats(db: &Connection, deps: &dyn ScanDeps, since: i64, restart_at: i64, run_end: Option<i64>, skip: &HashSet<String>) -> rusqlite::Result<BackgroundScan> {
    let since = since.max(restart_at - INTERRUPTED_LOOKBACK_MS);
    let run_end = match run_end {
        Some(at) => Some(at),
        None => db.query_row(RUN_END_SQL, params![since, restart_at], |r| r.get::<_, Option<i64>>(0))?,
    };
    let killed_from = run_end.map(|at| at - SHUTDOWN_KILL_WINDOW_MS);
    let candidates: Vec<String> = db.prepare(TASK_CANDIDATES_SQL)?.query_map(params![since, restart_at], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut task_q = db.prepare(TASK_ROWS_SQL)?;
    let mut tool_q = db.prepare(TOOL_SQL)?;
    let mut found: Vec<(i64, Value)> = vec![];
    let mut killed_in_cut_off: HashMap<String, Vec<Value>> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    for trace_id in candidates {
        let Some(newest) = newest_ts(db, &trace_id)?.filter(|ts| *ts < restart_at) else { continue };
        let rows: Vec<TaskRow> = task_q
            .query_map(params![trace_id, since, restart_at], |r| {
                Ok(TaskRow {
                    ts: r.get(0)?,
                    kind: r.get(1)?,
                    origin: r.get(2)?,
                    provider_id: r.get(3)?,
                    subtype: r.get(4).ok().flatten(),
                    task_id: r.get(5).ok().flatten(),
                    status: r.get(6).ok().flatten(),
                    tool_use_id: r.get(7).ok().flatten(),
                })
            })?
            .collect::<Result<_, _>>()?;
        let running: Vec<RunningTask> = running_tasks(&rows, killed_from).into_iter().filter(|t| !NOT_RESUMABLE_ORIGINS.contains(&t.origin.as_str())).collect();
        if running.is_empty() {
            continue;
        }
        let session = deps.session_of(&trace_id);
        let mut describe = |list: Vec<RunningTask>| -> rusqlite::Result<Vec<Value>> {
            let mut list = list;
            list.sort_by(|a, b| b.started_at.cmp(&a.started_at));
            let mut out = vec![];
            for t in list {
                let call: Option<(Option<String>, Option<String>, Option<String>, Option<String>)> = match &t.tool_use_id {
                    Some(use_id) => tool_q.query_row(params![trace_id, since, t.started_at, use_id], |r| Ok((r.get(0).ok().flatten(), r.get(1).ok().flatten(), r.get(2).ok().flatten(), r.get(3).ok().flatten()))).optional()?,
                    None => None,
                };
                let (tool, description, command, recipient) = call.unwrap_or_default();
                let tool = first_line(tool.as_deref(), 60).unwrap_or_else(|| "unknown tool".into());
                let said = description.or_else(|| recipient.filter(|r| !r.is_empty()).map(|r| format!("message to agent {r}")));
                let description = first_line(without_secrets(said.as_deref()).as_deref(), 160);
                // The command only when nothing says what the task was for: it is where credentials sit.
                let command = if description.is_some() { None } else { first_line(command.filter(|c| !c.is_empty()).map(|c| scrub_command(&c)).as_deref(), 160) };
                let written = deps.task_output_written_since(&session, &t.task_id, restart_at);
                let mut task = serde_json::Map::new();
                task.insert("taskId".into(), json!(t.task_id));
                task.insert("tool".into(), json!(tool));
                task.insert("startedAt".into(), json!(t.started_at));
                task.insert("state".into(), json!(task_state(&tool, written)));
                if let Some(d) = description {
                    task.insert("description".into(), json!(d));
                }
                if let Some(c) = command {
                    task.insert("command".into(), json!(c));
                }
                out.push(Value::Object(task));
            }
            Ok(out)
        };
        if skip.contains(&session) {
            // Listed as cut off: only what the shutdown killed is kept, for that entry to name.
            let killed: Vec<RunningTask> = running.iter().filter(|t| t.killed_at_shutdown).cloned().collect();
            if !killed.is_empty() && !killed_in_cut_off.contains_key(&session) {
                let mut tasks = describe(killed)?;
                tasks.truncate(MAX_TASKS_LISTED);
                killed_in_cut_off.insert(session, tasks);
            }
            continue;
        }
        if !seen.insert(session.clone()) {
            continue;
        }
        let Some(path) = deps.project_path_of(&session) else { continue };
        if deps.is_assistant(&session, &path) || deps.is_design(&session) {
            continue;
        }
        let Some(project) = deps.project_name_of(&path) else { continue };
        let first_provider = running[0].provider_id.clone();
        let tasks = describe(running)?;
        let mut out = serde_json::Map::new();
        out.insert("sessionId".into(), json!(session));
        out.insert("providerId".into(), json!(deps.provider_of(&session).or(first_provider).unwrap_or_else(|| "claude".into())));
        out.insert("projectName".into(), json!(project));
        out.insert("title".into(), json!(title_for(db, deps, &trace_id, &session, None)?));
        out.insert("lastAt".into(), json!(newest));
        out.insert("tasks".into(), json!(tasks.iter().take(MAX_TASKS_LISTED).collect::<Vec<_>>()));
        if tasks.len() > MAX_TASKS_LISTED {
            out.insert("moreTasks".into(), json!(tasks.len() - MAX_TASKS_LISTED));
        }
        insert_optional(&mut out, deps, &session, &path);
        out.insert("restartAt".into(), json!(restart_at));
        found.push((newest, Value::Object(out)));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let more = found.len().saturating_sub(MAX_BACKGROUND_LISTED) as u64;
    Ok(BackgroundScan { chats: found.into_iter().take(MAX_BACKGROUND_LISTED).map(|(_, c)| c).collect(), killed_in_cut_off, more })
}

/// The cut-off chats with each chat's background work the shutdown killed named on it.
pub fn with_killed_tasks(cut_off: Vec<Value>, background: &BackgroundScan) -> Vec<Value> {
    cut_off
        .into_iter()
        .map(|mut c| {
            if let Some(tasks) = c["sessionId"].as_str().and_then(|id| background.killed_in_cut_off.get(id)) {
                c["killedTasks"] = json!(tasks);
            }
            c
        })
        .collect()
}

/// Both scans for a start whose previous run began at `since` (and stopped at `run_end`, when it wrote its stop).
pub fn scan(db: &Connection, deps: &dyn ScanDeps, since: i64, restart_at: i64, run_end: Option<i64>) -> rusqlite::Result<(Scan, Scan)> {
    let cut_off = find_interrupted_chats(db, deps, since, restart_at)?;
    // Every cut-off chat, the unlisted ones too: a chat past the list's cap was still mid-turn.
    let skip: HashSet<String> = cut_off.all_ids.iter().cloned().collect();
    let background = find_background_work_chats(db, deps, since, restart_at, run_end, &skip).unwrap_or_else(|e| {
        log_warn!("restart-news", "could not read which chats' background work the restart stopped: {e}");
        BackgroundScan::default()
    });
    let chats = with_killed_tasks(cut_off.chats, &background);
    Ok((Scan { chats, more: cut_off.more }, Scan { chats: background.chats, more: background.more }))
}

/// Where the Claude CLI may keep its task files on this machine.
pub fn claude_task_bases() -> Vec<PathBuf> {
    let tmp = std::env::temp_dir();
    let mut bases = vec![tmp.join("claude")];
    if let Some(uid) = crate::platform::current_uid() {
        bases.push(tmp.join(format!("claude-{uid}")));
        bases.push(PathBuf::from(format!("/tmp/claude-{uid}")));
    }
    let mut seen = HashSet::new();
    bases.retain(|b| seen.insert(b.clone()));
    bases
}

/// Answers, for one task, whether its output file `<base>/<folder>/<session>/tasks/<task>.output` was modified after
/// `since`. Each base is listed once per probe; a base another user owns is skipped.
pub struct TaskOutputProbe {
    bases: Vec<PathBuf>,
    folders: std::sync::Mutex<Option<Vec<PathBuf>>>,
    sessions: std::sync::Mutex<HashMap<String, Vec<PathBuf>>>,
}

impl TaskOutputProbe {
    pub fn new(bases: Vec<PathBuf>) -> Self {
        Self { bases, folders: Default::default(), sessions: Default::default() }
    }

    fn folders(&self) -> Vec<PathBuf> {
        let mut cached = self.folders.lock().unwrap();
        cached
            .get_or_insert_with(|| {
                let mut out = vec![];
                for base in &self.bases {
                    if !crate::platform::is_path_owned_by_current_user(base).unwrap_or(false) {
                        continue;
                    }
                    for entry in std::fs::read_dir(base).into_iter().flatten().flatten() {
                        out.push(entry.path());
                    }
                }
                out
            })
            .clone()
    }

    fn dirs_of(&self, session: &str) -> Vec<PathBuf> {
        if let Some(dirs) = self.sessions.lock().unwrap().get(session) {
            return dirs.clone();
        }
        let dirs: Vec<PathBuf> = self.folders().into_iter().map(|f| f.join(session).join("tasks")).filter(|d| d.is_dir()).collect();
        self.sessions.lock().unwrap().insert(session.to_owned(), dirs.clone());
        dirs
    }

    pub fn written_since(&self, session: &str, task: &str, since: i64) -> bool {
        let ok = |id: &str| (1..=200).contains(&id.len()) && !id.starts_with('.') && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
        // Both ids come from the trace: anything that could step out of the folder is not a task of ours.
        if !ok(session) || !ok(task) {
            return false;
        }
        self.dirs_of(session).iter().any(|dir| {
            std::fs::metadata(dir.join(format!("{task}.output")))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .is_some_and(|d| d.as_secs_f64() * 1000.0 > since as f64)
        })
    }
}

/// This database's answers for the scans (`liveInterruptedChatDeps`); open cards are counted once, up front.
pub struct LiveDeps<'a> {
    pub db: &'a Connection,
    pub open_cards: HashMap<String, u64>,
    pub provider: Box<dyn Fn(&str) -> Option<String> + 'a>,
    pub probe: Option<TaskOutputProbe>,
}

fn canonical(db: &Connection, id: &str) -> String {
    live_id(db, id)
}

/// `sql` with `ALIASES` replaced by every id the chat `?1` went by.
fn aliased(sql: &str) -> String {
    sql.replace("ALIASES", ALIASES_OF_P1)
}

impl<'a> LiveDeps<'a> {
    pub fn new(db: &'a Connection, provider: Box<dyn Fn(&str) -> Option<String> + 'a>, probe: Option<TaskOutputProbe>) -> Self {
        let mut open_cards: HashMap<String, u64> = HashMap::new();
        let kinds = super::card_store::WAITING_CARD_KINDS.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(",");
        let ids: Vec<String> = db
            .prepare(&format!("SELECT session_id FROM assistant_cards WHERE status='open' AND kind IN ({kinds}) AND session_id IS NOT NULL AND session_id<>'' ORDER BY created_at"))
            .and_then(|mut q| q.query_map([], |r| r.get(0))?.collect())
            .unwrap_or_default();
        for id in ids {
            *open_cards.entry(canonical(db, &id)).or_default() += 1;
        }
        Self { db, open_cards, provider, probe }
    }
}

impl ScanDeps for LiveDeps<'_> {
    fn session_of(&self, trace_id: &str) -> String {
        canonical(self.db, trace_id)
    }
    fn project_path_of(&self, session: &str) -> Option<String> {
        self.db
            .query_row(
                &aliased("SELECT p.path FROM chat_sessions s JOIN projects p ON p.name=s.project WHERE s.id IN ALIASES"),
                [session],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }
    fn project_name_of(&self, path: &str) -> Option<String> {
        self.db.query_row("SELECT name FROM projects WHERE path=?1", [path], |r| r.get(0)).optional().ok().flatten()
    }
    fn provider_of(&self, session: &str) -> Option<String> {
        // A chat of another provider (Antigravity, Cursor) is recorded beside its session row.
        let other: Option<String> = self.db.query_row(&aliased("SELECT provider FROM other_chat_providers WHERE id IN ALIASES"), [session], |r| r.get(0)).optional().ok().flatten();
        other.or_else(|| (self.provider)(session))
    }
    fn title_of(&self, session: &str) -> Option<String> {
        self.db
            .query_row(
                &aliased("SELECT title FROM session_titles WHERE session_id IN ALIASES ORDER BY session_id=?1 DESC LIMIT 1"),
                [session],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }
    fn is_assistant(&self, session: &str, _path: &str) -> bool {
        self.db
            .query_row(
                &aliased("SELECT EXISTS(SELECT 1 FROM assistant_sessions WHERE id IN ALIASES)"),
                [session],
                |r| r.get(0),
            )
            .unwrap_or(false)
    }
    fn is_design(&self, session: &str) -> bool {
        self.db
            .query_row(&aliased("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id IN ALIASES)"), [session], |r| r.get(0))
            .unwrap_or(false)
    }
    fn manager_of(&self, path: &str) -> Option<String> {
        // By key, as every other manager lookup: a manager imported from TS on Windows keeps TS's lower-cased
        // `project_path`, and only its `project_key` is rewritten to the project's path.
        let id: Option<String> = self
            .db
            .query_row(
                "SELECT session_id FROM manager_chats WHERE project_key=?1 OR project_path=?1 ORDER BY project_key=?1 DESC LIMIT 1",
                [path],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        id.map(|id| canonical(self.db, &id))
    }
    fn parent_of(&self, session: &str) -> Option<String> {
        let parent: Option<String> = self
            .db
            .query_row(&aliased("SELECT parent FROM chat_spawns WHERE child IN ALIASES LIMIT 1"), [session], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        parent.map(|p| canonical(self.db, &p))
    }
    fn open_cards_of(&self, session: &str) -> u64 {
        self.open_cards.get(session).copied().unwrap_or(0)
    }
    fn task_output_written_since(&self, session: &str, task: &str, since: i64) -> bool {
        self.probe.as_ref().is_some_and(|p| p.written_since(session, task, since))
    }
}

/// Whether a chat the news lists still waits: this database still knows it, and none of the traces it went by has a
/// row since the restart that found it (`stillCutOffLive`).
pub fn still_cut_off(db: &Connection, trace: &Connection, session: &str, restart_at: i64) -> bool {
    let deps = LiveDeps { db, open_cards: HashMap::new(), provider: Box::new(|_| None), probe: None };
    if deps.project_path_of(session).is_none() {
        return false;
    }
    let mut aliases: Vec<String> = vec![session.to_owned()];
    if let Some(id) = row_of_provider_id(db, session) {
        aliases.push(id);
    }
    let mut traces: Vec<String> = vec![];
    for alias in aliases {
        let root: String = trace.query_row("SELECT coalesce((SELECT trace_id FROM trace_aliases WHERE alias_id=?1),?1)", [&alias], |r| r.get(0)).unwrap_or(alias);
        if !traces.contains(&root) {
            traces.push(root);
        }
    }
    !traces_written_since(trace, &traces, restart_at).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(Value);
    impl Fake {
        fn str(&self, map: &str, key: &str) -> Option<String> {
            self.0[map][key].as_str().map(str::to_owned)
        }
        fn has(&self, list: &str, id: &str) -> bool {
            self.0[list].as_array().is_some_and(|a| a.iter().any(|x| x == id))
        }
    }
    impl ScanDeps for Fake {
        fn session_of(&self, trace_id: &str) -> String {
            self.str("sessions", trace_id).unwrap_or_else(|| trace_id.to_owned())
        }
        fn project_path_of(&self, session: &str) -> Option<String> {
            self.str("paths", session)
        }
        fn project_name_of(&self, path: &str) -> Option<String> {
            self.str("projects", path)
        }
        fn provider_of(&self, session: &str) -> Option<String> {
            self.str("providers", session)
        }
        fn title_of(&self, session: &str) -> Option<String> {
            self.str("titles", session)
        }
        fn is_assistant(&self, session: &str, _: &str) -> bool {
            self.has("assistants", session)
        }
        fn is_design(&self, session: &str) -> bool {
            self.has("designs", session)
        }
        fn manager_of(&self, path: &str) -> Option<String> {
            self.str("managers", path)
        }
        fn parent_of(&self, session: &str) -> Option<String> {
            self.str("parents", session)
        }
        fn open_cards_of(&self, session: &str) -> u64 {
            self.0["cards"][session].as_u64().unwrap_or(0)
        }
        fn task_output_written_since(&self, session: &str, task: &str, _: i64) -> bool {
            self.0["outputs"].as_array().is_some_and(|a| a.iter().any(|p| p[0] == session && p[1] == task))
        }
    }

    fn trace_db(rows: &[Value], at: i64) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE session_events (trace_id TEXT NOT NULL, seq INTEGER NOT NULL, turn_id TEXT, ts INTEGER NOT NULL, source TEXT NOT NULL,
               origin TEXT NOT NULL, provider_id TEXT, ref_id TEXT, type TEXT NOT NULL, payload_json TEXT NOT NULL, PRIMARY KEY (trace_id, seq));
             CREATE TABLE trace_aliases (alias_id TEXT PRIMARY KEY, trace_id TEXT NOT NULL, ts INTEGER NOT NULL);",
        )
        .unwrap();
        let mut seqs: HashMap<String, i64> = HashMap::new();
        for r in rows {
            let trace = r[0].as_str().unwrap();
            let seq = seqs.entry(trace.to_owned()).or_default();
            *seq += 1;
            db.execute(
                "INSERT INTO session_events (trace_id, seq, turn_id, ts, source, origin, provider_id, type, payload_json) VALUES (?,?,?,?,?,?,?,?,?)",
                params![trace, *seq, r[1].as_str(), at + r[2].as_i64().unwrap(), r[3].as_str(), r[4].as_str(), r[5].as_str(), r[6].as_str(), r[7].to_string()],
            )
            .unwrap();
        }
        db
    }

    #[test]
    fn the_scans_match_the_pinned_reference() {
        let input: Value = serde_json::from_str(include_str!("../../../tests/contracts/restart-scan-traces/cases.json")).unwrap();
        let golden: Value = serde_json::from_str(include_str!("../../../tests/contracts/restart-scan-traces/cases.golden.json")).unwrap();
        let at = input["restartAt"].as_i64().unwrap();
        for (case, want) in input["cases"].as_array().unwrap().iter().zip(golden["cases"].as_array().unwrap()) {
            let db = trace_db(case["rows"].as_array().unwrap(), at);
            let deps = Fake(case["facts"].clone());
            let run_end = case["runEnd"].as_i64().map(|e| at + e);
            let (cut, bg) = scan(&db, &deps, at + case["since"].as_i64().unwrap(), at, run_end).unwrap();
            let got = json!({"name": case["name"], "cutOff": {"chats": cut.chats, "more": cut.more}, "background": {"chats": bg.chats, "more": bg.more}});
            assert_eq!(got.to_string(), want.to_string(), "{}", case["name"]);
        }
        let commands: Vec<Value> = input["commands"].as_array().unwrap().iter().map(|c| json!(scrub_command(c.as_str().unwrap()))).collect();
        assert_eq!(json!(commands), golden["commands"]);
        let lines: Vec<Value> = input["lines"].as_array().unwrap().iter().map(|l| json!(first_line(l[0].as_str(), l[1].as_u64().unwrap() as usize))).collect();
        assert_eq!(json!(lines), golden["lines"]);
    }

    #[test]
    fn a_listed_chat_waits_until_any_trace_it_went_by_is_written_again() {
        let main = Connection::open_in_memory().unwrap();
        main.execute_batch(
            "CREATE TABLE projects(name TEXT PRIMARY KEY, path TEXT NOT NULL);
             CREATE TABLE chat_sessions(id TEXT PRIMARY KEY, project TEXT, title TEXT NOT NULL, created TEXT NOT NULL);
             CREATE TABLE codex_sessions(id TEXT PRIMARY KEY, thread_id TEXT UNIQUE);
             CREATE TABLE antigravity_sessions(id TEXT PRIMARY KEY, acp_id TEXT);
             CREATE TABLE cursor_sessions(id TEXT PRIMARY KEY, cli_id TEXT);
             INSERT INTO projects VALUES('shop','/work/shop');
             INSERT INTO chat_sessions VALUES('draft','shop','','now');
             INSERT INTO chat_sessions VALUES('agy-row','shop','','now');
             INSERT INTO chat_sessions VALUES('cur-row','shop','','now');
             INSERT INTO codex_sessions VALUES('draft','thread');
             INSERT INTO antigravity_sessions VALUES('agy-row','acp-1');
             INSERT INTO cursor_sessions VALUES('cur-row','cli-1');",
        )
        .unwrap();
        // Every provider's later id is the one a chat goes by, and the row behind it is one of its aliases.
        for (row, live) in [("draft", "thread"), ("agy-row", "acp-1"), ("cur-row", "cli-1")] {
            assert_eq!(canonical(&main, row), live);
            assert_eq!(canonical(&main, live), live);
            let trace = trace_db(&[json!([row, "t", -10, "server", "ws", "claude", "user_message", {"type": "user_message"}])], 1000);
            assert!(still_cut_off(&main, &trace, live, 1000), "{live}");
            trace.execute(&format!("INSERT INTO session_events VALUES('{row}',2,NULL,1005,'agent','ws','claude',NULL,'text','{{}}')"), []).unwrap();
            assert!(!still_cut_off(&main, &trace, live, 1000), "{live}: its row's trace was written after the restart");
            let deps = LiveDeps { db: &main, open_cards: HashMap::new(), provider: Box::new(|_| None), probe: None };
            assert_eq!(deps.project_path_of(live).as_deref(), Some("/work/shop"), "{live}");
        }
        let trace = trace_db(&[json!(["draft", "t", -10, "server", "ws", "codex", "user_message", {"type": "user_message"}])], 1000);
        assert!(still_cut_off(&main, &trace, "thread", 1000));
        assert!(!still_cut_off(&main, &trace, "gone", 1000), "a chat the database no longer knows is not waiting");
        trace.execute("INSERT INTO session_events VALUES('draft',2,NULL,1005,'agent','ws','codex',NULL,'text','{}')", []).unwrap();
        assert!(!still_cut_off(&main, &trace, "thread", 1000), "the draft's trace was written after the restart");
        // A trace filed under another root through a rename counts as the chat's too.
        let trace = trace_db(&[json!(["root", "t", 5, "agent", "ws", "codex", "text", {}])], 1000);
        trace.execute("INSERT INTO trace_aliases VALUES('thread','root',0)", []).unwrap();
        assert!(!still_cut_off(&main, &trace, "thread", 1000));
    }

    /// A manager imported from TS on Windows: its key is the project's path, its `project_path` still TS's spelling.
    #[test]
    fn the_news_finds_a_manager_by_its_key_when_its_path_is_spelled_otherwise() {
        let main = Connection::open_in_memory().unwrap();
        main.execute_batch(
            r"CREATE TABLE codex_sessions(id TEXT PRIMARY KEY, thread_id TEXT UNIQUE);
              CREATE TABLE antigravity_sessions(id TEXT PRIMARY KEY, acp_id TEXT);
              CREATE TABLE cursor_sessions(id TEXT PRIMARY KEY, cli_id TEXT);
              CREATE TABLE manager_chats(project_key TEXT PRIMARY KEY, project_path TEXT, session_id TEXT);
              INSERT INTO manager_chats VALUES('C:\Users\PC\ppm','c:\users\pc\ppm','mgr'),('/work/shop','/work/shop','shop-mgr');",
        )
        .unwrap();
        let deps = LiveDeps { db: &main, open_cards: HashMap::new(), provider: Box::new(|_| None), probe: None };
        assert_eq!(deps.manager_of(r"C:\Users\PC\ppm").as_deref(), Some("mgr"));
        assert_eq!(deps.manager_of("/work/shop").as_deref(), Some("shop-mgr"));
        assert_eq!(deps.manager_of("/work/other"), None);
    }

    #[test]
    fn a_task_output_file_counts_only_under_this_users_folder_and_only_after_the_restart() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = dir.path().join("claude-x").join("folder").join("sess-1").join("tasks");
        std::fs::create_dir_all(&tasks).unwrap();
        std::fs::write(tasks.join("task1.output"), "x").unwrap();
        let probe = TaskOutputProbe::new(vec![dir.path().join("claude-x")]);
        assert!(probe.written_since("sess-1", "task1", 0));
        assert!(!probe.written_since("sess-1", "task1", i64::MAX / 2));
        assert!(!probe.written_since("sess-1", "../tasks/task1", 0));
        assert!(!probe.written_since(".hidden", "task1", 0));
        assert!(!probe.written_since("sess-2", "task1", 0));
    }
}
