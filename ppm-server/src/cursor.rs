//! Cursor CLI provider: availability probe, model discovery, NDJSON event mapping,
//! CLI arg building, and SQLite DAG history/session discovery.

use crate::api;
use axum::http::StatusCode;
use once_cell_or_std::ModelsCache;
use regex::Regex;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[path = "cursor_chat_env.rs"]
pub(crate) mod chat_env;

pub const MAX_STORE_DB_BYTES: u64 = 50 * 1024 * 1024;
const MAX_META_VALUE_BYTES: usize = 64 * 1024;

mod once_cell_or_std {
    use serde_json::Value;
    use std::time::Instant;
    pub struct ModelsCache {
        pub models: Vec<Value>,
        pub expiry: Instant,
    }
}

const MODELS_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const MODELS_TIMEOUT: Duration = Duration::from_secs(10);

static MODELS_CACHE: Mutex<Option<ModelsCache>> = Mutex::new(None);

/// Resolve `cursor-agent` executable on PATH (mirrors TS `which cursor-agent`).
pub fn resolve_cursor_exe() -> Option<PathBuf> {
    crate::storage::platform_win::which_in_path("cursor-agent", None)
}

pub fn is_available() -> bool {
    resolve_cursor_exe().is_some()
}

/// Build CLI args for `cursor-agent` (mirrors `CursorCliProvider.buildArgs`).
pub fn build_args(
    session_id: Option<&str>,
    message: &str,
    model: Option<&str>,
    permission_mode: Option<&str>,
    is_resume: bool,
) -> Vec<String> {
    let mut args = Vec::new();
    if is_resume {
        if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
            args.push(format!("--resume={sid}"));
        }
    }
    args.push("-p".into());
    args.push(message.to_owned());
    if !is_resume {
        if let Some(m) = model.filter(|s| !s.is_empty()) {
            args.push("--model".into());
            args.push(m.to_owned());
        }
    }
    args.push("--output-format".into());
    args.push("stream-json".into());
    if permission_mode.unwrap_or("default") == "bypassPermissions" {
        args.push("-f".into());
    }
    args
}

/// Extract CLI session id from `{type: "system", subtype: "init", session_id: "..."}`.
pub fn extract_session_id(raw: &Value) -> Option<String> {
    if raw.get("type").and_then(Value::as_str) == Some("system")
        && raw.get("subtype").and_then(Value::as_str) == Some("init")
    {
        return raw
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    None
}

fn normalize_tool_name(name: &str) -> &str {
    match name {
        "ApplyPatch" => "Edit",
        other => other,
    }
}

/// Map one Cursor NDJSON object to PPM WebSocket ChatEvent frames.
/// Note: `system/init` is handled internally (not broadcast over WS, matching TS `ws/chat.ts`).
pub fn map_cursor_event(raw: &Value) -> Vec<Value> {
    match raw.get("type").and_then(Value::as_str) {
        Some("assistant") => {
            let Some(parts) = raw.pointer("/message/content").and_then(Value::as_array) else {
                return Vec::new();
            };
            let mut events = Vec::new();
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = part.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            events.push(json!({"type": "text", "content": text}));
                        }
                    }
                    Some("reasoning") => {
                        if let Some(text) = part.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            events.push(json!({"type": "thinking", "content": text}));
                        }
                    }
                    Some("tool-call" | "tool_use") => {
                        let raw_name = part
                            .get("toolName")
                            .or_else(|| part.get("name"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Unknown");
                        let tool = normalize_tool_name(raw_name);
                        let tool_id = part
                            .get("toolCallId")
                            .or_else(|| part.get("id"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                        let input = part
                            .get("args")
                            .filter(|v| !v.is_null())
                            .or_else(|| part.get("input").filter(|v| !v.is_null()))
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        events.push(json!({
                            "type": "tool_use",
                            "tool": tool,
                            "input": input,
                            "toolUseId": tool_id,
                        }));
                    }
                    _ => {}
                }
            }
            events
        }
        _ => Vec::new(),
    }
}

/// Parse stdout of `cursor-agent --list-models` (`model-id - Model Label  (current, default)`).
pub fn parse_models_output(text: &str) -> Vec<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(\S+)\s+-\s+(.+?)(?:\s+\(.*\))?$").unwrap());
    let mut models = Vec::new();
    for line in text.lines() {
        if let Some(caps) = re.captures(line) {
            let value = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let label = caps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
            if !value.is_empty() && !label.is_empty() {
                models.push(json!({"value": value, "label": label}));
            }
        }
    }
    models
}

