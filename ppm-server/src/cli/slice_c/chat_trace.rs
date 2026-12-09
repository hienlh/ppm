//! `ppm chat trace <session-id>` (ppm-rs's own, docs/deviations.md): what a chat's runs recorded in `session-trace.db`, the
//! file the session timeline (`GET /api/trace/sessions/:id`) reads. Read-only and bounded: the newest `--limit` events
//! (filtered by turn or type inside SQLite, each payload cut to its head there), never the whole file, which runs to
//! hundreds of MB. The file is opened read-only with `busy_timeout` set before anything else, because the running server
//! writes it. Payloads have their secrets masked as `ppm logs` masks its lines.
//!
//! A trace holds the whole conversation, so from an AI chat only a chat of the project the command runs in (its folder,
//! or `-p`) is read: never the PPM Assistant's chats (the user's Telegram messages and notebook), another project's, or
//! a chat an extension runs. Like every "refused from an AI chat" in the CLI this is advisory (`PPM_AI_CHAT` can be
//! dropped); the shell's approval card is the control.

use super::project_ctx::{current_project_name, fail, is_assistant_project, open_db_readonly_if_present, resolve_chat_target, table_exists, C_DIM, C_RESET};
use crate::cli::{
    client::{in_ai_chat, CliContext},
    slice_d::cmdr::{Cmd, Matches},
};
use chrono::TimeZone;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

const C_BOLD: &str = "\x1b[1m";
const MAX_LIMIT: i64 = 1000;
const MAX_KINDS: usize = 20;
/// What is read of a payload, in characters: SQLite cuts it, so a 1 MB row never reaches this process whole.
const PAYLOAD_HEAD: i64 = 4096;
/// What a line of the text output shows of a payload.
const LINE_PAYLOAD: usize = 240;

pub(super) fn command() -> Cmd {
    Cmd::new("trace <session-id>", "Show what a chat's runs recorded in the session trace, newest last, secrets masked")
        .opt_default("-n, --limit <n>", "Events to show, the newest (at most 1000)", "\"50\"")
        .opt("--turn <turnId>", "Only this turn's events")
        .opt("--kind <types>", "Only these event types, comma-separated (e.g. user_message,tool_use,error)")
        .opt("-p, --project <name>", "The project the command runs in (default: this folder's); an AI chat reads only its chats")
        .opt("--json", "Print JSON")
}

pub(super) struct TraceQuery {
    pub session: String,
    pub limit: i64,
    pub turn: Option<String>,
    pub kinds: Vec<String>,
}

#[derive(Debug)]
pub(super) struct TraceEvent {
    pub seq: i64,
    pub turn_id: Option<String>,
    pub ts: i64,
    pub source: String,
    pub origin: String,
    pub provider_id: Option<String>,
    pub kind: String,
    /// The payload's head, secrets masked.
    pub payload: String,
    /// The payload's whole length, in characters.
    pub payload_chars: i64,
}

#[derive(Debug)]
pub(super) enum Trace {
    NoFile,
    Events { trace_id: String, events: Vec<TraceEvent> },
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    let mut session = m.arg(0).unwrap_or_default().trim().to_owned();
    if session.is_empty() {
        fail("Give the chat's session id");
    }
    if in_ai_chat() {
        session = ai_chat_target(&ctx, &session, m.value("--project")).unwrap_or_else(|why| fail(&why));
    }
    let raw = m.value("--limit").unwrap_or("50");
    let limit = super::schedule::js_num(raw);
    if !(limit.fract() == 0.0 && (1.0..=MAX_LIMIT as f64).contains(&limit)) {
        fail(&format!("--limit takes a whole number from 1 to {MAX_LIMIT} (got \"{raw}\")"));
    }
    let kinds: Vec<String> = m.value("--kind").map(|k| k.split(',').map(str::trim).filter(|k| !k.is_empty()).map(str::to_owned).collect()).unwrap_or_default();
    if kinds.len() > MAX_KINDS {
        fail(&format!("--kind takes at most {MAX_KINDS} types"));
    }
    let q = TraceQuery { session: session.clone(), limit: limit as i64, turn: m.value("--turn").map(str::to_owned).filter(|t| !t.is_empty()), kinds };
    let trace = read_trace(&ctx.home.join("session-trace.db"), &q).unwrap_or_else(|e| fail(&format!("Could not read the session trace: {e}")));
    if m.flag("--json") {
        println!("{}", serde_json::to_string_pretty(&trace_json(&q, &trace)).unwrap_or_default());
    } else {
        print!("{}", render(&q, &trace));
    }
}

