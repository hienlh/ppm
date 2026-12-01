//! `GET /chat/search`: a project's chats by title, then by what was said in them.
//!
//! Content is searched in an FTS5 index (`search-index.db` beside the database) that is kept fresh lazily, as the reference
//! does: a search lists the chats, starts a background pass that re-reads those whose conversation changed, and answers from
//! what the index holds at that moment. The first search of a project therefore finds titles only.
use super::appearance::{js_trim, utf16_len};
use super::chat_misc::transcript_of;
use super::{parse_int_prefix, query_first};
use crate::api::{chat_project_path, db, ok, Reply};
use crate::Server;
use axum::{
    extract::{Path, RawQuery, State},
    routing::get,
    Router,
};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{name}/chat/search", get(search))
}

const INDEXER_VERSION: i64 = 5;
const MESSAGE_TEXT_CAP: usize = 64_000;
const EVENT_TEXT_CAP: usize = 4000;
const RECONCILE_BUDGET: usize = 200;

// ---- what a message is searched by (`chat-search-text.ts`)

fn slice16(text: &str, max: usize) -> String {
    if utf16_len(text) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        used += c.len_utf16();
        if used > max {
            break;
        }
        out.push(c);
    }
    out
}

/// Push as much of `text` as the budget allows; answer with what remains.
fn take(text: &str, out: &mut Vec<String>, budget: usize) -> usize {
    if text.is_empty() || budget == 0 {
        return budget;
    }
    let len = utf16_len(text);
    out.push(if len <= budget { text.to_string() } else { slice16(text, budget) });
    budget - len.min(budget)
}

fn stringify_input(input: &Value) -> String {
    match input {
        Value::Null => String::new(),
        Value::String(t) => slice16(t, EVENT_TEXT_CAP),
        other => slice16(&other.to_string(), EVENT_TEXT_CAP),
    }
}

fn collect_tool_text(events: &Value, out: &mut Vec<String>, mut budget: usize, nested: bool) -> usize {
    for ev in events.as_array().into_iter().flatten() {
        if budget == 0 {
            return 0;
        }
        match ev["type"].as_str() {
            Some("text") => {
                if nested || ev["parentToolUseId"].as_str().is_some_and(|p| !p.is_empty()) {
                    budget = take(ev["content"].as_str().unwrap_or(""), out, budget);
                }
            }
            Some("tool_use") => {
                budget = take(ev["tool"].as_str().unwrap_or(""), out, budget);
                budget = take(&stringify_input(&ev["input"]), out, budget);
                budget = collect_tool_text(&ev["children"], out, budget, true);
            }
            Some("tool_result") => budget = take(&slice16(ev["output"].as_str().unwrap_or(""), EVENT_TEXT_CAP), out, budget),
            Some("error") => budget = take(ev["message"].as_str().unwrap_or(""), out, budget),
            _ => (),
        }
    }
    budget
}

fn join_capped(parts: &[String]) -> String {
    let joined = parts.iter().filter(|p| !js_trim(p).is_empty()).cloned().collect::<Vec<_>>().join("\n");
    slice16(js_trim(&joined), MESSAGE_TEXT_CAP)
}

fn real_prompt_message(m: &Value) -> Option<String> {
    let real = m["role"] == "user" && m.get("compaction").is_none_or(Value::is_null) && m["synthetic"] != true && m["notPrompt"] != true;
    if real {
        super::turns::prompt_text_of(m["content"].as_str().unwrap_or(""))
    } else {
        None
    }
}

/// The message's two searchable columns: its prose, and its tools' names, arguments and output.
fn columns(msg: &Value) -> (String, String) {
    let body = msg["content"].as_str().unwrap_or("").to_string();
    let (parts, rest): (Vec<String>, String) = if msg["role"] == "user" {
        match real_prompt_message(msg) {
            None => (vec![], body),
            Some(prompt) => {
                let same = js_trim(&body) == js_trim(&prompt);
                (vec![prompt], if same { String::new() } else { body })
            }
        }
    } else if !js_trim(&body).is_empty() {
        (vec![body], String::new())
    } else {
        let replies = msg["events"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["type"] == "text" && !e["parentToolUseId"].as_str().is_some_and(|p| !p.is_empty()))
            .filter_map(|e| e["content"].as_str().map(str::to_string))
            .collect();
        (replies, String::new())
    };
    let mut prose = Vec::new();
    let mut budget = MESSAGE_TEXT_CAP;
    for part in &parts {
        budget = take(part, &mut prose, budget);
    }
    let mut tools = Vec::new();
    let budget = take(&rest, &mut tools, MESSAGE_TEXT_CAP);
    collect_tool_text(&msg["events"], &mut tools, budget, false);
    (join_capped(&prose), join_capped(&tools))
}

// ---- the index