/// List available Cursor models via `cursor-agent --list-models` (cached 5 min when non-empty).
pub async fn list_models() -> Vec<Value> {
    {
        let guard = MODELS_CACHE.lock().unwrap();
        if let Some(ref c) = *guard {
            if Instant::now() < c.expiry {
                return c.models.clone();
            }
        }
    }
    let Some(exe) = resolve_cursor_exe() else {
        return Vec::new();
    };
    let child = match tokio::process::Command::new(&exe)
        .arg("--list-models")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    #[cfg(windows)]
    let mut cli_tree = crate::win_proc_tree::CliProcessTree::attach(child.id());
    let output = match tokio::time::timeout(MODELS_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(out)) => {
            #[cfg(windows)]
            {
                let leftovers = cli_tree.snapshot_leftovers();
                cli_tree.finish_and_reap("cursor-list-models", leftovers);
            }
            out
        }
        _ => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let models = parse_models_output(&text);
    if !models.is_empty() {
        let mut guard = MODELS_CACHE.lock().unwrap();
        *guard = Some(ModelsCache {
            models: models.clone(),
            expiry: Instant::now() + MODELS_CACHE_TTL,
        });
    }
    models
}

// ── History & disk session discovery (~/.cursor/chats/{md5(cwd)}/{sessionId}/store.db) ──

fn cursor_chats_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cursor").join("chats"))
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains('\0')
        && id != "."
        && id != ".."
}

fn md5_hex(input: &str) -> Option<String> {
    Some(format!("{:x}", md5::compute(input.as_bytes())))
}

fn decode_hex_utf8(hex: &str) -> Option<String> {
    let bytes = hex.trim().as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    String::from_utf8(out).ok()
}

const SHARED_CONTEXT_START: &str = "<ppm-shared-context>\n";
const SHARED_CONTEXT_END: &str = "</ppm-shared-context>\n\n";

/// Strip PPM's leading shared-context block, matching `src/shared/provider-context.ts` verbatim.
/// Literal inline markers and ordinary whitespace are preserved unchanged.
fn strip_shared_context(message: &str) -> String {
    if !message.starts_with(SHARED_CONTEXT_START) {
        return message.to_owned();
    }
    match message.find(SHARED_CONTEXT_END) {
        Some(end) => message[end + SHARED_CONTEXT_END.len()..].to_owned(),
        None => String::new(),
    }
}

fn strip_user_query(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?s)<user_query>\s*(.*?)\s*</user_query>").unwrap());
    if let Some(caps) = re.captures(text) {
        if let Some(inner) = caps.get(1) {
            if !inner.as_str().is_empty() {
                return inner.as_str().to_owned();
            }
        }
    }
    text.to_owned()
}

fn is_user_info_context(text: &str) -> bool {
    let trimmed = text.trim_start();
    if trimmed.len() <= "<user_info>".len() {
        return false;
    }
    crate::ascii_prefix::starts_with_ignore_ascii_case(trimmed, "<user_info>")
        && trimmed.as_bytes()[11].is_ascii_whitespace()
}

fn iso_from_meta_ts(v: &Value) -> Option<String> {
    if let Some(ms) = v.as_i64() {
        let dt = chrono::DateTime::from_timestamp_millis(ms)?;
        return Some(dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
    }
    if let Some(s) = v.as_str() {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
            return Some(
                dt.with_timezone(&chrono::Utc)
                    .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                    .to_string(),
            );
        }
    }
    None
}

