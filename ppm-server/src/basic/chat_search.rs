//! `GET /chat/search`: a project's chats by title, then by what was said in them.
//!
//! Content is searched in an FTS5 index (`search-index-v3.db` beside the database; the older `search-index.db` is never opened) that is kept fresh lazily, as the reference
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

/// Bumped when what an index row holds widens, so rows written before are read again (6: Codex, Antigravity and Cursor content;
/// an index saved at 5 holds title-only rows for them, with a matching mtime).
const INDEXER_VERSION: i64 = 6;
/// FTS5 cannot gain a column, so the turn-aware index is a file of its own (`search-index-db.service.ts`); the old file is left alone.
const SEARCH_INDEX_FILE: &str = "search-index-v3.db";
const SEARCH_INDEX_SCHEMA_VERSION: i64 = 3;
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
    // Another session's message is indexed as its words under its name, not as the block that carried them.
    let body = super::peer_message::labelled(&msg["peer"])
        .or_else(|| msg["content"].as_str().map(crate::speech::voice_hints::strip_trailing_user_blocks))
        .unwrap_or_default();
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
    s.home.join(SEARCH_INDEX_FILE)
}

pub(crate) fn open_index(s: &Server) -> rusqlite::Result<Connection> {
    let c = Connection::open(index_path(s))?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    c.execute_batch("PRAGMA journal_mode = WAL;")?;
    init_schema(&c)?;
    Ok(c)
}

fn init_schema(c: &Connection) -> rusqlite::Result<()> {
    // Every migration is behind the version check, as in the reference: a store a later build migrated is left exactly as it is.
    let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version >= SEARCH_INDEX_SCHEMA_VERSION {
        return Ok(());
    }
    c.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(text, tool_text, session_id UNINDEXED, project_path UNINDEXED, message_id UNINDEXED, turn_id UNINDEXED, turn_n UNINDEXED, role UNINDEXED, ts UNINDEXED, tokenize = 'unicode61 remove_diacritics 2');
         CREATE TABLE IF NOT EXISTS session_meta (session_id TEXT PRIMARY KEY, project_path TEXT NOT NULL, provider_id TEXT NOT NULL DEFAULT '', title TEXT NOT NULL DEFAULT '', jsonl_mtime INTEGER NOT NULL DEFAULT 0, indexed_at INTEGER NOT NULL DEFAULT 0, msg_count INTEGER NOT NULL DEFAULT 0, indexer_version INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX IF NOT EXISTS idx_session_meta_project ON session_meta(project_path);",
    )?;
    // Stamped only once the schema exists.
    c.execute_batch(&format!("PRAGMA user_version = {SEARCH_INDEX_SCHEMA_VERSION}"))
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
    provider: String,
    /// The id the provider knows the chat by, which its history is read under (the Antigravity brain id, the Cursor session id).
    history_id: String,
    title: Option<String>,
    created: String,
    updated: Option<String>,
    path: Option<PathBuf>,
}

fn parse_ts_ms(ts: &str) -> Option<i64> {
    (!ts.is_empty()).then(|| ts.parse::<jiff::Timestamp>().ok()).flatten().map(|t| t.as_millisecond())
}

fn stale_key(info: &SessionInfo) -> i64 {
    info.updated.as_deref().and_then(parse_ts_ms).or_else(|| parse_ts_ms(&info.created)).unwrap_or(0)
}

fn session_ts(info: &SessionInfo) -> &str {
    info.updated.as_deref().filter(|t| !t.is_empty()).unwrap_or(&info.created)
}

fn provider_order(provider: &str) -> u8 {
    match provider {
        "claude" => 0,
        "cursor" => 1,
        "antigravity" => 2,
        "codex" => 3,
        _ => 4,
    }
}

/// Matches TS `chatService.listSessions(undefined, projectPath)`: providers return raw
/// `SessionInfo` without `manager` or `pinned`, so `all.sort(compareSessionsByActivity)` orders
/// purely by activity time descending, with provider registration order across providers and
/// Claude SDK's descending `sessionId` tie-break (`sdk.mjs:aPe`/`cPe`) on equal timestamps.
fn sort_sessions_by_activity(sessions: &mut [SessionInfo]) {
    sessions.sort_by(|a, b| {
        stale_key(b)
            .cmp(&stale_key(a))
            .then_with(|| provider_order(&a.provider).cmp(&provider_order(&b.provider)))
            // provider-lint: allow(TS compareSessionsByActivity: the descending-sessionId tie-break is the Claude SDK's own, sdk.mjs aPe/cPe, so it applies to Claude chats only)
            .then_with(|| if a.provider == "claude" { b.id.cmp(&a.id) } else { std::cmp::Ordering::Equal })
    });
}

/// The turn each message belongs to. Claude (`stampClaudeMessages`): by record uuid, else the turn of the message before it, never
/// onto a real prompt the scan has no uuid for. Codex (`stampCodexMessages`): by the message's native turn id, none for a synthetic
/// copy. A chat with no turn index is indexed without turn ids.
fn stamp_turns(info: &SessionInfo, messages: &[Value]) -> Vec<Option<(String, i64)>> {
    let mut out = vec![None; messages.len()];
    let Some(path) = &info.path else { return out };
    // provider-lint: allow(TS stampCodexMessages / stampClaudeMessages: turns are stamped for Codex and Claude chats only, other providers keep no turn index)
    if info.provider == "codex" {
        let Ok(stamps) = crate::tab_tools::codex_turns::turn_stamps(path) else { return out };
        for (at, m) in messages.iter().enumerate() {
            if m["synthetic"] != true {
                out[at] = m["turnId"].as_str().and_then(|t| stamps.get(t)).cloned();
            }
        }
        return out;
    }
    // provider-lint: allow(TS stampClaudeMessages: only a Claude chat has a turn index to stamp from)
    if info.provider != "claude" {
        return out;
    }
    let _ = super::turns::with_cached_scan(path, |scanned| {
        let mut last: Option<usize> = None;
        for (at, m) in messages.iter().enumerate() {
            let own = m["sdkUuid"].as_str().and_then(|u| scanned.of_uuid.get(u)).copied();
            if own.is_some() {
                last = own;
            } else if real_prompt_message(m).is_some() {
                last = None;
            }
            out[at] = last.map(|t| (scanned.turns[t].id.clone(), t as i64 + 1));
        }
    });
    out
}

/// Codex rollouts larger than this are indexed up to this many bytes (the reference reads the whole file).
const MAX_CODEX_INDEX_BYTES: u64 = 256 * 1024 * 1024;