/// The chat an AI chat may read the trace of: one PPM records under the project the command runs in (`project_flag`, else
/// the folder), and neither the PPM Assistant's nor one an extension runs. `Err` says why not and what to do instead.
pub(super) fn ai_chat_target(ctx: &CliContext, session: &str, project_flag: Option<&str>) -> Result<String, String> {
    const ASK: &str = "Give the user the command to run themselves.";
    let here = current_project_name(ctx, project_flag)
        .map_err(|e| format!("Not run: {e}. From an AI chat, `ppm chat trace` reads only chats of the project it runs in."))?;
    let assistant = format!("Not run: an AI chat does not read the PPM Assistant's chats, which hold the user's Telegram messages and notes. {ASK}");
    if is_assistant_project(&here) {
        return Err(assistant);
    }
    let target = resolve_chat_target(ctx, session, None)
        .map_err(|e| format!("Not run: {e}. From an AI chat, `ppm chat trace` reads only chats PPM records under this project (\"{here}\")."))?;
    if is_assistant_project(&target.project) {
        return Err(assistant);
    }
    if target.project != here {
        return Err(format!(
            "Not run: chat {} belongs to project \"{}\", and from an AI chat `ppm chat trace` reads only chats of this project (\"{here}\"). {ASK}",
            target.id, target.project
        ));
    }
    if let Some(owner) = extension_owner(ctx, &target.id)? {
        return Err(format!("Not run: chat {} is run by the extension {owner}, and an AI chat does not read its trace. {ASK}", target.id));
    }
    Ok(target.id)
}

/// The extension that runs this chat, if one does (`extension_sessions`).
fn extension_owner(ctx: &CliContext, id: &str) -> Result<Option<String>, String> {
    let Some(db) = open_db_readonly_if_present(ctx)? else { return Ok(None) };
    if !table_exists(&db, "extension_sessions")? {
        return Ok(None);
    }
    db.query_row("SELECT owner FROM extension_sessions WHERE id = ?1", [id], |r| r.get(0)).optional().map_err(|e| e.to_string())
}

/// Read-only, `busy_timeout` first: the running server writes this file. `query_only` keeps even a mistake from writing.
fn open_read_only(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch("PRAGMA query_only=ON;")?;
    Ok(db)
}