/// Find `~/.cursor/chats/{cwdHash}/{sessionId}/store.db`.
pub fn find_store_db(session_id: &str, project_path: Option<&str>) -> Option<PathBuf> {
    if !is_safe_id(session_id) {
        return None;
    }
    let base = cursor_chats_dir()?;
    if let Some(path) = project_path.filter(|s| !s.is_empty()) {
        if let Some(hash) = md5_hex(path) {
            let candidate = base.join(hash).join(session_id).join("store.db");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let entries = std::fs::read_dir(&base).ok()?;
    for entry in entries.flatten() {
        let candidate = entry.path().join(session_id).join("store.db");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// List all Cursor sessions discovered under `~/.cursor/chats/*/*/store.db`.
/// Returns `(id, title, created_at)` sorted newest-first.
pub fn list_disk_sessions() -> Vec<(String, String, String)> {
    let Some(dir) = cursor_chats_dir() else {
        return Vec::new();
    };
    list_disk_sessions_in(&dir, None)
}

/// The Cursor sessions on disk that ran in one project's folder (`~/.cursor/chats/{md5(cwd)}/…`).
pub fn list_project_disk_sessions(project_path: &str) -> Vec<(String, String, String)> {
    let (Some(dir), Some(hash)) = (cursor_chats_dir(), md5_hex(project_path)) else {
        return Vec::new();
    };
    list_disk_sessions_in(&dir, Some(&hash))
}

fn read_bounded_meta_hex(conn: &Connection) -> Option<String> {
    // Hold one consistent SQLite read snapshot across the size check and payload read, AND
    // guard the payload SELECT itself with octet_length(value) <= MAX_META_VALUE_BYTES so a
    // concurrent WAL writer can never slip an oversized value between queries.
    let tx = conn.unchecked_transaction().ok()?;
    let (rowid, byte_len): (i64, Option<i64>) = tx
        .query_row("SELECT rowid, octet_length(value) FROM meta LIMIT 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()
        .ok()
        .flatten()?;
    let len = byte_len?;
    if len < 0 || (len as usize) > MAX_META_VALUE_BYTES {
        return None;
    }
    let raw: rusqlite::types::Value = tx
        .query_row(
            "SELECT value FROM meta WHERE rowid = ?1 AND octet_length(value) <= ?2",
            rusqlite::params![rowid, MAX_META_VALUE_BYTES as i64],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()?;
    drop(tx);
    match raw {
        rusqlite::types::Value::Text(s) if s.len() <= MAX_META_VALUE_BYTES => Some(s),
        rusqlite::types::Value::Blob(b) if b.len() <= MAX_META_VALUE_BYTES => {
            String::from_utf8(b).ok()
        }
        _ => None,
    }
}

fn list_disk_sessions_in(dir: &Path, only_cwd: Option<&str>) -> Vec<(String, String, String)> {
    let Ok(cwd_dirs) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut sessions = Vec::new();
    let mut seen = HashSet::new();
    let now_iso = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();

    for cwd_entry in cwd_dirs.flatten() {
        if only_cwd.is_some_and(|only| cwd_entry.file_name().to_str() != Some(only)) {
            continue;
        }
        let Ok(sess_dirs) = std::fs::read_dir(cwd_entry.path()) else {
            continue;
        };
        for sess_entry in sess_dirs.flatten() {
            let Some(session_id) = sess_entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !is_safe_id(&session_id) || !seen.insert(session_id.clone()) {
                continue;
            }
            let db_path = sess_entry.path().join("store.db");
            let Ok(meta) = std::fs::symlink_metadata(&db_path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let prefix: String = session_id.chars().take(8).collect();
            let mut title = format!("Cursor {prefix}");
            let mut created_at = now_iso.clone();

            if let Ok(conn) = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            {
                if let Some(json_str) = read_bounded_meta_hex(&conn).and_then(|h| decode_hex_utf8(&h))
                {
                    if let Ok(meta) = serde_json::from_str::<Value>(&json_str) {
                        if let Some(name) = meta.get("name").and_then(Value::as_str) {
                            let cleaned = crate::speech::voice_hints::strip_trailing_user_blocks(&strip_shared_context(name));
                            let first_line: String = cleaned
                                .lines()
                                .next()
                                .unwrap_or("")
                                .chars()
                                .take(80)
                                .collect();
                            if !first_line.is_empty() {
                                title = first_line;
                            }
                        }
                        if let Some(iso) = meta.get("createdAt").and_then(iso_from_meta_ts) {
                            created_at = iso;
                        }
                    }
                }
            }
            sessions.push((session_id, title, created_at));
        }
    }
    sessions.sort_by(|a, b| b.2.cmp(&a.2));
    sessions
}

fn extract_text_content(data: &[u8]) -> Option<Value> {
    let first = *data.first()?;
    if first < 0x20 && !matches!(first, b'\n' | b'\r' | b'\t') {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    if !text.starts_with('{') && !text.starts_with('[') {
        return None;
    }
    serde_json::from_str(text).ok()
}

fn parse_dag_blob(id: &str, data: &[u8], now_iso: &str, messages: &mut Vec<Value>) {
    let Some(parsed) = extract_text_content(data) else {
        return;
    };
    if let Some(obj) = parsed.as_object() {
        let Some(role) = obj.get("role").and_then(Value::as_str) else {
            return;
        };
        if role == "system" {
            return;
        }
        let Some(raw_content) = obj.get("content") else {
            return;
        };
        if raw_content.is_null() {
            return;
        }
        let mut content = if let Some(s) = raw_content.as_str() {
            if s.is_empty() {
                return;
            }
            s.to_owned()
        } else if let Some(arr) = raw_content.as_array() {
            let parts: Vec<&str> = arr
                .iter()
                .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|p| p.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()))
                .collect();
            if !parts.is_empty() {
                parts.join("\n")
            } else {
                raw_content.to_string()
            }
        } else {
            raw_content.to_string()
        };

        if role == "user" && is_user_info_context(&content) {
            return;
        }
        if role == "user" {
            content = strip_shared_context(&strip_user_query(&content));
        }
        messages.push(json!({
            "id": id,
            "role": role,
            "content": content,
            "timestamp": now_iso,
        }));
    } else if let Some(arr) = parsed.as_array() {
        let parts: Vec<&str> = arr
            .iter()
            .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|p| p.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()))
            .collect();
        if !parts.is_empty() {
            let text = parts.join("\n");
            let is_user = messages.len() % 2 == 0;
            let role = if is_user { "user" } else { "assistant" };
            let content = if is_user {
                strip_shared_context(&text)
            } else {
                text
            };
            messages.push(json!({
                "id": id,
                "role": role,
                "content": content,
                "timestamp": now_iso,
            }));
        }
    }
}

#[cfg(test)]
fn parse_dag_blobs(blobs: &[(String, Vec<u8>)]) -> Vec<Value> {
    let mut messages = Vec::new();
    let now_iso = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    for (id, data) in blobs {
        parse_dag_blob(id, data, &now_iso, &mut messages);
    }
    messages
}

/// Load chat history from Cursor's SQLite DAG storage (capped at 50 MiB).
pub fn load_history(session_id: &str, project_path: Option<&str>) -> Result<Vec<Value>, api::Failure> {
    let Some(db_path) = find_store_db(session_id, project_path) else {
        return Ok(Vec::new());
    };
    load_history_from_db(&db_path)
}

fn wal_sidecar_len(db_path: &Path) -> u64 {
    let mut wal = db_path.as_os_str().to_os_string();
    wal.push("-wal");
    std::fs::symlink_metadata(Path::new(&wal))
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .unwrap_or(0)
}

fn load_history_from_db(db_path: &Path) -> Result<Vec<Value>, api::Failure> {
    let Ok(meta) = std::fs::symlink_metadata(db_path) else {
        return Ok(Vec::new());
    };
    if !meta.is_file() {
        return Ok(Vec::new());
    }
    let total_disk_bytes = meta.len().saturating_add(wal_sidecar_len(db_path));
    if total_disk_bytes > MAX_STORE_DB_BYTES {
        return Err(api::Failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Transcript exceeds 50 MiB".into(),
        ));
    }
    let Ok(conn) = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return Ok(Vec::new());
    };
    // Check each blob's byte length inside SQLite before materializing its payload.
    let Ok(mut meta_stmt) = conn.prepare("SELECT rowid, id, octet_length(data) FROM blobs ORDER BY rowid")
    else {
        return Ok(Vec::new());
    };
    let Ok(mut fetch_stmt) =
        conn.prepare("SELECT data FROM blobs WHERE rowid = ?1 AND octet_length(data) <= ?2")
    else {
        return Ok(Vec::new());
    };
    let Ok(mut rows) = meta_stmt.query([]) else {
        return Ok(Vec::new());
    };
    let now_iso = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let mut messages: Vec<Value> = Vec::new();
    let mut budget = MAX_STORE_DB_BYTES as usize;
    while let Ok(Some(r)) = rows.next() {
        let Ok(rowid) = r.get::<_, i64>(0) else {
            continue;
        };
        let Ok(id) = r.get::<_, String>(1) else {
            continue;
        };
        let Ok(Some(byte_len)) = r.get::<_, Option<i64>>(2) else {
            continue;
        };
        if byte_len < 0 || (byte_len as usize) > budget {
            return Err(api::Failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Transcript exceeds 50 MiB".into(),
            ));
        }
        let Ok(raw) = fetch_stmt.query_row(
            rusqlite::params![rowid, budget as i64],
            |fr| fr.get::<_, rusqlite::types::Value>(0),
        ) else {
            continue;
        };
        let bytes = match raw {
            rusqlite::types::Value::Blob(b) => b,
            rusqlite::types::Value::Text(s) => s.into_bytes(),
            _ => continue,
        };
        if bytes.len() > budget {
            return Err(api::Failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Transcript exceeds 50 MiB".into(),
            ));
        }
        budget -= bytes.len();
        parse_dag_blob(&id, &bytes, &now_iso, &mut messages);
    }
    Ok(messages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_info_context_check_never_cuts_inside_a_character() {
        assert!(is_user_info_context("<user_info>\nOS: win"));
        assert!(is_user_info_context("  <USER_INFO> x"));
        assert!(!is_user_info_context("<user_info>"));
        assert!(!is_user_info_context("<user_inf😀 hello world"));
        assert!(!is_user_info_context("tiếng Việt có dấu, nhiều chữ"));
        assert!(!is_user_info_context("<user_infếế hello"));
    }

    #[test]
    fn builds_cursor_args() {
        assert_eq!(
            build_args(None, "hi", Some("sonnet-4"), Some("bypassPermissions"), false),
            vec!["-p", "hi", "--model", "sonnet-4", "--output-format", "stream-json", "-f"]
        );
        assert_eq!(
            build_args(Some("sid-1"), "again", Some("sonnet-4"), Some("default"), true),
            vec!["--resume=sid-1", "-p", "again", "--output-format", "stream-json"]
        );
    }

    #[test]
    fn parses_cursor_models() {
        let out = parse_models_output(
            "auto - Auto  (current, default)\nsonnet-4.5 - Claude 4.5 Sonnet\nbad line\n",
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], json!({"value": "auto", "label": "Auto"}));
        assert_eq!(out[1], json!({"value": "sonnet-4.5", "label": "Claude 4.5 Sonnet"}));
    }

    #[test]
    fn maps_cursor_events() {
        let raw = json!({
            "type": "assistant",
            "message": {
                "content": [
                    {"type": "reasoning", "text": "hmm"},
                    {"type": "tool-call", "toolName": "ApplyPatch", "args": {"path": "a.rs"}, "toolCallId": "tc1"},
                    {"type": "text", "text": "done"}
                ]
            }
        });
        let evs = map_cursor_event(&raw);
        assert_eq!(evs.len(), 3);
        assert_eq!(evs[0], json!({"type": "thinking", "content": "hmm"}));
        assert_eq!(evs[1], json!({"type": "tool_use", "tool": "Edit", "input": {"path": "a.rs"}, "toolUseId": "tc1"}));
        assert_eq!(evs[2], json!({"type": "text", "content": "done"}));
    }

    #[test]
    fn parses_dag_blobs_filtering_system_and_wrapping() {
        let blobs = vec![
            ("b0".into(), vec![0x01, 0x02, 0x03]),
            ("b1".into(), br#"{"role":"system","content":"big prompt"}"#.to_vec()),
            ("b2".into(), br#"{"role":"user","content":"<user_info>\nos: linux\n</user_info>"}"#.to_vec()),
            ("b3".into(), br#"{"role":"user","content":"<user_query>\n<ppm-shared-context>\nctx\n</ppm-shared-context>\n\nhello cursor\n</user_query>"}"#.to_vec()),
            ("b4".into(), br#"{"role":"assistant","content":[{"type":"text","text":"reply 1"}]}"#.to_vec()),
        ];
        let msgs = parse_dag_blobs(&blobs);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"], "hello cursor");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["content"], "reply 1");
    }

    #[test]
    fn strip_shared_context_matches_ts_semantics() {
        // Literal inline markers and surrounding whitespace must be preserved verbatim.
        let inline = "  HELLO literal <ppm-shared-context>example</ppm-shared-context> tag  ";
        assert_eq!(strip_shared_context(inline), inline);

        // Actual leading header + double-newline terminator stripped; remainder preserved verbatim.
        let header = "<ppm-shared-context>\nrules\n</ppm-shared-context>\n\n  keep spaces  ";
        assert_eq!(strip_shared_context(header), "  keep spaces  ");

        // Incomplete leading header (no closing terminator) yields empty string.
        assert_eq!(strip_shared_context("<ppm-shared-context>\nunterminated"), "");
        assert_eq!(
            strip_shared_context("<ppm-shared-context>\nrules\n</ppm-shared-context>\nsingle-newline"),
            ""
        );
    }

    #[test]
    fn wal_oversized_meta_is_skipped_and_oversized_wal_history_returns_413() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "deadbeef-1111-2222-3333-444444444444";
        let sess_dir = dir.path().join("00000000000000000000000000000000").join(sid);
        std::fs::create_dir_all(&sess_dir).unwrap();
        let db_path = sess_dir.join("store.db");

        let _writer = {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE blobs (id TEXT, data BLOB);",
            )
            .unwrap();
            let big_meta = "61".repeat(128 * 1024); // 256 KiB hex (> 64 KiB cap)
            conn.execute("INSERT INTO meta(key, value) VALUES ('0', ?1)", [&big_meta])
                .unwrap();
            conn
        };

        let listed = list_disk_sessions_in(dir.path(), None);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, sid);
        assert_eq!(listed[0].1, "Cursor deadbeef");
        drop(_writer);

        // A 60 MiB zeroblob stored in a tiny 4 KiB SQLite file must be rejected via octet_length()
        // before materializing the blob.
        let zdb_path = dir.path().join("zeroblob-store.db");
        {
            let conn = Connection::open(&zdb_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE blobs (id TEXT, data BLOB);
                 INSERT INTO meta(key, value) VALUES ('0', zeroblob(100000000));
                 INSERT INTO blobs(id, data) VALUES ('z1', zeroblob(60000000));",
            )
            .unwrap();
            assert!(read_bounded_meta_hex(&conn).is_none());
        }
        let zerr = load_history_from_db(&zdb_path)
            .expect_err("60 MiB zeroblob must return 413 via octet_length check");
        assert_eq!(zerr.0, StatusCode::PAYLOAD_TOO_LARGE);

        // Two-connection WAL race repro: a concurrent writer enlarges meta.value from 4 bytes to
        // 2 MiB; the guarded payload SELECT + read snapshot never materialize the 2 MiB value.
        let race_db = dir.path().join("meta-race.db");
        let writer = Connection::open(&race_db).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO meta(key, value) VALUES ('0', '7b7d');",
            )
            .unwrap();
        let reader = Connection::open_with_flags(&race_db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        {
            let tx = reader.unchecked_transaction().unwrap();
            let (rowid, len): (i64, i64) = tx
                .query_row("SELECT rowid, octet_length(value) FROM meta LIMIT 1", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(len, 4);
            // Concurrent writer commits a 2 MiB update while reader holds its snapshot.
            let big_meta = "61".repeat(1024 * 1024);
            writer
                .execute("UPDATE meta SET value = ?1 WHERE key = '0'", [&big_meta])
                .unwrap();
            // Reader inside the same snapshot still sees only the 4-byte value, never 2 MiB.
            let val: String = tx
                .query_row(
                    "SELECT value FROM meta WHERE rowid = ?1 AND octet_length(value) <= ?2",
                    rusqlite::params![rowid, MAX_META_VALUE_BYTES as i64],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(val, "7b7d");
        }
        // Once the snapshot ends and a new read sees the 2 MiB commit, both read_bounded_meta_hex
        // and the guarded payload SELECT return None (0 rows) without materializing 2 MiB.
        assert!(read_bounded_meta_hex(&reader).is_none());
        let guarded: Option<String> = reader
            .query_row(
                "SELECT value FROM meta WHERE rowid = 1 AND octet_length(value) <= ?1",
                [MAX_META_VALUE_BYTES as i64],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert!(guarded.is_none());
        drop(reader);
        drop(writer);

        // Also test a WAL sidecar pushing total size over 50 MiB -> 413 without opening SQLite.
        let mut wal_path = db_path.as_os_str().to_os_string();
        wal_path.push("-wal");
        let wal_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .open(Path::new(&wal_path))
            .unwrap();
        wal_file.set_len(60 * 1024 * 1024).unwrap();
        drop(wal_file);

        let err = load_history_from_db(&db_path).expect_err("oversized WAL store must return 413");
        assert_eq!(err.0, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn oversized_store_db_returns_413() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("store.db");
        let f = std::fs::File::create(&db_path).unwrap();
        f.set_len(200 * 1024 * 1024).unwrap();
        drop(f);
        let err = load_history_from_db(&db_path).expect_err("200 MiB store.db must return 413");
        assert_eq!(err.0, StatusCode::PAYLOAD_TOO_LARGE);
    }
}
