//! A Codex chat's turns: the list, one turn, the window the chat jumps to and the Markdown export (`chat-session-turns.ts`,
//! `chat-turn-window.ts`, `session-turn-reader.ts` over `turn-index-codex.ts` of the reference).
//!
//! The session is found as `resolveSessionTranscript` finds it: the id a migration moved it to, then the first sessions folder in
//! `codexSessionsDirs` order holding a rollout of that thread whose `session_meta` names the project's folder. Its turns are the Codex
//! index's (`codex_turns::scan`); a turn's messages are its byte ranges, each checked against the scan at both ends, parsed as the
//! whole thread (`rolloutMessageSteps` with `full`), every compaction shown as one marker.
use super::appearance::js_trim;
use super::turns::{self, content_disposition, one_line, short_tool_arg, title_of, window_range, TurnError, Which};
use crate::api::{chat_project_path, db};
use crate::chat::codex_history::{self, Folder, Lines, Mode, SliceLines, COMPACTED_MARKER};
use crate::tab_tools::codex_turns;
use crate::tab_tools::turn_view::{bound_ranges, Boundary, View};
use crate::Server;
use axum::{
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Turns one read may ask for (`MAX_TURNS_PER_READ`).
const MAX_TURNS_PER_READ: usize = 20;

pub(super) struct Session {
    /// The id that owns the rollout, after any migration.
    id: String,
    /// Every id the chat is known by, for asking whether a turn of it is running.
    aliases: Vec<String>,
    project: String,
    path: PathBuf,
}

fn missing() -> TurnError {
    TurnError("session_missing", "Session not found in this project".into())
}

/// Anything that is not one of the index's own refusals: the reference logs it and answers a fixed message with no code.
fn unreadable() -> TurnError {
    TurnError("plain_500", "Could not read the session's turns".into())
}

fn scan_error(e: std::io::Error) -> TurnError {
    if e.kind() == std::io::ErrorKind::NotFound {
        TurnError("session_missing", "Transcript not found".into())
    } else {
        unreadable()
    }
}

/// A path as `path.normalize` leaves it: `.` dropped, `..` applied.
fn normalized(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in p.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `isCodexRolloutPath`: a `.jsonl` under `~/.codex/sessions` (the home folder's, `$HOME`'s or `$CODEX_HOME`'s), or under
/// `<ppm dir>/codex-accounts/<account>/sessions/`.
fn is_codex_rollout_path(p: &Path, ppm_home: &Path) -> bool {
    let n = normalized(p);
    if n.extension().is_none_or(|e| e != "jsonl") {
        return false;
    }
    let mut ambient: Vec<PathBuf> = vec![];
    for var in ["HOME", "USERPROFILE"] {
        if let Some(home) = std::env::var_os(var) {
            ambient.push(PathBuf::from(home).join(".codex").join("sessions"));
        }
    }
    if let Some(codex) = std::env::var_os("CODEX_HOME") {
        ambient.push(PathBuf::from(codex).join("sessions"));
    }
    if ambient.iter().any(|root| {
        let root = normalized(root);
        n != root && n.starts_with(&root)
    }) {
        return true;
    }
    let Ok(rest) = n.strip_prefix(normalized(&ppm_home.join("codex-accounts"))) else { return false };
    let parts: Vec<_> = rest.components().collect();
    parts.len() >= 3 && parts[1].as_os_str() == "sessions"
}

/// The chat as the index resolves it, or the reference's refusal.
pub(super) async fn prepare(s: &Server, name: String, id: String) -> Result<(Session, View), TurnError> {
    let home = s.home.clone();
    let asked = id.clone();
    let project_name = name.clone();
    let (project_path, canonical, aliases, dirs) = db(s.clone(), move |c| {
        let project_path = chat_project_path(c, &home, &name)?;
        let canonical = crate::assistant::hub_tools::resolve_migrated_in_db(c, &asked);
        let mut aliases = vec![canonical.clone()];
        let mut q = c.prepare("SELECT id FROM codex_sessions WHERE thread_id=?1")?;
        for alias in q.query_map([&canonical], |r| r.get::<_, String>(0))?.flatten() {
            if !aliases.contains(&alias) {
                aliases.push(alias);
            }
        }
        let dirs = codex_history::sessions_dirs(c, &canonical);
        Ok((project_path, canonical, aliases, dirs))
    })
    .await
    .map_err(TurnError::from)?;
    if !turns::session_id_ok(&id) {
        return Err(TurnError("invalid", "Invalid session id".into()));
    }
    let ppm_home = s.home.clone();
    tokio::task::spawn_blocking(move || {
        let path = dirs
            .iter()
            .find_map(|dir| Folder::new(dir, Some(&project_path)).find(&canonical).filter(|f| is_codex_rollout_path(f, &ppm_home)))
            .ok_or_else(missing)?;
        let view = codex_turns::scan(&path).map_err(scan_error)?;
        Ok((Session { id: canonical, aliases, project: project_name, path }, view))
    })
    .await
    .map_err(|_| unreadable())?
}

fn running(s: &Server, session: &Session) -> bool {
    session.aliases.iter().any(|id| s.chats.live(&session.project, id).is_some_and(|l| l.running))
}

/// `summarizeTurns`: each visible turn; the newest is "running" while a turn is in flight and it has not closed.
fn summaries(view: &View, running: bool) -> Vec<Value> {
    let last = view.turns.len().wrapping_sub(1);
    view.turns
        .iter()
        .enumerate()
        .map(|(i, t)| {
            json!({
                "turnId": t.id,
                "n": i + 1,
                "startedAt": t.started_at,
                "prompt": t.prompt,
                "messageCount": t.messages,
                "status": if i == last && running && !t.closed { "running" } else { "complete" },
            })
        })
        .collect()
}

/// `rolled_back` or `not_found` for a turn the view does not list.
fn absent(view: &View, turn: &str) -> TurnError {
    if view.rolled_back.contains(turn) {
        TurnError("rolled_back", "That turn was rolled back".into())
    } else {
        TurnError("not_found", "No such turn in this session".into())
    }
}

// ---- GET turns, GET turns/:id

pub(super) async fn list(s: &Server, name: String, id: String, query: &HashMap<String, String>) -> Result<Json<Value>, TurnError> {
    let (session, view) = prepare(s, name, id).await?;
    let mut answer = json!({"sessionId": session.id, "providerId": "codex", "turns": summaries(&view, running(s, &session))});
    if let Some(key) = query.get("resolve").filter(|k| !k.is_empty() && k.encode_utf16().count() <= 128) {
        // `stampOf`: a native turn id → the visible turn that owns it.
        let path = session.path.clone();
        let stamps = tokio::task::spawn_blocking(move || codex_turns::turn_stamps(&path)).await.map_err(|_| unreadable())?.map_err(scan_error)?;
        answer["resolved"] = match stamps.get(key) {
            Some((turn, n)) => json!({"turnId": turn, "n": n}),
            None => Value::Null,
        };
    }
    Ok(crate::api::ok(answer))
}

async fn stored_title(s: &Server, owner: &str, asked: &str) -> Result<Option<String>, TurnError> {
    let (owner, asked) = (owner.to_owned(), asked.to_owned());
    let found = db(s.clone(), move |c| {
        let title = match title_of(c, &owner)? {
            Some(t) => Some(t),
            None => title_of(c, &asked)?,
        };
        Ok(crate::api::ok(json!(title)))
    })
    .await?;
    Ok(found.0["data"].as_str().map(str::to_owned))
}

pub(super) async fn one(s: &Server, name: String, id: String, turn: String) -> Result<Json<Value>, TurnError> {
    let (session, view) = prepare(s, name, id.clone()).await?;
    let all = summaries(&view, running(s, &session));
    let Some(found) = all.iter().find(|t| t["turnId"] == turn.as_str()).cloned() else {
        return Err(absent(&view, &turn));
    };
    let title = stored_title(s, &session.id, &id).await?;
    let mut out = found;
    out["sessionId"] = json!(session.id);
    out["providerId"] = json!("codex");
    out["sessionTitle"] = title.map(Value::String).or_else(|| all.first().map(|t| t["prompt"].clone())).unwrap_or(Value::Null);
    Ok(crate::api::ok(out))
}

// ---- reading turns

/// The record starting at `offset` (`lineAt ?? ""`): `readTranscriptLines` yields only records ended by a newline, so one the file
/// ends in the middle of, like no record at all, is the empty string.
fn line_at(file: &mut std::fs::File, offset: u64) -> std::io::Result<String> {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};
    file.seek(SeekFrom::Start(offset))?;
    let mut raw = Vec::new();
    BufReader::new(file).read_until(b'\n', &mut raw)?;
    if raw.pop() != Some(b'\n') {
        return Ok(String::new());
    }
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

fn opens(line: Option<&str>, boundary: Option<Boundary>) -> bool {
    line.is_some_and(|l| codex_turns::opens(l, boundary))
}

/// `collapseCompactions`: a compaction marker (or a message carrying a compaction) becomes one marker; consecutive ones merge.
fn collapse_compactions(messages: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for msg in messages {
        let truthy = |v: &Value| !matches!(v, Value::Null | Value::Bool(false)) && v.as_str() != Some("") && v.as_f64().is_none_or(|n| n != 0.0 && !n.is_nan());
        let is_compaction = (msg["synthetic"] == true && msg["content"] == COMPACTED_MARKER) || msg.get("compaction").is_some_and(truthy);
        if !is_compaction {
            out.push(msg);
            continue;
        }
        if out.last().is_some_and(|m| m["content"] == COMPACTED_MARKER) {
            continue;
        }
        let mut marker = Map::new();
        marker.insert("id".into(), json!(format!("{}:compacted", codex_id(&msg["id"]))));
        marker.insert("role".into(), json!("system"));
        marker.insert("content".into(), json!(COMPACTED_MARKER));
        if let Some(at) = msg.get("timestamp") {
            marker.insert("timestamp".into(), at.clone());
        }
        marker.insert("synthetic".into(), json!(true));
        out.push(Value::Object(marker));
    }
    out
}

/// A message id as a template literal writes it.
fn codex_id(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        Value::Null => "undefined".into(),
        other => other.to_string(),
    }
}

/// One attempt at the messages of the turns at `indexes` of `view`; `None` when the rollout disagrees with the scan.
fn read_from_view(path: &Path, view: &View, indexes: &[usize], all: &[Value]) -> Result<Option<Vec<(Value, Vec<Value>)>>, TurnError> {
    let mut out = Vec::new();
    for &index in indexes {
        let mut lines: Vec<String> = vec![];
        for range in bound_ranges(&view.turns[index].ranges, view.indexed_to, turns::MAX_TURN_READ_BYTES) {
            let mut file = std::fs::File::open(path).map_err(scan_error)?;
            let part = turns::read_lines(&mut file, range.from, range.to).map_err(|_| unreadable())?;
            if !opens(part.first().map(String::as_str), view.boundary_at(range.from)) {
                return Ok(None);
            }
            if range.end_recorded && !codex_turns::opens(&line_at(&mut file, range.to).map_err(|_| unreadable())?, view.boundary_at(range.to)) {
                return Ok(None);
            }
            lines.extend(part);
        }
        let has_item_events = lines.iter().any(|l| l.contains("\"item_completed\""));
        let mut source: SliceLines = SliceLines(&lines);
        let parsed = codex_history::parse(&mut source as &mut dyn Lines, has_item_events, Mode { full: true, pre_compact_index: None }, &mut codex_history::no_subagents)
            .map_err(|_| unreadable())?
            .ok_or_else(unreadable)?;
        let summary = &all[index];
        let mut messages = collapse_compactions(parsed);
        for msg in &mut messages {
            if msg["synthetic"] == true {
                continue;
            }
            msg["turnId"] = summary["turnId"].clone();
            msg["turnN"] = summary["n"].clone();
        }
        out.push((summary.clone(), messages));
    }
    Ok(view.unchanged(path).then_some(out))
}

/// `readSessionTurnMessages`: the turns asked for, read against `view` and, when the rollout moved under it, against a new scan once.
fn read_turns(path: &Path, view: View, running: bool, ids: &[String]) -> Result<Vec<(Value, Vec<Value>)>, TurnError> {
    if ids.len() > MAX_TURNS_PER_READ {
        return Err(TurnError("invalid", format!("At most {MAX_TURNS_PER_READ} turns per read")));
    }
    let mut view = view;
    for attempt in 0..2 {
        if attempt > 0 {
            view = codex_turns::scan(path).map_err(scan_error)?;
        }
        let all = summaries(&view, running);
        let mut indexes = vec![];
        for id in ids {
            match view.turns.iter().position(|t| &t.id == id) {
                Some(i) => indexes.push(i),
                None if view.rolled_back.contains(id) => return Err(TurnError("rolled_back", format!("Turn {id} was rolled back"))),
                None => return Err(TurnError("not_found", format!("No turn {id} in this session"))),
            }
        }
        if let Some(read) = read_from_view(path, &view, &indexes, &all)? {
            return Ok(read);
        }
    }
    Err(TurnError("stale", "The transcript changed while it was being read".into()))
}

// ---- the window

pub(super) async fn window(s: &Server, name: String, id: String, wanted: String, which: Which) -> Result<Json<Value>, TurnError> {
    let (session, view) = prepare(s, name, id).await?;
    let is_running = running(s, &session);
    let Some(index) = view.turns.iter().position(|t| t.id == wanted) else {
        return Err(absent(&view, &wanted));
    };
    let counts: Vec<usize> = view.turns.iter().map(|t| t.messages).collect();
    let (from, to) = window_range(&counts, index, &which);
    let ids: Vec<String> = (from..to).map(|i| view.turns[i].id.clone()).collect();
    let has_newer = to < view.turns.len();
    let latest = view.turns.last().map(|t| t.id.clone());
    let path = session.path.clone();
    let read = if ids.is_empty() {
        vec![]
    } else {
        tokio::task::spawn_blocking(move || read_turns(&path, view, is_running, &ids)).await.map_err(|_| unreadable())??
    };
    // Each turn is parsed on its own, so every one starts again at `rollout-0`: the window's ids carry their turn.
    let mut messages = vec![];
    for (turn, msgs) in &read {
        for msg in msgs {
            let mut msg = msg.clone();
            msg["id"] = json!(format!("{}:{}", turn["turnId"].as_str().unwrap_or(""), codex_id(&msg["id"])));
            messages.push(msg);
        }
    }
    let picked: Vec<Value> = read.iter().map(|(t, _)| json!({"turnId": t["turnId"], "n": t["n"], "status": t["status"]})).collect();
    Ok(crate::api::ok(json!({
        "sessionId": session.id,
        "turns": picked,
        "messages": messages,
        "hasOlder": from > 0,
        "hasNewer": has_newer,
        "latestTurnId": latest,
    })))
}

// ---- the Markdown export

/// Inline code that survives backticks in its text.
fn code(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(longest + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') { " " } else { "" };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// Every tool result of the turn by its call id, wherever the history put it (`resultsById`).
fn results_by_id(messages: &[Value]) -> HashMap<String, &Value> {
    fn visit<'a>(events: Option<&'a Vec<Value>>, out: &mut HashMap<String, &'a Value>) {
        for ev in events.into_iter().flatten() {
            if ev["type"] == "tool_result" {
                if let Some(id) = ev["toolUseId"].as_str().filter(|i| !i.is_empty()) {
                    out.insert(id.to_owned(), ev);
                }
            }
            if ev["type"] == "tool_use" {
                visit(ev["children"].as_array(), out);
            }
        }
    }
    let mut out = HashMap::new();
    for msg in messages {
        visit(msg["events"].as_array(), &mut out);
    }
    out
}

fn result_status(result: Option<&&Value>) -> String {
    let Some(r) = result else { return "no result".into() };
    if r["isError"] == true {
        return "error".into();
    }
    match r["exitCode"].as_f64() {
        Some(code) if code != 0.0 => format!("exit {code}"),
        _ => "ok".into(),
    }
}

fn js_truthy_str(v: &Value) -> bool {
    !matches!(v, Value::Null | Value::Bool(false)) && v.as_str() != Some("") && v.as_f64().is_none_or(|n| n != 0.0 && !n.is_nan())
}

fn assistant_blocks(msg: &Value, results: &HashMap<String, &Value>) -> Vec<String> {
    let top: Vec<&Value> = msg["events"].as_array().into_iter().flatten().filter(|ev| !ev.get("parentToolUseId").is_some_and(js_truthy_str)).collect();
    let content = msg["content"].as_str().unwrap_or("");
    if !top.iter().any(|ev| ev["type"] == "text" || ev["type"] == "tool_use") {
        let trimmed = js_trim(content);
        return if trimmed.is_empty() { vec![] } else { vec![trimmed.to_owned()] };
    }
    let (mut blocks, mut prose, mut calls) = (Vec::<String>::new(), String::new(), Vec::<String>::new());
    let flush_prose = |prose: &mut String, blocks: &mut Vec<String>| {
        if !js_trim(prose).is_empty() {
            blocks.push(js_trim(prose).to_owned());
        }
        prose.clear();
    };
    let flush_calls = |calls: &mut Vec<String>, blocks: &mut Vec<String>| {
        if !calls.is_empty() {
            blocks.push(calls.join("\n"));
        }
        calls.clear();
    };
    for ev in top {
        match ev["type"].as_str() {
            Some("text") => {
                flush_calls(&mut calls, &mut blocks);
                prose.push_str(&codex_text(&ev["content"]));
            }
            Some("tool_use") => {
                flush_prose(&mut prose, &mut blocks);
                let arg = short_tool_arg(&ev["input"]);
                let status = result_status(ev["toolUseId"].as_str().filter(|i| !i.is_empty()).and_then(|id| results.get(id)));
                calls.push(format!(
                    "- {}{} · {status}",
                    code(&one_line(ev["tool"].as_str().unwrap_or(""), 80)),
                    if arg.is_empty() { String::new() } else { format!(" {}", code(&arg)) }
                ));
            }
            Some("error") => {
                flush_prose(&mut prose, &mut blocks);
                flush_calls(&mut calls, &mut blocks);
                blocks.push(format!("> Error: {}", one_line(ev["message"].as_str().unwrap_or(""), 300)));
            }
            _ => {}
        }
    }
    flush_prose(&mut prose, &mut blocks);
    flush_calls(&mut calls, &mut blocks);
    blocks
}

/// A string as `+=` appends it.
fn codex_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "undefined".into(),
        other => other.to_string(),
    }
}

/// `turnMarkdown`: the turn's heading, then each person's and the assistant's part.
fn turn_markdown(turn: &Value, messages: &[Value]) -> String {
    let mut parts = vec![format!("## Turn {} · {}", turn["n"], turn["startedAt"].as_str().unwrap_or(""))];
    let results = results_by_id(messages);
    let mut speaker: Option<&str> = None;
    for msg in messages {
        if msg["synthetic"] == true {
            if msg["content"] == COMPACTED_MARKER {
                parts.push(format!("*{COMPACTED_MARKER}*"));
            }
            continue;
        }
        match msg["role"].as_str() {
            Some("user") => {
                let Some(prompt) = turns::prompt_text_of(msg["content"].as_str().unwrap_or("")) else { continue };
                let decoded = crate::chat::rollout::strip_message_blocks(&prompt);
                let shown = if js_trim(&decoded).is_empty() { js_trim(&prompt).to_owned() } else { js_trim(&decoded).to_owned() };
                parts.push("**You**".into());
                parts.push(shown);
                speaker = Some("user");
            }
            Some("assistant") => {
                let blocks = assistant_blocks(msg, &results);
                if blocks.is_empty() {
                    continue;
                }
                if speaker != Some("assistant") {
                    parts.push("**Codex**".into());
                }
                parts.extend(blocks);
                speaker = Some("assistant");
            }
            _ => {}
        }
    }
    if turn["status"] == "running" {
        parts.push("*(turn still running when exported)*".into());
    }
    parts.join("\n\n")
}

/// `readAllSessionTurns`: every turn with its messages, a few at a time against one scan, the read started over once on a new scan.
fn read_all(path: &Path, view: View, running: bool) -> Result<Vec<(Value, Vec<Value>)>, TurnError> {
    let mut view = view;
    for attempt in 0..2 {
        if attempt > 0 {
            view = codex_turns::scan(path).map_err(scan_error)?;
        }
        let all = summaries(&view, running);
        let indexes: Vec<usize> = (0..view.turns.len()).collect();
        let mut turns = vec![];
        let mut stale = false;
        for chunk in indexes.chunks(MAX_TURNS_PER_READ) {
            match read_from_view(path, &view, chunk, &all)? {
                Some(part) => turns.extend(part),
                None => {
                    stale = true;
                    break;
                }
            }
        }
        if !stale {
            return Ok(turns);
        }
    }
    Err(TurnError("stale", "The transcript changed while it was being read".into()))
}

pub(super) async fn export(s: &Server, name: String, id: String) -> Result<Response, TurnError> {
    let project_name = name.clone();
    let (session, view) = prepare(s, name, id.clone()).await?;
    let is_running = running(s, &session);
    let path = session.path.clone();
    let read = tokio::task::spawn_blocking(move || read_all(&path, view, is_running)).await.map_err(|_| unreadable())??;
    let stored = stored_title(s, &session.id, &id).await?;
    let title = stored.or_else(|| read.first().and_then(|(t, _)| t["prompt"].as_str().map(str::to_owned))).unwrap_or_default();
    let exported = jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let head = [
        format!("# {}", {
            let t = one_line(&title, 200);
            if t.is_empty() { format!("Chat {}", session.id) } else { t }
        }),
        format!(
            "*Codex chat in {project_name} · session {} · {} {} · exported {exported}*",
            session.id,
            read.len(),
            if read.len() == 1 { "turn" } else { "turns" }
        ),
    ]
    .join("\n\n");
    let sections = read.iter().map(|(t, m)| turn_markdown(t, m));
    let body = format!("{}\n", std::iter::once(head).chain(sections).collect::<Vec<_>>().join("\n\n---\n\n"));
    let disposition = content_disposition(&title, &session.id)?;
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/markdown; charset=utf-8"));
    headers.insert(header::CONTENT_DISPOSITION, disposition);
    Ok((StatusCode::OK, headers, body).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(kind: &str, payload: Value) -> String {
        json!({"timestamp": "2026-11-01T08:00:00.000Z", "type": kind, "payload": payload}).to_string()
    }
    fn started(id: &str) -> String {
        rec("event_msg", json!({"type": "task_started", "turn_id": id}))
    }
    fn said(text: &str) -> String {
        rec("event_msg", json!({"type": "user_message", "message": text}))
    }
    fn answered(text: &str) -> String {
        rec("event_msg", json!({"type": "agent_message", "message": text}))
    }
    fn done(id: &str) -> String {
        rec("event_msg", json!({"type": "task_complete", "turn_id": id}))
    }
    fn write(path: &Path, lines: &[String]) {
        std::fs::write(path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    }
    fn two_turns() -> Vec<String> {
        vec![started("turn-0001"), said("first"), answered("one"), done("turn-0001"), started("turn-0002"), said("second"), answered("two"), done("turn-0002")]
    }

    #[test]
    fn a_record_the_file_ends_inside_is_no_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let lines = two_turns();
        write(&path, &lines);
        let view = codex_turns::scan(&path).unwrap();
        let to = view.turns[0].ranges[0].1.expect("the first turn ends where the second opens");
        let mut file = std::fs::File::open(&path).unwrap();
        assert!(codex_turns::opens(&line_at(&mut file, to).unwrap(), view.boundary_at(to)));
        // The same bytes up to the end of the record that opens the second turn, with no newline after it.
        let text = std::fs::read_to_string(&path).unwrap();
        let cut = to as usize + text[to as usize..].find('\n').unwrap();
        std::fs::write(&path, &text[..cut]).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        assert_eq!(line_at(&mut file, to).unwrap(), "");
        assert!(!codex_turns::opens(&line_at(&mut file, to).unwrap(), view.boundary_at(to)));
        assert_eq!(line_at(&mut file, cut as u64).unwrap(), "");
    }

    #[test]
    fn consecutive_compactions_collapse_into_one_marker_and_a_message_carrying_one_counts() {
        let out = collapse_compactions(vec![
            json!({"id": "rollout-0", "role": "user", "content": "a"}),
            json!({"id": "codex-compacted-1", "role": "system", "content": COMPACTED_MARKER, "timestamp": "t1", "synthetic": true}),
            json!({"id": "rollout-2", "role": "system", "content": "card", "compaction": {"n": 1}}),
            json!({"id": "rollout-3", "role": "assistant", "content": "b", "compaction": false}),
        ]);
        assert_eq!(out.len(), 3);
        assert_eq!(out[1], json!({"id": "codex-compacted-1:compacted", "role": "system", "content": COMPACTED_MARKER, "timestamp": "t1", "synthetic": true}));
        assert_eq!(out[2]["content"], "b");
    }

    #[test]
    fn a_rollout_path_is_one_under_a_codex_home_or_an_account_folder() {
        let ppm = Path::new("/p/.ppm");
        assert!(is_codex_rollout_path(Path::new("/p/.ppm/codex-accounts/a/sessions/2026/x.jsonl"), ppm));
        assert!(!is_codex_rollout_path(Path::new("/p/.ppm/codex-accounts/a/other/x.jsonl"), ppm));
        assert!(!is_codex_rollout_path(Path::new("/p/.ppm/codex-accounts/a/sessions/x.json"), ppm));
        assert!(!is_codex_rollout_path(Path::new("/p/.ppm/codex-accounts/a/sessions/../../../../etc/x.jsonl"), ppm));
        assert!(!is_codex_rollout_path(Path::new("/elsewhere/sessions/x.jsonl"), ppm));
    }

    #[test]
    fn a_turn_reads_its_own_lines_stamped_and_an_unknown_or_rolled_back_turn_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let mut lines = two_turns();
        lines.extend([started("turn-0003"), said("third"), done("turn-0003"), rec("event_msg", json!({"type": "thread_rolled_back", "num_turns": 1}))]);
        write(&path, &lines);
        let view = codex_turns::scan(&path).unwrap();
        let read = read_turns(&path, view, false, &["turn-0002".into()]).unwrap();
        assert_eq!(read.len(), 1);
        let contents: Vec<_> = read[0].1.iter().map(|m| m["content"].clone()).collect();
        assert_eq!(contents, [json!("second"), json!("two")]);
        assert!(read[0].1.iter().all(|m| m["turnId"] == "turn-0002" && m["turnN"] == 2));
        let view = codex_turns::scan(&path).unwrap();
        assert_eq!(read_turns(&path, view, false, &["turn-0003".into()]).err().map(|e| e.0), Some("rolled_back"));
        let view = codex_turns::scan(&path).unwrap();
        assert_eq!(read_turns(&path, view, false, &["turn-0009".into()]).err().map(|e| e.0), Some("not_found"));
    }

    #[test]
    fn a_rollout_rewritten_under_the_scan_is_read_again_from_a_new_scan() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        write(&path, &two_turns());
        let old = codex_turns::scan(&path).unwrap();
        // The same turns, each line moved: the old ranges no longer open their boundaries.
        let mut moved = vec![rec("session_meta", json!({"id": "t", "cwd": "/w"}))];
        moved.extend(two_turns());
        write(&path, &moved);
        let read = read_turns(&path, old, false, &["turn-0002".into()]).unwrap();
        assert_eq!(read[0].1[0]["content"], "second");
    }

    #[test]
    fn the_window_ids_carry_their_turn_and_the_newest_open_turn_is_running() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let mut lines = two_turns();
        lines.extend([started("turn-0003"), said("third")]);
        write(&path, &lines);
        let view = codex_turns::scan(&path).unwrap();
        let all = summaries(&view, true);
        assert_eq!(all.iter().map(|t| t["status"].clone()).collect::<Vec<_>>(), [json!("complete"), json!("complete"), json!("running")]);
        assert_eq!(summaries(&view, false)[2]["status"], "complete");
        assert_eq!(all[0]["messageCount"], 2);
    }

    #[test]
    fn the_export_shows_tool_calls_with_their_status_and_the_speaker_once() {
        let messages = vec![
            json!({"id": "rollout-0", "role": "user", "content": "run it"}),
            json!({"id": "rollout-1", "role": "assistant", "content": "", "events": [
                {"type": "text", "content": "Looking."},
                {"type": "tool_use", "tool": "Bash", "input": {"command": "ls"}, "toolUseId": "c1"},
                {"type": "tool_result", "output": "x", "isError": false, "exitCode": 2, "toolUseId": "c1"},
                {"type": "tool_use", "tool": "Read", "input": {"file_path": "/a"}, "toolUseId": "c2"},
                {"type": "error", "message": "stream\ndropped"},
            ]}),
            json!({"id": "rollout-2", "role": "assistant", "content": "done"}),
        ];
        let md = turn_markdown(&json!({"n": 1, "startedAt": "t", "status": "running"}), &messages);
        assert_eq!(md, "## Turn 1 · t\n\n**You**\n\nrun it\n\n**Codex**\n\nLooking.\n\n- `Bash` `ls` · exit 2\n- `Read` `/a` · no result\n\n> Error: stream dropped\n\ndone\n\n*(turn still running when exported)*");
    }
}