fn index_path(s: &Server) -> PathBuf {
    s.home.join("search-index.db")
}

fn open_index(s: &Server) -> rusqlite::Result<Connection> {
    let c = Connection::open(index_path(s))?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    c.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(text, tool_text, session_id UNINDEXED, project_path UNINDEXED, message_id UNINDEXED, turn_id UNINDEXED, turn_n UNINDEXED, role UNINDEXED, ts UNINDEXED, tokenize = 'unicode61 remove_diacritics 2');
         CREATE TABLE IF NOT EXISTS session_meta (session_id TEXT PRIMARY KEY, project_path TEXT NOT NULL, provider_id TEXT NOT NULL DEFAULT '', title TEXT NOT NULL DEFAULT '', jsonl_mtime INTEGER NOT NULL DEFAULT 0, indexed_at INTEGER NOT NULL DEFAULT 0, msg_count INTEGER NOT NULL DEFAULT 0, indexer_version INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX IF NOT EXISTS idx_session_meta_project ON session_meta(project_path);",
    )?;
    Ok(c)
}

fn is_stale(c: &Connection, id: &str, mtime: i64) -> bool {
    let row: Option<(i64, i64)> = c.query_row("SELECT jsonl_mtime, indexer_version FROM session_meta WHERE session_id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional().ok().flatten();
    match row {
        None => true,
        Some((have, version)) => version != INDEXER_VERSION || have != mtime,
    }
}

#[derive(Clone)]
struct SessionInfo {
    id: String,
    provider: &'static str,
    title: Option<String>,
    created: String,
    updated: Option<String>,
    path: Option<PathBuf>,
}

fn stale_key(info: &SessionInfo) -> i64 {
    info.updated.as_deref().or(Some(info.created.as_str())).and_then(|t| t.parse::<jiff::Timestamp>().ok()).map(|t| t.as_millisecond()).unwrap_or(0)
}

fn index_session(s: &Server, c: &Connection, project_path: &str, info: &SessionInfo, mtime: i64) -> rusqlite::Result<()> {
    let messages: Vec<Value> = match &info.path {
        Some(path) if info.provider == "claude" => match crate::chat::history::parse_transcript(s, path, &info.id) {
            Ok(Some((history, _))) => history,
            _ => vec![],
        },
        _ => vec![],
    };
    c.execute_batch("BEGIN")?;
    let done = (|| -> rusqlite::Result<()> {
        c.execute("DELETE FROM messages_fts WHERE session_id = ?1", [&info.id])?;
        let mut count = 0i64;
        for msg in &messages {
            let (text, tool_text) = columns(msg);
            if text.is_empty() && tool_text.is_empty() {
                continue;
            }
            c.execute(
                "INSERT INTO messages_fts (text, tool_text, session_id, project_path, message_id, turn_id, turn_n, role, ts) VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, ?6, ?7)",
                params![text, tool_text, info.id, project_path, msg["id"].as_str().unwrap_or(""), msg["role"].as_str().unwrap_or(""), msg["timestamp"].as_str().unwrap_or("")],
            )?;
            count += 1;
        }
        c.execute(
            "INSERT INTO session_meta (session_id, project_path, provider_id, title, jsonl_mtime, indexed_at, msg_count, indexer_version) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
             ON CONFLICT(session_id) DO UPDATE SET project_path=excluded.project_path, provider_id=excluded.provider_id, title=excluded.title, jsonl_mtime=excluded.jsonl_mtime, indexed_at=excluded.indexed_at, msg_count=excluded.msg_count, indexer_version=excluded.indexer_version",
            params![info.id, project_path, info.provider, info.title.clone().unwrap_or_default(), mtime, jiff::Timestamp::now().as_millisecond(), count, INDEXER_VERSION],
        )?;
        Ok(())
    })();
    match done {
        Ok(()) => c.execute_batch("COMMIT"),
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// One pass over a project's chats: re-read what changed since it was indexed, up to a budget.
fn reconcile(s: &Server, project_path: &str, sessions: &[SessionInfo]) {
    let Ok(c) = open_index(s) else { return };
    let mut reindexed = 0;
    for info in sessions {
        let mtime = stale_key(info);
        if !is_stale(&c, &info.id, mtime) {
            let title = info.title.clone();
            if let Some(title) = title {
                let _ = c.execute("UPDATE session_meta SET title = ?1 WHERE session_id = ?2 AND title IS NOT ?1", params![title, info.id]);
            }
        } else if reindexed < RECONCILE_BUDGET {
            if index_session(s, &c, project_path, info, mtime).is_ok() {
                reindexed += 1;
            }
        }
    }
}

fn running_set() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Totals the last search saw per project: the count an empty query answers with.
fn enumerated() -> &'static Mutex<HashMap<String, usize>> {
    static MAP: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn start_backfill(s: &Server, project_path: &str, sessions: Vec<SessionInfo>) {
    if !running_set().lock().unwrap().insert(project_path.to_string()) {
        return;
    }
    let (server, path) = (s.clone(), project_path.to_string());
    tokio::task::spawn_blocking(move || {
        reconcile(&server, &path, &sessions);
        running_set().lock().unwrap().remove(&path);
    });
}

fn indexed_count(c: &Connection, project_path: &str) -> i64 {
    c.query_row("SELECT COUNT(*) FROM session_meta WHERE project_path=?1 AND indexer_version=?2", params![project_path, INDEXER_VERSION], |r| r.get(0)).unwrap_or(0)
}

fn known_count(c: &Connection, project_path: &str) -> i64 {
    let stored: i64 = c.query_row("SELECT COUNT(*) FROM session_meta WHERE project_path=?1", [project_path], |r| r.get(0)).unwrap_or(0);
    stored.max(enumerated().lock().unwrap().get(project_path).copied().unwrap_or(0) as i64)
}

/// `toFtsQuery`: every word as a quoted prefix; a word with no letter or digit is dropped.
fn fts_query(raw: &str) -> String {
    static ALNUM: OnceLock<Regex> = OnceLock::new();
    let alnum = ALNUM.get_or_init(|| Regex::new(r"[\p{L}\p{N}]").expect("pattern"));
    let is_space = |c: char| matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}');
    js_trim(raw)
        .split(is_space)
        .filter(|t| !t.is_empty() && alnum.is_match(t))
        .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

// ---- the route

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map(|t| t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()).unwrap_or_default()
}

/// What the reference lists a chat under when nothing named it: its first prompt on one line, or "Chat".
fn first_prompt(path: &std::path::Path) -> String {
    let Ok(bytes) = std::fs::read(path) else { return "Chat".into() };
    for line in bytes.split(|&b| b == b'\n') {
        let Ok(record) = serde_json::from_slice::<Value>(line) else { continue };
        if record["type"] != "user" || !super::turns::real_prompt(&record) {
            continue;
        }
        let text = match &record["message"]["content"] {
            Value::String(t) => t.clone(),
            Value::Array(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join(" "),
            _ => continue,
        };
        let one_line = super::turns::strip_shared_context(&text).split_whitespace().collect::<Vec<_>>().join(" ");
        if !one_line.is_empty() {
            return one_line;
        }
    }
    "Chat".into()
}

fn sessions_of(c: &Connection, home: &std::path::Path, name: &str) -> rusqlite::Result<Vec<SessionInfo>> {
    let mut stmt = c.prepare("SELECT s.id, s.created, x.id IS NOT NULL FROM chat_sessions s LEFT JOIN codex_sessions x ON x.id=s.id WHERE coalesce(s.project,'__assistant__')=?1 ORDER BY s.rowid")?;
    let rows = stmt.query_map([name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?)))?.collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for (id, created, codex) in rows {
        let (transcript, _, _) = transcript_of(c, home, &id)?;
        let file = transcript.file.filter(|_| transcript.exists);
        // The reference lists what has a conversation on disk: a chat that never ran is not there to find.
        let Some(path) = file.as_ref() else { continue };
        // A name kept beside the conversation (a rename, or the title the first message was sent under), else its opening prompt.
        let stored: Option<String> = c.query_row("SELECT title FROM session_titles WHERE session_id=?1", [&id], |r| r.get(0)).optional()?;
        let title = Some(stored.unwrap_or_else(|| first_prompt(path)));
        let updated = file.as_ref().and_then(|f| std::fs::metadata(f).ok()).and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| iso(d.as_millis() as i64));
        out.push(SessionInfo { id, provider: if codex { "codex" } else { "claude" }, title, created, updated, path: file });
    }
    Ok(out)
}

fn results_page_limit(raw: Option<&String>) -> i64 {
    let n = raw.map_or(Some(30), |t| parse_int_prefix(t)).filter(|n| *n != 0).unwrap_or(30);
    n.min(100)
}

async fn search(State(s): State<Server>, Path(name): Path<String>, RawQuery(raw): RawQuery) -> Reply {
    let q = query_first(raw.as_deref());
    let query = js_trim(q.get("q").map(String::as_str).unwrap_or("")).to_string();
    let limit = results_page_limit(q.get("limit"));
    let server = s.clone();
    let home = s.home.clone();
    let (project, sessions, pinned, tags, designs) = db(s.clone(), move |c| {
        let path = chat_project_path(c, &home, &name)?;
        let sessions = sessions_of(c, &home, &name)?;
        let pinned: HashSet<String> = c.prepare("SELECT session_id FROM session_pins")?.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<_, _>>()?;
        let mut tags: HashMap<String, Value> = HashMap::new();
        let mut stmt = c.prepare("SELECT st.session_id, t.id, t.name, t.color FROM session_tags st JOIN project_tags t ON t.id=st.tag_id")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, json!({"id": r.get::<_, i64>(1)?, "name": r.get::<_, String>(2)?, "color": r.get::<_, Option<String>>(3)?}))))? {
            let (id, tag) = row?;
            tags.insert(id, tag);
        }
        let mut designs: HashMap<String, String> = HashMap::new();
        let mut stmt = c.prepare("SELECT session_id, design_slug FROM session_designs")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (id, slug) = row?;
            designs.insert(id, slug);
        }
        Ok((path, sessions, pinned, tags, designs))
    })
    .await?;
    let index = {
        let server = server.clone();
        tokio::task::spawn_blocking(move || open_index(&server)).await.ok().and_then(Result::ok)
    };
    let status = |total: i64| {
        let indexed = index.as_ref().map_or(0, |c| indexed_count(c, &project));
        json!({"total": total, "indexed": indexed, "running": running_set().lock().unwrap().contains(&project)})
    };
    if query.is_empty() {
        let total = index.as_ref().map_or(0, |c| known_count(c, &project));
        return Ok(ok(json!({"results": [], "indexing": status(total)})));
    }
    enumerated().lock().unwrap().insert(project.clone(), sessions.len());
    let indexing = status(sessions.len() as i64);
    start_backfill(&server, &project, sessions.clone());

    let mut results: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let needle = query.to_lowercase();
    for info in &sessions {
        if results.len() as i64 >= limit {
            break;
        }
        if !info.title.clone().unwrap_or_default().to_lowercase().contains(&needle) {
            continue;
        }
        seen.insert(info.id.clone());
        results.push(json!({
            "sessionId": info.id, "providerId": info.provider, "title": info.title, "snippet": info.title.clone().unwrap_or_default(), "messageId": "",
            "matchedIn": "title", "ts": info.updated.clone().unwrap_or_else(|| info.created.clone()), "pinned": pinned.contains(&info.id), "tag": tags.get(&info.id).cloned().unwrap_or(Value::Null),
        }));
    }
    let by_id: HashMap<&str, &SessionInfo> = sessions.iter().map(|s| (s.id.as_str(), s)).collect();
    let match_query = fts_query(&query);
    let hits: Vec<(String, String, String, String)> = match (&index, match_query.is_empty()) {
        (Some(c), false) => {
            let read = || -> rusqlite::Result<Vec<(String, String, String, String)>> {
                let mut stmt = c.prepare(
                    "SELECT session_id, message_id, ts, snippet(messages_fts, -1, '<mark>', '</mark>', '…', 12) FROM messages_fts WHERE messages_fts MATCH ?1 AND project_path = ?2 ORDER BY bm25(messages_fts) LIMIT ?3",
                )?;
                let rows = stmt.query_map(params![match_query, project, limit * 3], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?;
                rows.collect()
            };
            read().unwrap_or_default()
        }
        _ => vec![],
    };
    for (session_id, message_id, hit_ts, snippet) in hits {
        if results.len() as i64 >= limit {
            break;
        }
        if !seen.insert(session_id.clone()) {
            continue;
        }
        let info = by_id.get(session_id.as_str());
        let ts = info.map(|i| i.updated.clone().unwrap_or_else(|| i.created.clone())).unwrap_or(hit_ts);
        results.push(json!({
            "sessionId": session_id, "providerId": info.map(|i| json!(i.provider)).unwrap_or(Value::Null), "title": info.map(|i| json!(i.title)).unwrap_or(Value::Null), "snippet": snippet,
            "messageId": message_id, "matchedIn": "content", "ts": ts, "pinned": pinned.contains(&session_id), "tag": tags.get(&session_id).cloned().unwrap_or(Value::Null),
        }));
    }
    for r in results.iter_mut() {
        let slug = designs.get(r["sessionId"].as_str().unwrap_or("")).cloned();
        r["designSlug"] = slug.map(Value::String).unwrap_or(Value::Null);
    }
    // Pinned first, then title matches above content, then the most recent of each.
    let when = |v: &Value| v["ts"].as_str().and_then(|t| t.parse::<jiff::Timestamp>().ok()).map(|t| t.as_millisecond());
    results.sort_by(|a, b| {
        let (pa, pb) = (a["pinned"] == true, b["pinned"] == true);
        if pa != pb {
            return if pa { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
        }
        let (ta, tb) = (a["matchedIn"] == "title", b["matchedIn"] == "title");
        if ta != tb {
            return if ta { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
        }
        match (when(a), when(b)) {
            (Some(x), Some(y)) => y.cmp(&x),
            _ => std::cmp::Ordering::Equal,
        }
    });
    Ok(ok(json!({"results": results, "indexing": indexing})))
}