/// The newest `limit` events of the chat (under its root trace id, and the rows that name it or one of its other ids, as
/// the timeline reads them), oldest first.
pub(super) fn read_trace(path: &Path, q: &TraceQuery) -> Result<Trace, String> {
    if !path.is_file() {
        return Ok(Trace::NoFile);
    }
    let db = open_read_only(path).map_err(|e| e.to_string())?;
    let has_events: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='session_events')", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if !has_events {
        return Ok(Trace::Events { trace_id: q.session.clone(), events: vec![] });
    }
    let has_aliases: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='trace_aliases')", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let trace_id: String = if has_aliases {
        db.query_row("SELECT trace_id FROM trace_aliases WHERE alias_id = ?", [&q.session], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?
            .unwrap_or_else(|| q.session.clone())
    } else {
        q.session.clone()
    };
    let mut ids = vec![trace_id.clone()];
    if has_aliases {
        let mut st = db.prepare("SELECT alias_id FROM trace_aliases WHERE trace_id = ? LIMIT 1000").map_err(|e| e.to_string())?;
        ids.extend(st.query_map([&trace_id], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?.filter_map(Result::ok));
    }
    // Every parameter is numbered: SQLite numbers a bare `?` after the highest it has seen, and the payload cut comes first.
    let mut args: Vec<rusqlite::types::Value> = vec![PAYLOAD_HEAD.into(), q.limit.into(), trace_id.clone().into()];
    let mark = |args: &mut Vec<rusqlite::types::Value>, v: rusqlite::types::Value| {
        args.push(v);
        format!("?{}", args.len())
    };
    let id_marks: Vec<String> = ids.into_iter().map(|id| mark(&mut args, id.into())).collect();
    let mut filter = String::new();
    if let Some(turn) = &q.turn {
        filter.push_str(&format!(" AND turn_id = {}", mark(&mut args, turn.clone().into())));
    }
    if !q.kinds.is_empty() {
        let marks: Vec<String> = q.kinds.iter().map(|k| mark(&mut args, k.clone().into())).collect();
        filter.push_str(&format!(" AND type IN ({})", marks.join(",")));
    }
    let sql = format!(
        "SELECT seq, turn_id, ts, source, origin, provider_id, type, substr(payload_json, 1, ?1), length(payload_json)
         FROM session_events WHERE (trace_id = ?3 OR ref_id IN ({})){filter}
         ORDER BY ts DESC, seq DESC LIMIT ?2",
        id_marks.join(","),
    );
    let mut st = db.prepare(&sql).map_err(|e| e.to_string())?;
    let mut events: Vec<TraceEvent> = st
        .query_map(rusqlite::params_from_iter(args), |r| {
            Ok(TraceEvent {
                seq: r.get(0)?,
                turn_id: r.get(1)?,
                ts: r.get(2)?,
                source: r.get(3)?,
                origin: r.get(4)?,
                provider_id: r.get(5)?,
                kind: r.get(6)?,
                payload: crate::logs::redact::redact_secrets_only(&r.get::<_, String>(7)?),
                payload_chars: r.get(8)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    events.reverse();
    Ok(Trace::Events { trace_id, events })
}

fn iso(ms: i64) -> String {
    chrono::Utc.timestamp_millis_opt(ms).single().map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)).unwrap_or_else(|| ms.to_string())
}

/// One line of a payload: whitespace runs collapsed, cut to `LINE_PAYLOAD` characters.
fn one_line(text: &str, whole_chars: i64) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut = flat.chars().count() > LINE_PAYLOAD || whole_chars > PAYLOAD_HEAD;
    let mut line: String = flat.chars().take(LINE_PAYLOAD).collect();
    if cut {
        line.push('…');
    }
    line
}

pub(super) fn render(q: &TraceQuery, trace: &Trace) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let (trace_id, events) = match trace {
        Trace::NoFile => return "No session trace yet: PPM has not recorded any chat run.\n".into(),
        Trace::Events { trace_id, events } => (trace_id, events),
    };
    if events.is_empty() {
        let filtered = if q.turn.is_some() || !q.kinds.is_empty() { " match" } else { "" };
        let _ = writeln!(out, "{C_DIM}No trace events{filtered} for chat {}.{C_RESET}", q.session);
        return out;
    }
    let under = if *trace_id != q.session { format!(" (recorded under {trace_id})") } else { String::new() };
    let _ = writeln!(out, "{C_BOLD}Session trace of {}{under}{C_RESET}: {} events, newest last", q.session, events.len());
    for e in events {
        let turn = e.turn_id.as_deref().map(|t| format!(" turn={}", t.chars().take(8).collect::<String>())).unwrap_or_default();
        let _ = writeln!(out, "{C_DIM}{} #{}{turn}{C_RESET} {C_BOLD}{}{C_RESET} {}", iso(e.ts), e.seq, e.kind, one_line(&e.payload, e.payload_chars));
    }
    out
}