fn codex_messages(path: &std::path::Path) -> Vec<Value> {
    let Ok(mut file) = std::fs::File::open(path) else { return vec![] };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0).min(MAX_CODEX_INDEX_BYTES);
    match super::turns::read_lines(&mut file, 0, len) {
        Ok(lines) => crate::tab_tools::codex_turns::rollout_messages(&lines),
        Err(_) => vec![],
    }
}

fn index_session(s: &Server, c: &Connection, project_path: &str, info: &SessionInfo, mtime: i64) -> rusqlite::Result<()> {
    // Each provider's own history path, as the chat's history route reads it (`getFullMessages` of the reference).
    let messages: Vec<Value> = match (info.provider.as_str(), &info.path) {
        ("claude", Some(path)) => crate::chat::history::claude_full_messages(s, path, &info.id).unwrap_or_default(),
        ("codex", Some(path)) => codex_messages(path),
        ("antigravity", _) => crate::storage::open_known(&s.home, Some(s.db_id))
            .ok()
            .and_then(|db| crate::antigravity::history::load_history(&db, &s.home, &info.history_id).ok())
            .unwrap_or_default(),
        ("cursor", _) => crate::cursor::load_history(&info.history_id, Some(project_path)).unwrap_or_default(),
        _ => vec![],
    };
    write_index(c, project_path, info, mtime, &messages)
}

/// When a session was indexed, in ms: later than any before it, so that "newest indexed first" is the order they were indexed in even
/// when two sessions are written within one millisecond.
fn indexed_at() -> i64 {
    static LAST: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let now = jiff::Timestamp::now().as_millisecond();
    let mut last = LAST.load(std::sync::atomic::Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange(last, next, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed) {
            Ok(_) => return next,
            Err(seen) => last = seen,
        }
    }
}