pub(super) fn trace_json(q: &TraceQuery, trace: &Trace) -> Value {
    match trace {
        Trace::NoFile => json!({"session": q.session, "traceId": Value::Null, "events": []}),
        Trace::Events { trace_id, events } => json!({
            "session": q.session,
            "traceId": trace_id,
            "events": events.iter().map(|e| json!({
                "seq": e.seq, "turnId": e.turn_id, "ts": iso(e.ts), "source": e.source, "origin": e.origin,
                "providerId": e.provider_id, "type": e.kind, "payload": e.payload, "payloadChars": e.payload_chars,
                "truncated": e.payload_chars > PAYLOAD_HEAD,
            })).collect::<Vec<_>>(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PPM database with two projects and chats of each, the Assistant's, and one an extension runs.
    fn ownership_ctx() -> (tempfile::TempDir, CliContext) {
        let dir = tempfile::tempdir().unwrap();
        let ctx = CliContext { home: dir.path().to_path_buf(), profile: None, db_file: "ppm.db".into(), db_path: dir.path().join("ppm.db"), strict_instance: None };
        let db = Connection::open(&ctx.db_path).unwrap();
        db.execute_batch(
            "CREATE TABLE projects(name TEXT, path TEXT, sort_order INTEGER);
             INSERT INTO projects VALUES('app', '/w/app', 0), ('other', '/w/other', 1);
             CREATE TABLE internal_chats(id TEXT PRIMARY KEY);
             CREATE TABLE chat_sessions(id TEXT PRIMARY KEY, project TEXT);
             INSERT INTO chat_sessions VALUES('chat-app-1', 'app'), ('chat-other-1', 'other'), ('chat-asst-1', NULL), ('chat-ext-1', 'app');
             CREATE TABLE extension_sessions(id TEXT PRIMARY KEY, owner TEXT NOT NULL, bindable INTEGER NOT NULL, binding TEXT NOT NULL, closed INTEGER NOT NULL DEFAULT 0);
             INSERT INTO extension_sessions VALUES('chat-ext-1', 'acme.bot', 1, '{}', 0);",
        )
        .unwrap();
        (dir, ctx)
    }

    #[test]
    fn an_ai_chat_reads_only_its_own_projects_chats() {
        let (_dir, ctx) = ownership_ctx();
        assert_eq!(ai_chat_target(&ctx, "chat-app-1", Some("app")).unwrap(), "chat-app-1");
        assert_eq!(ai_chat_target(&ctx, "chat-app", Some("app")).unwrap(), "chat-app-1", "a prefix reads the chat it names");
        let other = ai_chat_target(&ctx, "chat-other-1", Some("app")).unwrap_err();
        assert!(other.contains("belongs to project \"other\"") && other.contains("Give the user the command"), "{other}");
        let asst = ai_chat_target(&ctx, "chat-asst-1", Some("app")).unwrap_err();
        assert!(asst.contains("PPM Assistant's chats"), "{asst}");
        let from_asst = ai_chat_target(&ctx, "chat-asst-1", Some("__assistant__")).unwrap_err();
        assert!(from_asst.contains("PPM Assistant's chats"), "{from_asst}");
        let ext = ai_chat_target(&ctx, "chat-ext-1", Some("app")).unwrap_err();
        assert!(ext.contains("run by the extension acme.bot"), "{ext}");
        let unknown = ai_chat_target(&ctx, "zzzz-none", Some("app")).unwrap_err();
        assert!(unknown.starts_with("Not run: ") && unknown.contains("chats PPM records under this project (\"app\")"), "{unknown}");
        let nowhere = ai_chat_target(&ctx, "chat-app-1", Some("nope")).unwrap_err();
        assert!(nowhere.contains("Project not found: nope"), "{nowhere}");
    }

    fn strip_ansi(s: &str) -> String {
        regex::Regex::new("\x1b\\[[0-9;]*m").unwrap().replace_all(s, "").into_owned()
    }

    /// A trace written through the server's own opener, then read back by the CLI.
    fn seeded() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::session_trace::open(dir.path()).unwrap();
        db.execute("INSERT INTO trace_aliases(alias_id, trace_id, ts) VALUES('renamed-id', 'root-id', 1)", []).unwrap();
        let big = format!("{{\"text\":\"{}\"}}", "x".repeat(10_000));
        let rows: Vec<(i64, Option<&str>, i64, &str, String)> = vec![
            (1, Some("turn-aaaaaaaa1"), 1_765_252_800_000, "user_message", r#"{"text":"hello"}"#.into()),
            (2, Some("turn-aaaaaaaa1"), 1_765_252_801_000, "tool_use", r#"{"tool":"Bash","input":{"command":"curl -H 'Authorization: Bearer abc.def' x"}}"#.into()),
            (3, Some("turn-aaaaaaaa1"), 1_765_252_802_000, "result", big),
            (4, Some("turn-bbbbbbbb2"), 1_765_252_803_000, "user_message", r#"{"text":"again", "token": "s3cr3tvalue9"}"#.into()),
            (5, Some("turn-bbbbbbbb2"), 1_765_252_804_000, "error", r#"{"message":"boom"}"#.into()),
        ];
        for (seq, turn, ts, kind, payload) in rows {
            db.execute(
                "INSERT INTO session_events(trace_id, seq, turn_id, ts, source, origin, provider_id, ref_id, type, payload_json) VALUES('root-id', ?1, ?2, ?3, 'agent', 'user', 'claude', NULL, ?4, ?5)",
                rusqlite::params![seq, turn, ts, kind, payload],
            )
            .unwrap();
        }
        // Another chat's events are never shown.
        db.execute("INSERT INTO session_events VALUES('other', 1, NULL, 1765252805000, 'agent', 'user', 'claude', NULL, 'error', '{}')", []).unwrap();
        dir
    }

    fn q(session: &str, limit: i64, turn: Option<&str>, kinds: &[&str]) -> TraceQuery {
        TraceQuery { session: session.into(), limit, turn: turn.map(Into::into), kinds: kinds.iter().map(|k| k.to_string()).collect() }
    }

    fn kinds(t: &Trace) -> Vec<(i64, String)> {
        match t {
            Trace::Events { events, .. } => events.iter().map(|e| (e.seq, e.kind.clone())).collect(),
            Trace::NoFile => panic!("no file"),
        }
    }

    #[test]
    fn the_newest_events_oldest_first_under_any_of_the_chats_ids() {
        let dir = seeded();
        let path = dir.path().join("session-trace.db");
        let last3 = read_trace(&path, &q("renamed-id", 3, None, &[])).unwrap();
        assert_eq!(kinds(&last3), [(3, "result".into()), (4, "user_message".into()), (5, "error".into())]);
        let Trace::Events { trace_id, .. } = &last3 else { panic!() };
        assert_eq!(trace_id, "root-id");
        assert_eq!(kinds(&read_trace(&path, &q("root-id", 50, None, &[])).unwrap()).len(), 5);
        assert_eq!(kinds(&read_trace(&path, &q("root-id", 50, Some("turn-bbbbbbbb2"), &[])).unwrap()), [(4, "user_message".into()), (5, "error".into())]);
        assert_eq!(kinds(&read_trace(&path, &q("root-id", 50, None, &["error", "tool_use"])).unwrap()), [(2, "tool_use".into()), (5, "error".into())]);
        assert!(kinds(&read_trace(&path, &q("nobody", 50, None, &[])).unwrap()).is_empty());
    }

    #[test]
    fn a_payload_is_read_as_its_head_with_its_secrets_masked() {
        let dir = seeded();
        let t = read_trace(&dir.path().join("session-trace.db"), &q("root-id", 50, None, &[])).unwrap();
        let Trace::Events { events, .. } = &t else { panic!() };
        assert_eq!((events[2].payload.chars().count() as i64, events[2].payload_chars), (PAYLOAD_HEAD, 10_011));
        let text = strip_ansi(&render(&q("root-id", 50, None, &[]), &t));
        assert!(!text.contains("abc.def") && !text.contains("s3cr3tvalue9"), "{text}");
        assert!(text.starts_with("Session trace of root-id: 5 events, newest last\n2025-12-09T04:00:00.000Z #1 turn=turn-aaa user_message {\"text\":\"hello\"}\n"), "{text}");
        let result_line = text.lines().find(|l| l.contains(" result ")).unwrap();
        assert!(result_line.ends_with('…') && result_line.chars().count() < 400, "{result_line}");
        let json = trace_json(&q("root-id", 50, None, &[]), &t);
        assert_eq!((json["events"][2]["truncated"].clone(), json["events"][0]["ts"].clone()), (json!(true), json!("2025-12-09T04:00:00.000Z")));
        assert!(!json.to_string().contains("s3cr3tvalue9"));
    }

    #[test]
    fn a_missing_or_read_only_trace_file_is_read_without_writing_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-trace.db");
        let none = read_trace(&path, &q("x", 50, None, &[])).unwrap();
        assert!(matches!(none, Trace::NoFile));
        assert!(!path.exists(), "reading never creates the file");
        assert_eq!(render(&q("x", 50, None, &[]), &none), "No session trace yet: PPM has not recorded any chat run.\n");
        let seeded = seeded();
        let path = seeded.path().join("session-trace.db");
        let before = std::fs::read(&path).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();
        assert_eq!(kinds(&read_trace(&path, &q("root-id", 2, None, &[])).unwrap()).len(), 2);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let empty = strip_ansi(&render(&q("root-id", 5, Some("none"), &[]), &Trace::Events { trace_id: "root-id".into(), events: vec![] }));
        assert_eq!(empty, "No trace events match for chat root-id.\n");
    }
}