/// Replaces a session's rows with its messages, each stamped with the turn it belongs to, and records the version that wrote them.
fn write_index(c: &Connection, project_path: &str, info: &SessionInfo, mtime: i64, messages: &[Value]) -> rusqlite::Result<()> {
    let stamps = stamp_turns(info, messages);
    c.execute_batch("BEGIN")?;
    let done = (|| -> rusqlite::Result<()> {
        c.execute("DELETE FROM messages_fts WHERE session_id = ?1", [&info.id])?;
        let mut count = 0i64;
        for (at, msg) in messages.iter().enumerate() {
            let (text, tool_text) = columns(msg);
            if text.is_empty() && tool_text.is_empty() {
                continue;
            }
            let (turn_id, turn_n) = stamps[at].clone().map_or((None, None), |(id, n)| (Some(id), Some(n)));
            c.execute(
                "INSERT INTO messages_fts (text, tool_text, session_id, project_path, message_id, turn_id, turn_n, role, ts) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![text, tool_text, info.id, project_path, msg["id"].as_str().unwrap_or(""), turn_id, turn_n, msg["role"].as_str().unwrap_or(""), msg["timestamp"].as_str().unwrap_or("")],
            )?;
            count += 1;
        }
        c.execute(
            "INSERT INTO session_meta (session_id, project_path, provider_id, title, jsonl_mtime, indexed_at, msg_count, indexer_version) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
             ON CONFLICT(session_id) DO UPDATE SET project_path=excluded.project_path, provider_id=excluded.provider_id, title=excluded.title, jsonl_mtime=excluded.jsonl_mtime, indexed_at=excluded.indexed_at, msg_count=excluded.msg_count, indexer_version=excluded.indexer_version",
            params![info.id, project_path, info.provider, info.title.clone().unwrap_or_default(), mtime, indexed_at(), count, INDEXER_VERSION],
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

pub(crate) fn indexed_count(c: &Connection, project_path: &str) -> i64 {
    c.query_row("SELECT COUNT(*) FROM session_meta WHERE project_path=?1 AND indexer_version=?2", params![project_path, INDEXER_VERSION], |r| r.get(0)).unwrap_or(0)
}

pub(crate) fn known_count(c: &Connection, project_path: &str) -> i64 {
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

// ---- what the AI's `search_sessions` reads (`session-search.ts`): the index as it is, nothing listed, nothing backfilled

/// Most hits of either kind one AI search returns.
pub(crate) const MAX_AI_SEARCH_HITS: usize = 20;
/// Rows read per hit asked for, so several matches in one turn still leave enough turns.
const ROWS_PER_HIT: usize = 5;

pub(crate) struct TextHit {
    pub session_id: String,
    pub provider_id: String,
    pub title: String,
    pub turn_id: Option<String>,
    pub turn_n: Option<i64>,
    pub role: String,
    pub ts: String,
    pub snippet: String,
}

pub(crate) struct TitleHit {
    pub session_id: String,
    pub provider_id: String,
    pub title: String,
}

/// The best content hit of each turn, matched in the `text` column only, quoted as plain text.
pub(crate) fn ai_text_hits(c: &Connection, project_path: &str, raw_query: &str, limit: usize) -> rusqlite::Result<Vec<TextHit>> {
    let matched = fts_query(raw_query);
    let max = limit.clamp(1, MAX_AI_SEARCH_HITS);
    if matched.is_empty() {
        return Ok(vec![]);
    }
    let mut stmt = c.prepare(
        "SELECT messages_fts.session_id, COALESCE(meta.provider_id, ''), COALESCE(meta.title, ''), messages_fts.turn_id, messages_fts.turn_n, messages_fts.role, messages_fts.ts, \
         snippet(messages_fts, 0, '', '', '…', 16) \
         FROM messages_fts LEFT JOIN session_meta AS meta ON meta.session_id = messages_fts.session_id \
         WHERE messages_fts MATCH ?1 AND messages_fts.project_path = ?2 ORDER BY bm25(messages_fts) LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![format!("{{text}} : ({matched})"), project_path, (max * ROWS_PER_HIT) as i64], |r| {
        Ok(TextHit {
            session_id: r.get(0)?,
            provider_id: r.get(1)?,
            title: r.get(2)?,
            turn_id: r.get::<_, Option<String>>(3)?,
            turn_n: r.get::<_, Option<rusqlite::types::Value>>(4)?.and_then(|v| match v {
                rusqlite::types::Value::Integer(n) => Some(n),
                rusqlite::types::Value::Text(t) => t.parse().ok(),
                _ => None,
            }),
            role: r.get(5)?,
            ts: r.get(6)?,
            snippet: r.get(7)?,
        })
    })?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for row in rows {
        let row = row?;
        let key = format!("{}\0{}", row.session_id, row.turn_id.clone().unwrap_or_else(|| format!("?{}", row.ts)));
        if !seen.insert(key) {
            continue;
        }
        out.push(row);
        if out.len() >= max {
            break;
        }
    }
    Ok(out)
}

/// Sessions of the project whose indexed title holds the whole query, newest indexed first.
pub(crate) fn ai_title_hits(c: &Connection, project_path: &str, raw_query: &str, limit: usize) -> rusqlite::Result<Vec<TitleHit>> {
    let q = js_trim(raw_query);
    if q.is_empty() {
        return Ok(vec![]);
    }
    let pattern = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let mut stmt = c.prepare(
        "SELECT session_id, provider_id, title FROM session_meta WHERE project_path = ?1 AND title != '' AND title LIKE ?2 ESCAPE '\\' ORDER BY indexed_at DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![project_path, pattern, limit.clamp(1, MAX_AI_SEARCH_HITS) as i64], |r| Ok(TitleHit { session_id: r.get(0)?, provider_id: r.get(1)?, title: r.get(2)? }))?;
    rows.collect()
}

// ---- the route

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map(|t| t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()).unwrap_or_default()
}

/// Most bytes of a transcript's head read to find its opening prompt.
const TITLE_READ_BYTES: u64 = 4 * 1024 * 1024;

struct Titled {
    size: u64,
    modified: Option<std::time::SystemTime>,
    title: String,
}

/// Titles read from transcripts, by path and the size and mtime they were read under: a search of the chat list asks for every
/// chat's title before it asks whether the chat changed, so a title is read again only when its file did.
static TITLES: std::sync::LazyLock<Mutex<HashMap<std::path::PathBuf, Titled>>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
/// Titles read from disk, for the test that a second search reads none.
static TITLE_READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn titled(path: &std::path::Path, codex: bool) -> String {
    let stamp = std::fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()));
    if let Some((size, modified)) = stamp {
        if let Some(t) = TITLES.lock().unwrap_or_else(|e| e.into_inner()).get(path).filter(|t| t.size == size && t.modified == modified) {
            return t.title.clone();
        }
    }
    TITLE_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let title = if codex { crate::tab_tools::codex_turns::rollout_title(path).unwrap_or_else(|| "Codex session".into()) } else { first_prompt(path) };
    if let Some((size, modified)) = stamp {
        let mut cache = TITLES.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() > 50_000 {
            cache.clear();
        }
        cache.insert(path.to_owned(), Titled { size, modified, title: title.clone() });
    }
    title
}


/// What the reference lists a chat under when nothing named it: its first prompt on one line, or "Chat".
fn first_prompt(path: &std::path::Path) -> String {
    use std::io::{BufRead, Read};
    let Ok(file) = std::fs::File::open(path) else { return "Chat".into() };
    // Only the head of the file is read: a prompt past it is not looked for, and a line cut by the limit does not parse.
    for line in std::io::BufReader::new(file.take(TITLE_READ_BYTES)).split(b'\n') {
        let Ok(line) = line else { break };
        let line = line.as_slice();
        let Ok(record) = serde_json::from_slice::<Value>(line) else { continue };
        if record["type"] != "user" || !super::turns::real_prompt(&record) {
            continue;
        }
        let text = match &record["message"]["content"] {
            Value::String(t) => t.clone(),
            Value::Array(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join(" "),
            _ => continue,
        };
        let stripped = crate::speech::voice_hints::strip_trailing_user_blocks(&super::turns::strip_shared_context(&text));
        let one_line = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
        if !one_line.is_empty() {
            return one_line;
        }
    }
    "Chat".into()
}

/// The project's chats as the chat list shows them: its rows for every provider, and the Antigravity and Cursor sessions that are on
/// disk with no row of ours (`chatService.listSessions(undefined, projectPath)`).
fn sessions_of(c: &Connection, home: &std::path::Path, name: &str) -> rusqlite::Result<Vec<SessionInfo>> {
    let project_path = crate::api::chat_project_path(c, home, name).ok();
    let mut stmt = c.prepare(
        "SELECT s.id, s.created, coalesce(ag.acp_id, cur.cli_id), st.title, s.title, c.thread_id
         FROM chat_sessions s
         LEFT JOIN codex_sessions c ON c.id=s.id
         LEFT JOIN antigravity_sessions ag ON ag.id=s.id
         LEFT JOIN cursor_sessions cur ON cur.id=s.id
         LEFT JOIN session_titles st ON st.session_id=coalesce(c.thread_id, ag.acp_id, cur.cli_id, s.id)
         WHERE coalesce(s.project,CASE WHEN s.id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END)=?1 ORDER BY s.rowid",
    )?;
    let rows = stmt
        .query_map([name], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    // Antigravity's sessions on disk, with what the disk says of each (`listSessionsByDir`), and Cursor's that ran in this folder.
    let agy_disk: Vec<(String, String, String, String)> = project_path.as_deref().map(|p| crate::antigravity::history::list_disk_sessions(c, home, p)).unwrap_or_default();
    let cursor_disk: Vec<(String, String, String)> = project_path.as_deref().map(crate::cursor::list_project_disk_sessions).unwrap_or_default();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (id, created, mapped, custom, plain, thread) in rows {
        // The provider is `row_provider`'s to say, not a test on one provider's table.
        let chat_kind = crate::basic::sessions::row_provider(c, &id);
        if matches!(chat_kind, "antigravity" | "cursor") {
            // A chat is the provider's own session under the id that provider gave it; one that never ran has no conversation to find.
            let Some(history_id) = mapped else { continue };
            seen.insert(history_id.clone());
            let (provider, disk_title, updated) = if chat_kind == "antigravity" {
                let found = agy_disk.iter().find(|d| d.0 == history_id);
                ("antigravity", found.map(|d| d.1.clone()), found.map(|d| d.3.clone()))
            } else {
                let file = crate::cursor::find_store_db(&history_id, project_path.as_deref());
                let modified = file.and_then(|f| std::fs::metadata(f).ok()).and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| iso(d.as_millis() as i64));
                ("cursor", cursor_disk.iter().find(|d| d.0 == history_id).map(|d| d.1.clone()), modified)
            };
            out.push(SessionInfo { id: history_id.clone(), provider: provider.into(), history_id, title: Some(custom.or(disk_title).or(plain).unwrap_or_default()), created, updated, path: None });
            continue;
        }
        let (transcript, _, _) = transcript_of(c, home, &id)?;
        let file = transcript.file.filter(|_| transcript.exists);
        // The reference lists what has a conversation on disk: a chat that never ran is not there to find.
        let Some(path) = file.as_ref() else { continue };
        seen.insert(id.clone());
        seen.extend(thread);
        // A name kept beside the conversation (a rename, or the title the first message was sent under), else its opening prompt.
        let stored: Option<String> = c.query_row("SELECT title FROM session_titles WHERE session_id=?1", [&id], |r| r.get(0)).optional()?;
        let title = Some(stored.unwrap_or_else(|| titled(path, chat_kind == "codex")));
        let updated = file.as_ref().and_then(|f| std::fs::metadata(f).ok()).and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| iso(d.as_millis() as i64));
        // Reported as recorded: a provider this build does not run keeps its own name, never "claude".
        let provider = crate::basic::sessions::recorded_provider(c, &id)?;
        out.push(SessionInfo { history_id: id.clone(), id, provider, title, created, updated, path: file });
    }
    for (id, title, created, updated) in agy_disk {
        if seen.insert(id.clone()) {
            out.push(SessionInfo { history_id: id.clone(), id, provider: "antigravity".into(), title: Some(title), created, updated: Some(updated), path: None });
        }
    }
    for (id, title, created) in cursor_disk {
        if seen.insert(id.clone()) {
            let modified = crate::cursor::find_store_db(&id, project_path.as_deref()).and_then(|f| std::fs::metadata(f).ok()).and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| iso(d.as_millis() as i64));
            out.push(SessionInfo { history_id: id.clone(), id, provider: "cursor".into(), title: Some(title), created, updated: modified, path: None });
        }
    }
    // Claude's transcripts and Codex's rollouts of the project that no chat row of ours names (`listSessionsByDir`).
    let stored_title = |id: &str| c.query_row("SELECT title FROM session_titles WHERE session_id=?1", [id], |r| r.get::<_, String>(0)).optional().ok().flatten();
    if let Some(dir) = project_path.as_deref().and_then(|p| crate::chat::history::project_transcript_dir(p).ok()) {
        let mut files: Vec<(String, std::path::PathBuf, i64)> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                let id = path.file_name()?.to_str()?.strip_suffix(".jsonl")?.to_owned();
                uuid::Uuid::parse_str(&id).ok()?;
                let modified = e.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64;
                Some((id, path, modified))
            })
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        for (id, path, modified) in files {
            if seen.insert(id.clone()) {
                let title = stored_title(&id).unwrap_or_else(|| titled(&path, false));
                out.push(SessionInfo { history_id: id.clone(), id, provider: "claude".into(), title: Some(title), created: iso(modified), updated: Some(iso(modified)), path: Some(path) });
            }
        }
    }
    if let Some(path) = project_path.as_deref() {
        for r in crate::tab_tools::codex_turns::project_rollouts(home, crate::tab_tools::codex_turns::default_sessions_root(), path) {
            if seen.insert(r.id.clone()) {
                let title = stored_title(&r.id).unwrap_or_else(|| titled(&r.path, true));
                out.push(SessionInfo { history_id: r.id.clone(), id: r.id, provider: "codex".into(), title: Some(title), created: r.created.unwrap_or_else(|| iso(r.modified_ms)), updated: Some(iso(r.modified_ms)), path: Some(r.path) });
            }
        }
    }
    // Match TS `chatService.listSessions(undefined, projectPath)`: raw provider sessions carry no
    // `manager`/`pinned` flags yet, so `all.sort(compareSessionsByActivity)` sorts purely by
    // activity time descending (and Claude SDK breaks equal-ms ties by `sessionId` descending).
    sort_sessions_by_activity(&mut out);
    Ok(out)
}

fn results_page_limit(raw: Option<&String>) -> i64 {
    let n = raw.map_or(Some(30), |t| parse_int_prefix(t)).filter(|n| *n != 0).unwrap_or(30);
    n.min(100)
}

#[derive(Clone, Debug)]
pub(crate) struct ListedChat {
    pub id: String,
    pub provider_id: String,
    pub title: String,
    pub last_active: Option<String>,
    pub activity_ms: i64,
    pub pinned: bool,
    pub manager: bool,
    pub tag_name: Option<String>,
    pub design_slug: Option<String>,
}

/// Every non-Assistant chat of project `name` enriched with pin/manager/tag/design, ordered by
/// activity descending (`stale_key`). Used by the Assistant's `chat_list_sessions` tool.
pub(crate) fn list_project_chats(c: &Connection, home: &std::path::Path, name: &str) -> rusqlite::Result<Vec<ListedChat>> {
    let sessions = sessions_of(c, home, name)?;
    let pinned: HashSet<String> = c
        .prepare("SELECT session_id FROM session_pins")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    let managers: HashSet<String> = c
        .prepare("SELECT session_id FROM manager_chats")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    let assistants: HashSet<String> = c
        .prepare("SELECT id FROM assistant_sessions UNION SELECT c.thread_id FROM assistant_sessions a JOIN codex_sessions c ON c.id=a.id WHERE c.thread_id IS NOT NULL")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    let mut tags: HashMap<String, String> = HashMap::new();
    let mut stmt = c.prepare("SELECT st.session_id, t.name FROM session_tags st JOIN project_tags t ON t.id=st.tag_id")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, tag_name) = row?;
        tags.insert(id, tag_name);
    }
    let mut designs: HashMap<String, String> = HashMap::new();
    let mut stmt = c.prepare("SELECT session_id, design_slug FROM session_designs")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, slug) = row?;
        designs.insert(id, slug);
    }
    let mut out = Vec::with_capacity(sessions.len());
    let mut seen = HashSet::new();
    for info in sessions {
        let canonical = super::sessions::live_id(c, &info.id);
        if assistants.contains(&info.id) || assistants.contains(&canonical) {
            continue;
        }
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let stored_canon: Option<String> = c
            .query_row("SELECT title FROM session_titles WHERE session_id=?1", [&canonical], |r| r.get(0))
            .optional()?;
        let raw_title = stored_canon
            .filter(|t| !t.trim().is_empty())
            .or_else(|| info.title.clone().filter(|t| !t.trim().is_empty()))
            .unwrap_or_default();
        let title = super::turns::strip_shared_context(&raw_title);
        let activity_ms = stale_key(&info);
        let last_active = info.updated.clone().or_else(|| (!info.created.is_empty()).then_some(info.created.clone()));
        let is_pinned = pinned.contains(&canonical) || pinned.contains(&info.id);
        let is_manager = managers.contains(&canonical) || managers.contains(&info.id);
        let tag_name = tags.get(&canonical).or_else(|| tags.get(&info.id)).cloned();
        let design_slug = designs.get(&canonical).or_else(|| designs.get(&info.id)).cloned();
        out.push(ListedChat {
            id: canonical,
            provider_id: info.provider,
            title,
            last_active,
            activity_ms,
            pinned: is_pinned,
            manager: is_manager,
            tag_name,
            design_slug,
        });
    }
    Ok(out)
}

async fn search(State(s): State<Server>, Path(name): Path<String>, RawQuery(raw): RawQuery) -> Reply {
    let q = query_first(raw.as_deref());
    let query = js_trim(q.get("q").map(String::as_str).unwrap_or("")).to_string();
    let limit = results_page_limit(q.get("limit"));
    let (results, indexing) = search_project_chats(&s, &name, &query, limit).await?;
    Ok(ok(json!({"results": results, "indexing": indexing})))
}

pub(crate) async fn search_project_chats(s: &Server, name: &str, raw_query: &str, limit: i64) -> Result<(Vec<Value>, Value), crate::api::Failure> {
    let query = js_trim(raw_query).to_string();
    let name_owned = name.to_owned();
    let server = s.clone();
    let home = s.home.clone();
    let (project, sessions, pinned, tags, designs) = db(s.clone(), move |c| {
        let path = chat_project_path(c, &home, &name_owned)?;
        let sessions = sessions_of(c, &home, &name_owned)?;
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
        return Ok((vec![], status(total)));
    }
    enumerated().lock().unwrap().insert(project.clone(), sessions.len());
    let indexing = status(sessions.len() as i64);
    start_backfill(&server, &project, sessions.clone());

    let match_query = fts_query(&query);
    let hits: Vec<(String, String, String, String)> = match (&index, match_query.is_empty(), limit > 0) {
        (Some(c), false, true) => {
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
    let results = collect_and_rank_search_results(&sessions, hits, &pinned, &tags, &designs, &query, limit);
    Ok((results, indexing))
}

fn collect_and_rank_search_results(
    sessions: &[SessionInfo],
    hits: Vec<(String, String, String, String)>,
    pinned: &HashSet<String>,
    tags: &HashMap<String, Value>,
    designs: &HashMap<String, String>,
    query: &str,
    limit: i64,
) -> Vec<Value> {
    let mut results: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let needle = query.to_lowercase();
    for info in sessions {
        if results.len() as i64 >= limit {
            break;
        }
        if !info.title.as_deref().unwrap_or("").to_lowercase().contains(&needle) {
            continue;
        }
        seen.insert(info.id.clone());
        results.push(json!({
            "sessionId": info.id,
            "providerId": info.provider,
            "title": info.title,
            "snippet": info.title.clone().unwrap_or_default(),
            "messageId": "",
            "matchedIn": "title",
            "ts": session_ts(info),
            "pinned": pinned.contains(&info.id),
            "tag": tags.get(&info.id).cloned().unwrap_or(Value::Null),
        }));
    }
    let by_id: HashMap<&str, &SessionInfo> = sessions.iter().map(|s| (s.id.as_str(), s)).collect();
    for (session_id, message_id, hit_ts, snippet) in hits {
        if results.len() as i64 >= limit {
            break;
        }
        if !seen.insert(session_id.clone()) {
            continue;
        }
        let info = by_id.get(session_id.as_str());
        let ts = info
            .map(|i| session_ts(i))
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .unwrap_or(hit_ts);
        results.push(json!({
            "sessionId": session_id,
            "providerId": info.map(|i| json!(i.provider)).unwrap_or(Value::Null),
            "title": info.map(|i| json!(i.title)).unwrap_or(Value::Null),
            "snippet": snippet,
            "messageId": message_id,
            "matchedIn": "content",
            "ts": ts,
            "pinned": pinned.contains(&session_id),
            "tag": tags.get(&session_id).cloned().unwrap_or(Value::Null),
        }));
    }
    for r in results.iter_mut() {
        let slug = designs.get(r["sessionId"].as_str().unwrap_or("")).cloned();
        r["designSlug"] = slug.map(Value::String).unwrap_or(Value::Null);
    }
    // Pinned first, then title matches above content, then the most recent of each.
    let when = |v: &Value| v["ts"].as_str().and_then(parse_ts_ms);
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
    results
}

#[cfg(test)]
mod ai_search_tests {
    use super::*;

    fn claude_prompt_line(text: &str) -> String {
        json!({"type":"user","uuid":"aaaaaaaa-0000-4000-8000-000000000001","promptId":"pppppppp-0000-4000-8000-000000000001","message":{"role":"user","content":text}}).to_string() + "\n"
    }

    #[test]
    fn a_title_is_read_from_its_file_once_and_again_only_when_the_file_changes() {
        let dir = std::env::temp_dir().join(format!("tt-titles-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (claude, codex) = (dir.join("c.jsonl"), dir.join("rollout.jsonl"));
        std::fs::write(&claude, claude_prompt_line("Plan the harbour")).unwrap();
        std::fs::write(&codex, json!({"type":"session_meta","payload":{"id":"x","cwd":"/p"}}).to_string() + "\n" + &json!({"type":"event_msg","payload":{"type":"user_message","message":"Feed the gulls"}}).to_string() + "\n").unwrap();
        let reads = || TITLE_READS.load(std::sync::atomic::Ordering::Relaxed);
        let start = reads();
        assert_eq!(titled(&claude, false), "Plan the harbour");
        assert_eq!(titled(&codex, true), "Feed the gulls");
        assert_eq!(reads() - start, 2);
        // A second search of the chat list: the same answers, no file opened (the files could not even be read).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in [&claude, &codex] {
                std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o000)).unwrap();
            }
        }
        assert_eq!(titled(&claude, false), "Plan the harbour");
        assert_eq!(titled(&codex, true), "Feed the gulls");
        assert_eq!(reads() - start, 2, "a title whose file did not change is not read again");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in [&claude, &codex] {
                std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
        }
        // The file grew: it is read again.
        let mut grown = std::fs::read_to_string(&claude).unwrap();
        grown.push_str(&claude_prompt_line("Another"));
        std::fs::write(&claude, grown).unwrap();
        assert_eq!(titled(&claude, false), "Plan the harbour");
        assert_eq!(reads() - start, 3);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_the_head_of_a_transcript_is_read_for_its_title() {
        let dir = std::env::temp_dir().join(format!("tt-titles-head-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.jsonl");
        // One line of junk longer than the head that is read, then a prompt that is never reached.
        let mut text = "x".repeat(TITLE_READ_BYTES as usize + 1024);
        text.push('\n');
        text.push_str(&claude_prompt_line("Too late"));
        std::fs::write(&path, text).unwrap();
        assert_eq!(first_prompt(&path), "Chat");
        std::fs::remove_dir_all(&dir).ok();
    }

    fn index() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        init_schema(&c).unwrap();
        c
    }

    fn row(c: &Connection, session: &str, project: &str, turn: Option<(&str, i64)>, text: &str, tool_text: &str, ts: &str) {
        c.execute(
            "INSERT INTO messages_fts (text, tool_text, session_id, project_path, message_id, turn_id, turn_n, role, ts) VALUES (?1, ?2, ?3, ?4, 'm', ?5, ?6, 'user', ?7)",
            params![text, tool_text, session, project, turn.map(|t| t.0), turn.map(|t| t.1), ts],
        )
        .unwrap();
    }

    fn meta(c: &Connection, session: &str, project: &str, title: &str, indexed_at: i64) {
        c.execute("INSERT INTO session_meta (session_id, project_path, provider_id, title, indexed_at) VALUES (?1, ?2, 'claude', ?3, ?4)", params![session, project, title, indexed_at]).unwrap();
    }

    #[test]
    fn the_schema_is_stamped_version_3_once() {
        let c = index();
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 3);
    }

    #[test]
    fn a_store_a_newer_build_migrated_is_left_exactly_as_it_is() {
        let dir = std::env::temp_dir().join(format!("tt-v4-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("search-index-v3.db");
        let _ = std::fs::remove_file(&path);
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch("CREATE TABLE messages (id INTEGER PRIMARY KEY, body TEXT); CREATE TABLE session_meta (session_id TEXT PRIMARY KEY, other TEXT); PRAGMA user_version = 4;").unwrap();
        }
        let schema = |c: &Connection| -> Vec<(String, String, String)> {
            let mut st = c.prepare("SELECT type, name, COALESCE(sql, '') FROM sqlite_schema ORDER BY name").unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
        };
        let before = schema(&Connection::open(&path).unwrap());
        let c = Connection::open(&path).unwrap();
        init_schema(&c).unwrap();
        assert_eq!(schema(&c), before, "no table, index or view is created, altered or dropped");
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 4, "and the version is not stamped over");
    }

    #[test]
    fn an_index_saved_before_content_was_widened_is_read_again_and_gains_the_content() {
        let c = index();
        // A title-only row as the previous build wrote it for a Codex chat: its version is 5 and its mtime still matches.
        c.execute("INSERT INTO session_meta (session_id, project_path, provider_id, title, jsonl_mtime, indexed_at, msg_count, indexer_version) VALUES ('cx', '/p', 'codex', 'Count the narwhal pod', 1000, 1, 0, 5)", []).unwrap();
        assert!(ai_text_hits(&c, "/p", "narwhal", 10).unwrap().is_empty());
        assert!(is_stale(&c, "cx", 1000), "a row written by an earlier indexer is stale although the file did not change");
        let dir = std::env::temp_dir().join(format!("tt-reindex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout.jsonl");
        let rec = |kind: &str, payload: Value| json!({"timestamp":"2026-12-01T10:00:00.000Z","type":kind,"payload":payload}).to_string();
        let lines = [
            rec("event_msg", json!({"type":"task_started","turn_id":"turn-1"})),
            rec("event_msg", json!({"type":"user_message","message":"Count the narwhal pod"})),
            rec("event_msg", json!({"type":"agent_message","message":"seven narwhals"})),
            rec("event_msg", json!({"type":"task_complete","turn_id":"turn-1"})),
        ];
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        let info = SessionInfo { id: "cx".into(), provider: "codex".into(), history_id: "cx".into(), title: Some("Count the narwhal pod".into()), created: String::new(), updated: None, path: Some(path.clone()) };
        write_index(&c, "/p", &info, 1000, &codex_messages(&path)).unwrap();
        let hits = ai_text_hits(&c, "/p", "narwhal", 10).unwrap();
        assert_eq!(hits.len(), 1, "one hit for the turn, and the old title row did not make a second");
        assert_eq!((hits[0].turn_id.as_deref(), hits[0].turn_n), (Some("turn-1"), Some(1)));
        assert!(!is_stale(&c, "cx", 1000), "and the row now carries the current version");
        let rows: i64 = c.query_row("SELECT COUNT(*) FROM session_meta WHERE session_id='cx'", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn a_cursor_or_antigravity_chat_is_indexed_by_its_content_with_no_turn_to_name() {
        let c = index();
        let info = |provider: &str| SessionInfo { id: format!("{provider}-1"), provider: provider.into(), history_id: format!("{provider}-1"), title: Some("t".into()), created: String::new(), updated: None, path: None };
        let messages = vec![
            json!({"id":"m0","role":"user","content":"find the platypus","timestamp":"2026-12-01T10:00:00.000Z"}),
            json!({"id":"m1","role":"assistant","content":"the platypus is here","timestamp":"2026-12-01T10:00:01.000Z"}),
        ];
        for provider in ["cursor", "antigravity"] {
            write_index(&c, "/p", &info(provider), 5, &messages).unwrap();
        }
        let hits = ai_text_hits(&c, "/p", "platypus", 10).unwrap();
        let mut seen: Vec<_> = hits.iter().map(|h| (h.session_id.as_str(), h.provider_id.as_str(), h.turn_id.is_none())).collect();
        seen.sort();
        assert!(seen.contains(&("antigravity-1", "antigravity", true)) && seen.contains(&("cursor-1", "cursor", true)), "{seen:?}");
        assert!(ai_text_hits(&c, "/other", "platypus", 10).unwrap().is_empty(), "another project finds nothing");
    }

    #[test]
    fn a_codex_chat_is_indexed_by_its_content_and_stamped_by_native_turn() {
        let dir = std::env::temp_dir().join(format!("tt-codex-index-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout.jsonl");
        let rec = |kind: &str, payload: Value| json!({"timestamp":"2026-12-01T10:00:00.000Z","type":kind,"payload":payload}).to_string();
        let lines = [
            rec("event_msg", json!({"type":"task_started","turn_id":"turn-1"})),
            rec("event_msg", json!({"type":"user_message","message":"find the narwhal"})),
            rec("event_msg", json!({"type":"agent_message","message":"the narwhal is here"})),
            rec("event_msg", json!({"type":"task_complete","turn_id":"turn-1"})),
        ];
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        let info = SessionInfo { id: "cx".into(), provider: "codex".into(), history_id: "cx".into(), title: None, created: String::new(), updated: None, path: Some(path.clone()) };
        let messages = codex_messages(&path);
        assert_eq!(messages.len(), 2);
        let stamps = stamp_turns(&info, &messages);
        assert_eq!(stamps, vec![Some(("turn-1".to_string(), 1)), Some(("turn-1".to_string(), 1))]);
    }

    #[test]
    fn only_the_text_column_is_matched_and_a_turn_is_named_once() {
        let c = index();
        meta(&c, "s1", "/p", "Plan", 1);
        row(&c, "s1", "/p", Some(("t1", 1)), "we chose zebrafinch for the logo", "", "2026-12-01T10:00:00Z");
        row(&c, "s1", "/p", Some(("t1", 1)), "zebrafinch again in the same turn", "", "2026-12-01T10:00:01Z");
        row(&c, "s1", "/p", Some(("t2", 2)), "nothing here", "password=hunter2 zebrafinch", "2026-12-01T10:00:02Z");
        row(&c, "s2", "/other", Some(("t9", 1)), "zebrafinch in another project", "", "2026-12-01T10:00:03Z");
        row(&c, "s1", "/p", None, "zebra before the turn was known", "", "2026-12-01T10:00:04Z");
        let hits = ai_text_hits(&c, "/p", "zebrafinch", 10).unwrap();
        let turns: Vec<_> = hits.iter().map(|h| (h.session_id.as_str(), h.turn_id.clone(), h.turn_n)).collect();
        assert_eq!(turns, vec![("s1", Some("t1".to_string()), Some(1))], "tool text and other projects are not read, one hit per turn");
        assert_eq!(hits[0].title, "Plan");
        let prefix = ai_text_hits(&c, "/p", "zebra", 10).unwrap();
        assert_eq!(prefix.len(), 2, "prefix match: the first turn, and the message with no turn yet");
        assert!(prefix.iter().any(|h| h.turn_id.is_none()));
        assert!(ai_text_hits(&c, "/p", "***", 10).unwrap().is_empty());
        assert_eq!(ai_text_hits(&c, "/p", "zebra", 1).unwrap().len(), 1);
    }

    #[test]
    fn titles_match_the_whole_query_literally_newest_indexed_first() {
        let c = index();
        meta(&c, "a", "/p", "100% sure plan", 1);
        meta(&c, "b", "/p", "Plan_b", 3);
        meta(&c, "c", "/p", "plan c", 2);
        meta(&c, "d", "/other", "plan d", 9);
        meta(&c, "e", "/p", "", 9);
        let ids = |q: &str| ai_title_hits(&c, "/p", q, 10).unwrap().into_iter().map(|t| t.session_id).collect::<Vec<_>>();
        assert_eq!(ids("plan"), vec!["b", "c", "a"]);
        assert_eq!(ids("100%"), vec!["a"], "a % in the query is a character, not a wildcard");
        assert_eq!(ids("plan_b"), vec!["b"]);
        assert!(ids("pla_").is_empty(), "nor is _");
        assert!(ids("   ").is_empty());
    }
    #[test]
    fn messages_are_stamped_by_record_uuid_and_never_onto_an_unknown_prompt() {
        let dir = std::env::temp_dir().join(format!("tt-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let user = |uuid: &str, pid: &str, text: &str| json!({"type":"user","uuid":uuid,"promptId":pid,"timestamp":"2026-12-01T10:00:00.000Z","message":{"role":"user","content":text}}).to_string();
        let reply = |uuid: &str| json!({"type":"assistant","uuid":uuid,"timestamp":"2026-12-01T10:00:01.000Z","message":{"id":format!("msg_{uuid}"),"role":"assistant","content":[{"type":"text","text":"ok"}]}}).to_string();
        std::fs::write(&path, [user("u1", "p1", "first"), reply("r1"), user("u2", "p2", "second"), reply("r2")].join("\n") + "\n").unwrap();
        let info = SessionInfo { id: "s".into(), provider: "claude".into(), history_id: "s".into(), title: None, created: String::new(), updated: None, path: Some(path) };
        let messages = vec![
            json!({"role":"user","content":"first","sdkUuid":"u1"}),
            json!({"role":"assistant","content":"merged, no uuid"}),
            json!({"role":"assistant","content":"ok","sdkUuid":"r2"}),
            json!({"role":"user","content":"written after the scan","sdkUuid":"u3"}),
            json!({"role":"assistant","content":"its answer"}),
        ];
        let stamps = stamp_turns(&info, &messages);
        assert_eq!(stamps[0], Some(("u:u1".to_string(), 1)));
        assert_eq!(stamps[1], Some(("u:u1".to_string(), 1)), "a message with no uuid takes the turn before it");
        assert_eq!(stamps[2], Some(("u:u2".to_string(), 2)));
        assert_eq!(stamps[3], None, "a real prompt the scan has not seen opens no known turn");
        assert_eq!(stamps[4], None);
        let other = SessionInfo { provider: "codex".into(), ..info };
        assert!(stamp_turns(&other, &messages).iter().all(Option::is_none));
    }

    #[test]
    fn search_limit_uses_activity_order_before_pin_sort_and_breaks_ties_like_reference() {
        let mk = |id: &str, provider: &str, title: &str, updated: Option<&str>, created: &str| SessionInfo {
            id: id.into(),
            provider: provider.into(),
            history_id: id.into(),
            title: Some(title.into()),
            created: created.into(),
            updated: updated.map(str::to_owned),
            path: None,
        };

        // 1. Pre-limit selection uses raw activity recency (no manager/pinned pre-boost), matching
        // TS `chatService.listSessions` -> `searchProjectChats`: newer unpinned CHAT5 wins limit=1
        // over older pinned CHAT4 (even with more occurrences of "zebra"), while limit=2 collects
        // both and then promotes pinned CHAT4 ahead of CHAT5 in the post-limit sort.
        let mut sessions = vec![
            mk("chat0", "claude", "Plain chat", Some("2026-11-01T10:00:10.000Z"), "2026-11-01T10:00:00.000Z"),
            mk("chat4", "claude", "zebra stripes and zebra crossings, zebra zebra", Some("2026-11-01T10:00:40.000Z"), "2026-11-01T10:00:00.000Z"),
            mk("chat5", "claude", "a zebra in the tagged chat", Some("2026-11-01T10:00:50.000Z"), "2026-11-01T10:00:00.000Z"),
        ];
        sort_sessions_by_activity(&mut sessions);
        assert_eq!(
            sessions.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["chat5", "chat4", "chat0"]
        );

        let pinned: HashSet<String> = ["chat4".to_string()].into_iter().collect();
        let mut tags = HashMap::new();
        tags.insert("chat5".to_string(), json!({"id": 9, "name": "Important", "color": "#ff0000"}));
        let designs = HashMap::new();
        let content_hits = vec![
            ("chat0".to_string(), "m0".to_string(), "2026-11-01T10:00:10.000Z".to_string(), "…<mark>zebra</mark>".to_string()),
        ];

        let lim1 = collect_and_rank_search_results(&sessions, content_hits.clone(), &pinned, &tags, &designs, "zebra", 1);
        assert_eq!(lim1.len(), 1);
        assert_eq!(lim1[0]["sessionId"], "chat5");
        assert_eq!(lim1[0]["pinned"], false);
        assert_eq!(lim1[0]["matchedIn"], "title");

        let lim2 = collect_and_rank_search_results(&sessions, content_hits.clone(), &pinned, &tags, &designs, "zebra", 2);
        assert_eq!(
            lim2.iter().map(|r| r["sessionId"].as_str().unwrap()).collect::<Vec<_>>(),
            vec!["chat4", "chat5"]
        );

        let all = collect_and_rank_search_results(&sessions, content_hits, &pinned, &tags, &designs, "zebra", 30);
        assert_eq!(
            all.iter().map(|r| (r["sessionId"].as_str().unwrap(), r["matchedIn"].as_str().unwrap())).collect::<Vec<_>>(),
            vec![("chat4", "title"), ("chat5", "title"), ("chat0", "content")]
        );

        // 2. Exact timestamp tie: Claude sessions break ties by sessionId descending (`sdk.mjs:aPe`),
        // cross-provider ties follow TS registry order (claude, cursor, antigravity, codex),
        // tags never alter sort order, and post-limit equal-ts ties preserve pre-sort order
        // (sessions order for titles, bm25 order for content).
        let same_ts = "2026-11-01T12:00:00.000Z";
        let mut tied = vec![
            mk("11111111-0000-4000-8000-000000000001", "claude", "zebra low id pinned", Some(same_ts), same_ts),
            mk("ffffffff-0000-4000-8000-000000000002", "claude", "zebra high id", Some(""), same_ts),
            mk("cx-1", "codex", "zebra codex", Some(same_ts), same_ts),
            mk("cur-1", "cursor", "zebra cursor", Some(same_ts), same_ts),
            mk("ag-1", "antigravity", "zebra agy", Some(same_ts), same_ts),
            mk("body-a", "claude", "Body A", Some(same_ts), same_ts),
            mk("body-b", "claude", "Body B", Some(same_ts), same_ts),
        ];
        sort_sessions_by_activity(&mut tied);
        assert_eq!(
            tied.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec![
                "ffffffff-0000-4000-8000-000000000002",
                "body-b",
                "body-a",
                "11111111-0000-4000-8000-000000000001",
                "cur-1",
                "ag-1",
                "cx-1",
            ]
        );

        let tie_pinned: HashSet<String> = ["11111111-0000-4000-8000-000000000001".to_string()].into_iter().collect();
        let mut tie_tags = HashMap::new();
        tie_tags.insert("cx-1".to_string(), json!({"id": 1, "name": "Tag", "color": "#00ff00"}));

        // Under limit=1 on an exact mtime tie, higher Claude sessionId wins before pin sort.
        let tie_lim1 = collect_and_rank_search_results(&tied, vec![], &tie_pinned, &tie_tags, &designs, "zebra", 1);
        assert_eq!(tie_lim1.len(), 1);
        assert_eq!(tie_lim1[0]["sessionId"], "ffffffff-0000-4000-8000-000000000002");

        // Post-limit with content hits in bm25 order (body-a before body-b) at the same timestamp:
        // pinned first, then titles in sessions order (tag ignored), then content in bm25 order.
        let bm25_hits = vec![
            ("body-a".to_string(), "m1".to_string(), same_ts.to_string(), "<mark>zebra</mark> best".to_string()),
            ("body-b".to_string(), "m2".to_string(), same_ts.to_string(), "<mark>zebra</mark> second".to_string()),
        ];
        let tie_all = collect_and_rank_search_results(&tied, bm25_hits, &tie_pinned, &tie_tags, &designs, "zebra", 30);
        assert_eq!(
            tie_all.iter().map(|r| r["sessionId"].as_str().unwrap()).collect::<Vec<_>>(),
            vec![
                "11111111-0000-4000-8000-000000000001",
                "ffffffff-0000-4000-8000-000000000002",
                "cur-1",
                "ag-1",
                "cx-1",
                "body-a",
                "body-b",
            ]
        );
    }
}

#[cfg(test)]
mod internal_reader_tests {
    /// The chat search indexes no internal chat (`chat::internal`), not even as the Assistant's.
    #[test]
    fn search_lists_no_internal_chat() {
        let f = crate::chat::internal::fixture::new();
        let db = f.db();
        for project in [crate::assistant::sessions::PROJECT, crate::chat::internal::PROJECT, "demo"] {
            let listed: Vec<String> = super::sessions_of(&db, &f.server.home, project).unwrap().into_iter().map(|s| s.id).collect();
            for id in f.internal() {
                assert!(!listed.iter().any(|l| l == id), "{project}: {listed:?}");
            }
        }
    }
}

#[cfg(test)]
mod peer_column_tests {
    #[test]
    fn the_index_holds_another_sessions_words_under_its_name_and_not_the_raw_block() {
        let msg = serde_json::json!({"role": "user", "content": "<cross-session-message from-name=\"a8\">\nrun it\n</cross-session-message>", "notPrompt": true, "peer": {"name": "a8", "text": "run it"}});
        let (text, tool_text) = super::columns(&msg);
        assert_eq!(format!("{text}{tool_text}"), "a8 (via Claude Code): run it");
    }
}
