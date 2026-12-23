//! A Claude chat's turns: the list, one turn, the Markdown export and the window the chat jumps to.
//!
//! A turn starts at a real prompt (see `prompt_text_of`), takes that record's `promptId` (`u:<uuid>` otherwise), and every other
//! record belongs to the newest turn by file position. The scan is made again on every request here; the history read uses
//! `with_cached_scan`, which keeps a scan while its file is only appended to, as the reference's index cache does.
use super::appearance::js_trim;
use crate::api::{chat_project_path, db, Failure};
use crate::Server;
use axum::{
    extract::{Path, RawQuery, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader},
    path::PathBuf,
    sync::OnceLock,
};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/chat/sessions/{id}/turns", get(list))
        .route("/api/project/{name}/chat/sessions/{id}/turns/{turn}", get(one))
        .route("/api/project/{name}/chat/sessions/{id}/export.md", get(export))
        .route("/api/project/{name}/chat/sessions/{id}/turn-window", get(window))
}

// ---- errors, in the reference's words and statuses

#[derive(Debug)]
pub(crate) struct TurnError(pub &'static str, pub String);
impl TurnError {
    fn status(&self) -> StatusCode {
        match self.0 {
            "invalid" => StatusCode::BAD_REQUEST,
            "session_missing" | "not_found" => StatusCode::NOT_FOUND,
            "rolled_back" => StatusCode::GONE,
            "plain_404" => StatusCode::NOT_FOUND,
            "plain_400" => StatusCode::BAD_REQUEST,
            "plain_500" => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::CONFLICT,
        }
    }
}
impl IntoResponse for TurnError {
    fn into_response(self) -> Response {
        // A failure of the project lookup is the reference's own, which names no code.
        if self.0.starts_with("plain_") {
            return (self.status(), Json(json!({"ok": false, "error": self.1}))).into_response();
        }
        (self.status(), Json(json!({"ok": false, "error": self.1, "code": self.0}))).into_response()
    }
}
impl From<Failure> for TurnError {
    fn from(f: Failure) -> Self {
        TurnError(
            match f.0 {
                StatusCode::NOT_FOUND => "plain_404",
                StatusCode::BAD_REQUEST => "plain_400",
                _ => "plain_500",
            },
            f.1,
        )
    }
}
impl From<rusqlite::Error> for TurnError {
    fn from(e: rusqlite::Error) -> Self {
        TurnError("invalid", e.to_string())
    }
}
fn invalid(text: &str) -> TurnError {
    TurnError("invalid", text.into())
}

// ---- what counts as a prompt

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("pattern"))
}

pub(crate) const CONTINUE_NUDGE: &str = "Continue from where you left off.";

/// `message` without its leading `<ppm-shared-context>` block.
pub(crate) fn strip_shared_context(message: &str) -> String {
    const START: &str = "<ppm-shared-context>\n";
    const END: &str = "</ppm-shared-context>";
    if !message.starts_with(START) {
        return message.to_string();
    }
    match message.find(&format!("{END}\n\n")) {
        Some(at) => message[at + END.len() + 2..].to_string(),
        None => String::new(),
    }
}

/// `<a>…</a>` groups made only of output a CLI-local command printed, with nothing else but blanks around them.
fn only_local_output(text: &str) -> bool {
    const NAMES: [&str; 4] = ["local-command-stdout", "local-command-stderr", "bash-stdout", "bash-stderr"];
    fn from(text: &str, groups: usize) -> bool {
        let rest = text.trim_start();
        if rest.is_empty() {
            return groups > 0;
        }
        for name in NAMES {
            let open = format!("<{name}>");
            let close = format!("</{name}>");
            if let Some(body) = rest.strip_prefix(&open) {
                let mut from_at = 0;
                while let Some(found) = body[from_at..].find(&close) {
                    let end = from_at + found + close.len();
                    if from(&body[end..], groups + 1) {
                        return true;
                    }
                    from_at += found + 1;
                }
            }
        }
        false
    }
    from(text, 0)
}

/// The text a prompt carries once the tags the CLI and the IDE add are taken off, as `parseUserMessage` decomposes it.
struct Parsed {
    text_empty: bool,
    typed: String,
    files: usize,
    terminal: Vec<String>,
    has_command: bool,
}

fn strip_tag_pairs(text: &str, names: &dyn Fn(&str) -> bool, keep_inner: bool) -> String {
    static OPEN: OnceLock<Regex> = OnceLock::new();
    let open = re(&OPEN, r"<([A-Za-z_][\w:-]*)[^>]*>");
    let mut out = String::new();
    let mut at = 0;
    let mut search = 0;
    while let Some(m) = open.captures_at(text, search) {
        let whole = m.get(0).unwrap();
        let name = m.get(1).unwrap().as_str();
        if !names(name) {
            search = whole.start() + 1;
            continue;
        }
        let close = format!("</{name}>");
        match text[whole.end()..].find(&close) {
            Some(rel) => {
                out.push_str(&text[at..whole.start()]);
                if keep_inner {
                    out.push_str(&text[whole.end()..whole.end() + rel]);
                }
                at = whole.end() + rel + close.len();
                search = at;
            }
            None => search = whole.start() + 1,
        }
    }
    out.push_str(&text[at..]);
    out
}

fn parse_user_message(content: &str) -> Parsed {
    static FENCE: OnceLock<Regex> = OnceLock::new();
    static INLINE: OnceLock<Regex> = OnceLock::new();
    static SINGLE: OnceLock<Regex> = OnceLock::new();
    static MULTI: OnceLock<Regex> = OnceLock::new();
    static AGENT: OnceLock<Regex> = OnceLock::new();
    static CMD_NAME: OnceLock<Regex> = OnceLock::new();
    static CMD_ARGS: OnceLock<Regex> = OnceLock::new();
    let decoded = crate::speech::voice_hints::strip_trailing_user_blocks(content);
    let content = decoded.as_str();
    let after_ide = js_trim(&strip_tag_pairs(content, &|n| n == "ide_opened_file", false)).to_string();
    let after_ide = if content.contains("<ide_opened_file>") { after_ide } else { content.to_string() };
    // terminal code fences at the front
    let fence = re(&FENCE, r"^```(?:bash|sh|shell|zsh)\n([\s\S]*?)\n```\s*(?:\n\n?)?");
    let mut blocks = Vec::new();
    let mut remaining = after_ide;
    while let Some(m) = fence.captures(&remaining) {
        blocks.push(m[1].to_string());
        remaining = remaining[m.get(0).unwrap().end()..].to_string();
    }
    let remaining = js_trim(&remaining).to_string();
    // attachments
    let mut files = 0usize;
    let mut rest = remaining;
    let inline = re(&INLINE, r"^\[Attached image \(contents included in this message\): (.+?)\]\n*");
    while let Some(m) = inline.find(&rest) {
        files += 1;
        rest = rest[m.end()..].to_string();
    }
    if files == 0 {
        if let Some(m) = re(&SINGLE, r"^\[Attached file: (.+?)\]\n*").find(&rest) {
            files = 1;
            rest = rest[m.end()..].to_string();
        } else if let Some(m) = re(&MULTI, r"^\[Attached files:\n([\s\S]+?)\]\n*").captures(&rest) {
            files = m[1].split('\n').filter(|l| !js_trim(l).is_empty()).count();
            let end = m.get(0).unwrap().end();
            rest = rest[end..].to_string();
        }
    }
    let unwrapped = strip_tag_pairs(&rest, &|n| n == "local-command-stdout" || n == "local-command-stderr", true);
    let system = |n: &str| {
        matches!(
            n,
            "system-reminder" | "available-deferred-tools" | "fast_mode_info" | "claudeMd" | "gitStatus" | "currentDate" | "task-notification" | "environment_details" | "local-command-caveat"
        ) || n.starts_with("antml:")
    };
    let no_sys = js_trim(&strip_tag_pairs(&unwrapped, &system, false)).to_string();
    // slash command tags
    let (command, clean) = match re(&CMD_NAME, r"<command-name>([\s\S]*?)</command-name>").captures(&no_sys) {
        None => (None, no_sys.clone()),
        Some(name) => {
            let args = re(&CMD_ARGS, r"<command-args>([\s\S]*?)</command-args>").captures(&no_sys).map(|a| js_trim(&a[1]).to_string()).filter(|a| !a.is_empty());
            let mut clean = no_sys.clone();
            for tag in ["command-name", "command-message", "command-args"] {
                clean = Regex::new(&format!(r"<{tag}>[\s\S]*?</{tag}>")).unwrap().replace_all(&clean, "").to_string();
            }
            (Some((js_trim(&name[1]).to_string(), args)), js_trim(&clean).to_string())
        }
    };
    let body = match re(&AGENT, r"^Use the (\S+) agent to\s?").find(&clean) {
        Some(m) => clean[m.end()..].to_string(),
        None => clean,
    };
    let typed = match &command {
        None => body.clone(),
        Some((name, args)) => {
            let name = name.trim_start_matches('/');
            let line = format!("/{name}{}", args.as_ref().map(|a| format!(" {a}")).unwrap_or_default());
            if body.is_empty() { line } else { format!("{line}\n\n{body}") }
        }
    };
    let text = match &command {
        Some((_, Some(args))) => if body.is_empty() { args.clone() } else { format!("{args}\n\n{body}") },
        _ => body,
    };
    Parsed { text_empty: text.is_empty(), typed, files, terminal: blocks, has_command: command.is_some() }
}

/// The prompt as the person typed it, or None when the text is not a prompt at all.
pub(crate) fn prompt_text_of(content: &str) -> Option<String> {
    static INTERRUPT: OnceLock<Regex> = OnceLock::new();
    let stripped = strip_shared_context(content);
    let trimmed = js_trim(&stripped);
    if trimmed.is_empty() || trimmed == CONTINUE_NUDGE || re(&INTERRUPT, r"^\[Request interrupted by user[^\]]*\]$").is_match(trimmed) {
        return None;
    }
    if only_local_output(trimmed) || trimmed.contains("<teammate-message") {
        return None;
    }
    let parsed = parse_user_message(&stripped);
    if parsed.text_empty && !parsed.has_command && parsed.files == 0 && parsed.terminal.is_empty() {
        return None;
    }
    if !parsed.typed.is_empty() {
        return Some(parsed.typed);
    }
    let blocks = parsed.terminal.join("\n\n");
    if !blocks.is_empty() {
        return Some(blocks);
    }
    Some(format!("{} attached file{}", parsed.files, if parsed.files == 1 { "" } else { "s" }))
}

pub(crate) fn first_line(prompt: &str, max: usize) -> String {
    let line = js_trim(prompt.trim().split('\n').next().unwrap_or("")).to_string();
    let units: Vec<u16> = line.encode_utf16().collect();
    if units.len() > max {
        format!("{}…", String::from_utf16_lossy(&units[..max - 1]))
    } else {
        line
    }
}

/// A `message.content` as one string, or None when it carries a tool result or is no text at all.
fn record_text(message: &Value) -> Option<String> {
    match message.get("content")? {
        Value::String(t) => Some(t.clone()),
        Value::Array(blocks) => {
            let mut text = String::new();
            for block in blocks {
                if block["type"] == "tool_result" {
                    return None;
                }
                if block["type"] == "text" {
                    if let Some(t) = block["text"].as_str() {
                        text.push_str(t);
                    }
                }
            }
            Some(text)
        }
        _ => None,
    }
}

pub(crate) fn flagged(record: &Value) -> bool {
    let on = |key: &str| record[key] == true;
    on("isMeta") || on("isSidechain") || on("isCompactSummary") || on("isVisibleInTranscriptOnly") || on("queueTranscriptOnly")
        || record["turnOrigin"] == "task_notification"
        || record["origin"]["kind"] == "task-notification"
        // Another session or a subagent wrote it (`SendMessage`), even where the meta flag was not kept.
        || super::peer_message::is_peer(record)
}

/// The one-line label of a prompt record, as the index stores it on the turn.
pub(crate) fn prompt_label(record: &Value) -> String {
    first_line(&prompt_text_of(&record_text(&record["message"]).unwrap_or_default()).unwrap_or_default(), 200)
}

pub(crate) fn real_prompt(record: &Value) -> bool {
    record["type"] == "user" && !flagged(record) && record_text(&record["message"]).is_some_and(|t| prompt_text_of(&t).is_some())
}

// ---- the scan

pub(crate) struct Turn {
    pub id: String,
    pub(crate) anchor: String,
    pub started_at: String,
    pub prompt: String,
    pub messages: usize,
    pub(crate) start: u64,
    pub(crate) end: Option<u64>,
}

pub(crate) struct Scan {
    pub turns: Vec<Turn>,
    /// Record uuid → index into `turns`.
    pub of_uuid: HashMap<String, usize>,
    /// Tool call id → whether it answered with an error.
    pub failed: HashMap<String, bool>,
    /// Uuids of compaction summaries.
    pub summaries: HashSet<String>,
    /// Where the complete lines end: the last turn is read up to here.
    pub indexed_to: u64,
    /// The file as the scan found it, so a reader can tell whether it is still that file.
    pub file: Stamp,
    /// Turn ids taken so far, and the reply id the newest turn ended on: what a later scan of the
    /// same file's new lines carries on from.
    used: HashSet<String>,
    last_reply: Option<String>,
}

/// What a scan knew of its file: the stat taken before it read, and a hash of the bytes just before where it stopped.
pub(crate) struct Stamp {
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
    pub fingerprint: String,
}

const FINGERPRINT_BYTES: u64 = 4096;

/// A hash of the bytes just before `offset` and the offset itself: what must not change for an appended file to count as the same one.
pub(crate) fn fingerprint_at(path: &std::path::Path, offset: u64) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};
    let from = offset.saturating_sub(FINGERPRINT_BYTES);
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(offset - from).read_to_end(&mut bytes)?;
    Ok(format!("{:x}", Sha256::new().chain_update(&bytes).chain_update(offset.to_string()).finalize()))
}

/// Whether the transcript is still the one the scan read: unchanged, or only appended to.
pub(crate) fn unchanged(path: &std::path::Path, file: &Stamp, indexed_to: u64) -> bool {
    let Ok(now) = std::fs::metadata(path) else { return false };
    if now.len() == file.size && now.modified().ok() == file.modified {
        return true;
    }
    now.len() >= indexed_to && fingerprint_at(path, indexed_to).is_ok_and(|f| f == file.fingerprint)
}

pub(super) fn turn_id_ok(id: &str) -> bool {
    static CELL: OnceLock<Regex> = OnceLock::new();
    re(&CELL, r"^(u:)?[A-Za-z0-9-]{8,64}$").is_match(id)
}

pub(crate) fn scan(path: &std::path::Path) -> std::io::Result<Scan> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    let stamp = Stamp { size: meta.len(), modified: meta.modified().ok(), fingerprint: String::new() };
    let mut scan = Scan { turns: vec![], of_uuid: HashMap::new(), failed: HashMap::new(), summaries: HashSet::new(), indexed_to: 0, file: stamp, used: HashSet::new(), last_reply: None };
    advance(&mut scan, file)?;
    scan.file.fingerprint = fingerprint_at(path, scan.indexed_to).unwrap_or_default();
    Ok(scan)
}

/// Reads on from where the scan stopped (`indexed_to`), carrying its state.
fn advance(scan: &mut Scan, mut file: File) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(scan.indexed_to))?;
    let mut reader = BufReader::new(file);
    let mut used = std::mem::take(&mut scan.used);
    let mut last_reply = scan.last_reply.take();
    let mut offset = scan.indexed_to;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        let start = offset;
        offset += read as u64;
        // A line still being written is left out.
        if line.last() != Some(&b'\n') {
            break;
        }
        scan.indexed_to = offset;
        let Ok(text) = std::str::from_utf8(&line) else { continue };
        if !text.contains("\"type\":\"user\"") && !text.contains("\"type\":\"assistant\"") {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(text) else { continue };
        let Some(uuid) = record["uuid"].as_str().filter(|u| !u.is_empty()) else { continue };
        if record["type"] == "assistant" {
            let reply = record["message"]["id"].as_str().filter(|id| id.starts_with("msg_") && id.len() <= 84 && id[4..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')).map(str::to_string);
            let same = reply.is_some() && reply == last_reply;
            if reply.is_some() && !same && !scan.turns.is_empty() {
                last_reply = reply;
            }
            attach(scan, uuid, !same);
            continue;
        }
        if record["type"] != "user" {
            continue;
        }
        for block in record["message"]["content"].as_array().into_iter().flatten() {
            if block["type"] == "tool_result" {
                if let Some(id) = block["tool_use_id"].as_str() {
                    scan.failed.insert(id.to_string(), block["is_error"] == true);
                }
            }
        }
        if real_prompt(&record) {
            let prompt_id = record["promptId"].as_str().unwrap_or("");
            let own = !prompt_id.is_empty() && turn_id_ok(prompt_id) && !prompt_id.starts_with("u:") && !used.contains(prompt_id);
            let anchor = if own { prompt_id.to_string() } else { uuid.to_string() };
            let id = if own { anchor.clone() } else { format!("u:{anchor}") };
            used.insert(id.clone());
            if let Some(previous) = scan.turns.last_mut() {
                previous.end = Some(start);
            }
            let label = prompt_label(&record);
            scan.turns.push(Turn { id, anchor, started_at: record["timestamp"].as_str().unwrap_or("").to_string(), prompt: label, messages: 1, start, end: None });
            last_reply = None;
            scan.of_uuid.insert(uuid.to_string(), scan.turns.len() - 1);
            continue;
        }
        if record["isCompactSummary"] == true {
            scan.summaries.insert(uuid.to_string());
        }
        let content = &record["message"]["content"];
        let tool_result_only = content.as_array().is_some_and(|blocks| blocks.iter().all(|b| b["type"] == "tool_result"));
        attach(scan, uuid, !tool_result_only && record["isMeta"] != true);
    }
    scan.used = used;
    scan.last_reply = last_reply;
    Ok(())
}

/// The newest scans, by transcript, kept while their file is unchanged or only appended to (the
/// reference's turn index cache): a 1.8 GB transcript is scanned once, then only its new lines.
const CACHED_SCANS: usize = 8;
type ScanSlot = std::sync::Arc<std::sync::Mutex<Option<Scan>>>;
static SCANS: OnceLock<std::sync::Mutex<Vec<(PathBuf, ScanSlot)>>> = OnceLock::new();

pub(crate) fn with_cached_scan<R>(path: &std::path::Path, f: impl FnOnce(&Scan) -> R) -> std::io::Result<R> {
    let slot = {
        let mut list = SCANS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        let slot = match list.iter().position(|(p, _)| p == path) {
            Some(i) => list.remove(i).1,
            None => ScanSlot::default(),
        };
        list.push((path.to_path_buf(), slot.clone()));
        if list.len() > CACHED_SCANS {
            list.remove(0);
        }
        slot
    };
    let mut held = slot.lock().unwrap_or_else(|e| e.into_inner());
    let file = File::open(path)?;
    let meta = file.metadata()?;
    let fresh = match held.as_mut() {
        Some(scan) if meta.len() == scan.file.size && meta.modified().ok() == scan.file.modified => false,
        Some(scan) if meta.len() >= scan.indexed_to && fingerprint_at(path, scan.indexed_to).is_ok_and(|f| f == scan.file.fingerprint) => {
            scan.file.size = meta.len();
            scan.file.modified = meta.modified().ok();
            advance(scan, file)?;
            scan.file.fingerprint = fingerprint_at(path, scan.indexed_to).unwrap_or_default();
            false
        }
        _ => true,
    };
    if fresh {
        *held = Some(scan(path)?);
    }
    Ok(f(held.as_ref().expect("scanned")))
}

fn attach(scan: &mut Scan, uuid: &str, counts: bool) {
    let Some(current) = scan.turns.len().checked_sub(1) else { return };
    scan.of_uuid.insert(uuid.to_string(), current);
    if counts {
        scan.turns[current].messages += 1;
    }
}

// ---- finding the chat

struct Session {
    id: String,
    path: PathBuf,
    project: String,
}

pub(crate) fn session_file(project_path: &str, id: &str) -> Result<PathBuf, TurnError> {
    let base = crate::platform::claude_config_dir()
        .ok_or_else(|| invalid("Claude config directory unavailable"))?;
    let canonical = std::fs::canonicalize(project_path).unwrap_or_else(|_| PathBuf::from(project_path));
    let slug = crate::chat::history::project_slug(&canonical);
    Ok(base.join("projects").join(slug).join(format!("{id}.jsonl")))
}

fn resolve(project: &str, project_path: &str, query: &HashMap<String, String>, id: &str) -> Result<Session, TurnError> {
    let provider = query.get("providerId").map(String::as_str).unwrap_or("claude");
    if provider != "claude" && provider != "codex" { // provider-lint: allow(TS session-turn-index.service.ts:60 the turn index reads Claude and Codex chats only; any other provider is "Unknown provider")
        return Err(invalid(&format!("Unknown provider: {provider}")));
    }
    if !session_id_ok(id) {
        return Err(invalid("Invalid session id"));
    }
    let missing = || TurnError("session_missing", "Session not found in this project".into());
    let path = session_file(project_path, id)?;
    if !path.is_file() {
        return Err(missing());
    }
    Ok(Session { id: id.to_string(), path, project: project.to_string() })
}

pub(super) fn session_id_ok(id: &str) -> bool {
    static ID: OnceLock<Regex> = OnceLock::new();
    re(&ID, r"^[A-Za-z0-9_-]{8,64}$").is_match(id)
}

/// A Codex chat goes to `turns_codex`, once the provider is known to be one the index reads.
fn is_codex(raw: Option<&str>) -> bool {
    super::query_first(raw).get("providerId").is_some_and(|p| p == "codex") // provider-lint: allow(TS session-turn-index.service.ts:96 the turn index has two readers, Claude's and Codex's, and `resolve` has already refused every other provider)
}

pub(crate) fn title_of(c: &rusqlite::Connection, id: &str) -> rusqlite::Result<Option<String>> {
    if let Some(t) = c.query_row("SELECT title FROM session_titles WHERE session_id=?1", [id], |r| r.get::<_, String>(0)).optional()? {
        return Ok(Some(t));
    }
    c.query_row("SELECT title FROM chat_sessions WHERE id=?1", [id], |r| r.get::<_, String>(0)).optional()
}

fn summaries(s: &Server, session: &Session, scan: &Scan) -> Vec<Value> {
    let running = s.chats.live(&session.project, &session.id).is_some_and(|l| l.running);
    let last = scan.turns.len().wrapping_sub(1);
    scan.turns
        .iter()
        .enumerate()
        .map(|(i, t)| json!({"turnId": t.id, "n": i + 1, "startedAt": t.started_at, "prompt": t.prompt, "messageCount": t.messages, "status": if i == last && running { "running" } else { "complete" }}))
        .collect()
}

async fn prepare(s: &Server, name: String, id: String, raw: Option<String>) -> Result<(Session, Scan, HashMap<String, String>), TurnError> {
    let query = super::query_first(raw.as_deref());
    let home = s.home.clone();
    let path = db(s.clone(), move |c| chat_project_path(c, &home, &name).map(|p| (p, name.clone()))).await?;
    let q = query.clone();
    tokio::task::spawn_blocking(move || {
        let session = resolve(&path.1, &path.0, &q, &id)?;
        let scanned = scan(&session.path).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { TurnError("session_missing", "Transcript not found".into()) } else { invalid("Could not read the session's turns") })?;
        Ok((session, scanned, q))
    })
    .await
    .map_err(|_| invalid("Could not read the session's turns"))?
}

// ---- GET turns, GET turns/:id

async fn list(State(s): State<Server>, Path((name, id)): Path<(String, String)>, RawQuery(raw): RawQuery) -> Result<Json<Value>, TurnError> {
    if is_codex(raw.as_deref()) {
        return super::turns_codex::list(&s, name, id, &super::query_first(raw.as_deref())).await;
    }
    let (session, scanned, query) = prepare(&s, name, id, raw).await?;
    let mut answer = json!({"sessionId": session.id, "providerId": "claude", "turns": summaries(&s, &session, &scanned)});
    if let Some(key) = query.get("resolve").filter(|k| !k.is_empty() && k.chars().count() <= 128) {
        answer["resolved"] = match scanned.of_uuid.get(key) {
            Some(&i) => json!({"turnId": scanned.turns[i].id, "n": i + 1}),
            None => Value::Null,
        };
    }
    Ok(crate::api::ok(answer))
}

async fn one(State(s): State<Server>, Path((name, id, turn)): Path<(String, String, String)>, RawQuery(raw): RawQuery) -> Result<Json<Value>, TurnError> {
    if !turn_id_ok(&turn) {
        return Err(invalid("Invalid turn id"));
    }
    if is_codex(raw.as_deref()) {
        return super::turns_codex::one(&s, name, id, turn).await;
    }
    let (session, scanned, _) = prepare(&s, name, id.clone(), raw).await?;
    let all = summaries(&s, &session, &scanned);
    let Some(found) = all.iter().find(|t| t["turnId"] == turn.as_str()).cloned() else {
        return Err(TurnError("not_found", "No such turn in this session".into()));
    };
    let first_prompt = all.first().map(|t| t["prompt"].clone());
    let session_id = session.id.clone();
    let title = db(s.clone(), move |c| Ok(crate::api::ok(json!(title_of(c, &session_id)?)))).await?.0["data"].as_str().map(str::to_string);
    let mut out = found;
    out["sessionId"] = json!(session.id);
    out["providerId"] = json!("claude");
    out["sessionTitle"] = title.map(Value::String).or(first_prompt).unwrap_or(Value::Null);
    Ok(crate::api::ok(out))
}

// ---- reading a turn's records

/// The records of the lines `[from, to)`, as parsed values with their byte start.
fn records_in(path: &std::path::Path, from: u64, to: Option<u64>) -> std::io::Result<Vec<Value>> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(from))?;
    let mut reader = BufReader::new(file);
    let mut out = Vec::new();
    let mut offset = from;
    let mut line = Vec::new();
    loop {
        if to.is_some_and(|t| offset >= t) {
            break;
        }
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 || line.last() != Some(&b'\n') {
            break;
        }
        offset += read as u64;
        if let Ok(record) = serde_json::from_slice::<Value>(&line) {
            out.push(record);
        }
    }
    Ok(out)
}

pub(crate) fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let units: Vec<u16> = flat.encode_utf16().collect();
    if units.len() > max {
        format!("{}…", String::from_utf16_lossy(&units[..max - 1]))
    } else {
        flat
    }
}

pub(crate) fn short_tool_arg(input: &Value) -> String {
    let input = if input["arguments"].is_object() { &input["arguments"] } else { input };
    if let Some(t) = input.as_str() {
        return one_line(t, 120);
    }
    if !input.is_object() {
        return String::new();
    }
    for key in ["command", "cmd", "file_path", "notebook_path", "path", "pattern", "url", "query", "description", "subject", "skill", "prompt"] {
        match &input[key] {
            Value::String(t) if !js_trim(t).is_empty() => return one_line(t, 120),
            Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_string) => {
                return one_line(&items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "), 120)
            }
            _ => (),
        }
    }
    String::new()
}

fn code(text: &str) -> String {
    let longest = Regex::new("`+").unwrap().find_iter(text).map(|m| m.as_str().len()).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') { " " } else { "" };
    format!("{fence}{pad}{text}{pad}{fence}")
}

const COMPACTED: &str = "(context compacted here)";

/// One turn as Markdown: its heading, then each person's and the assistant's part.
fn turn_markdown(turn: &Turn, n: usize, status: &str, records: &[Value], scan: &Scan) -> String {
    let mut parts = vec![format!("## Turn {n} · {}", turn.started_at)];
    #[derive(PartialEq)]
    enum Who {
        None,
        User,
        Assistant,
    }
    let mut speaker = Who::None;
    let mut index = 0;
    while index < records.len() {
        let record = &records[index];
        index += 1;
        if record["isSidechain"] == true {
            continue;
        }
        if record["isCompactSummary"] == true {
            if parts.last().map(String::as_str) != Some(&format!("*{COMPACTED}*")) {
                parts.push(format!("*{COMPACTED}*"));
            }
            continue;
        }
        if record["type"] == "user" {
            let Some(text) = record_text(&record["message"]) else { continue };
            if let Some(said) = super::peer_message::peer_of(record, &text).as_ref().and_then(super::peer_message::labelled) {
                parts.push("**Another session**".into());
                parts.push(said);
                speaker = Who::User;
                continue;
            }
            let Some(prompt) = prompt_text_of(&text) else { continue };
            let shown = js_trim(&prompt).to_string();
            parts.push("**You**".into());
            parts.push(shown);
            speaker = Who::User;
        } else if record["type"] == "assistant" {
            // Each record is a message of its own, as the reference reads a transcript.
            let mut events: Vec<&Value> = Vec::new();
            let mut cursor = index - 1;
            while cursor < records.len() {
                let next = &records[cursor];
                if next["type"] != "assistant" || cursor != index - 1 {
                    break;
                }
                events.extend(next["message"]["content"].as_array().into_iter().flatten());
                cursor += 1;
            }
            index = cursor;
            let top: Vec<&&Value> = events.iter().filter(|b| matches!(b["type"].as_str(), Some("text" | "tool_use"))).collect();
            let blocks: Vec<String> = if top.is_empty() {
                let content: String = events.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
                if js_trim(&content).is_empty() { vec![] } else { vec![js_trim(&content).to_string()] }
            } else {
                let (mut blocks, mut prose, mut calls) = (Vec::<String>::new(), String::new(), Vec::<String>::new());
                for event in &top {
                    if event["type"] == "text" {
                        if !calls.is_empty() {
                            blocks.push(calls.join("\n"));
                            calls.clear();
                        }
                        prose.push_str(event["text"].as_str().unwrap_or(""));
                    } else {
                        if !js_trim(&prose).is_empty() {
                            blocks.push(js_trim(&prose).to_string());
                        }
                        prose.clear();
                        let arg = short_tool_arg(&event["input"]);
                        let status = match event["id"].as_str().and_then(|id| scan.failed.get(id)) {
                            None => "no result",
                            Some(true) => "error",
                            Some(false) => "ok",
                        };
                        calls.push(format!("- {}{} · {status}", code(&one_line(event["name"].as_str().unwrap_or(""), 80)), if arg.is_empty() { String::new() } else { format!(" {}", code(&arg)) }));
                    }
                }
                if !js_trim(&prose).is_empty() {
                    blocks.push(js_trim(&prose).to_string());
                }
                if !calls.is_empty() {
                    blocks.push(calls.join("\n"));
                }
                blocks
            };
            if blocks.is_empty() {
                continue;
            }
            if speaker != Who::Assistant {
                parts.push("**Claude**".into());
            }
            parts.extend(blocks);
            speaker = Who::Assistant;
        }
    }
    if status == "running" {
        parts.push("*(turn still running when exported)*".into());
    }
    parts.join("\n\n")
}

fn turn_records(session: &Session, scan: &Scan, index: usize) -> std::io::Result<Vec<Value>> {
    let turn = &scan.turns[index];
    records_in(&session.path, turn.start, turn.end)
}

/// `exportFileName`: the title in lower case, every run of what is not a letter or a number (`[^\p{L}\p{N}]+`) one dash, cut at 60
/// UTF-16 units. `Err` when that cut splits a surrogate pair: the name then ends in a lone surrogate, which the reference's
/// `encodeURIComponent` refuses with a URIError, answered as its plain 500.
fn export_file_name(title: &str, id: &str) -> Result<String, TurnError> {
    static GAPS: OnceLock<Regex> = OnceLock::new();
    let slug = re(&GAPS, r"[^\p{L}\p{N}]+").replace_all(&title.to_lowercase(), "-").trim_matches('-').to_string();
    let (mut cut, mut units) = (String::new(), 0);
    for ch in slug.chars() {
        let width = ch.len_utf16();
        if units + width > 60 {
            if units < 60 {
                return Err(TurnError("plain_500", "Could not read the session's turns".into()));
            }
            break;
        }
        units += width;
        cut.push(ch);
    }
    let cut = cut.trim_end_matches('-');
    Ok(if cut.is_empty() { format!("chat-{}.md", &id[..8.min(id.len())]) } else { format!("{cut}.md") })
}

/// The download's `Content-Disposition`: the name with every UTF-16 unit outside printable ASCII as `_`, then `encodeURIComponent` of it.
pub(super) fn content_disposition(title: &str, id: &str) -> Result<HeaderValue, TurnError> {
    let file = export_file_name(title, id)?;
    let ascii: String = file.chars().map(|c| if (' '..='~').contains(&c) { c.to_string() } else { "_".repeat(c.len_utf16()) }).collect();
    let encoded = percent_encoding::utf8_percent_encode(&file, JS_URI_COMPONENT).to_string();
    Ok(HeaderValue::from_str(&format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")).unwrap_or_else(|_| HeaderValue::from_static("attachment")))
}

async fn export(State(s): State<Server>, Path((name, id)): Path<(String, String)>, RawQuery(raw): RawQuery) -> Result<Response, TurnError> {
    if is_codex(raw.as_deref()) {
        return super::turns_codex::export(&s, name, id).await;
    }
    let (session, scanned, _) = prepare(&s, name, id.clone(), raw).await?;
    let all = summaries(&s, &session, &scanned);
    let session_id = session.id.clone();
    let stored = db(s.clone(), move |c| Ok(crate::api::ok(json!(title_of(c, &session_id)?)))).await?.0["data"].as_str().map(str::to_string);
    let title = stored.or_else(|| scanned.turns.first().map(|t| t.prompt.clone())).unwrap_or_default();
    let exported = jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let mut sections = Vec::new();
    for (i, turn) in scanned.turns.iter().enumerate() {
        let records = turn_records(&session, &scanned, i).map_err(|_| invalid("Could not read the session's turns"))?;
        sections.push(turn_markdown(turn, i + 1, all[i]["status"].as_str().unwrap_or("complete"), &records, &scanned));
    }
    let head = [
        format!("# {}", { let t = one_line(&title, 200); if t.is_empty() { format!("Chat {}", session.id) } else { t } }),
        format!("*Claude chat in {} · session {} · {} {} · exported {exported}*", session.project, session.id, sections.len(), if sections.len() == 1 { "turn" } else { "turns" }),
    ]
    .join("\n\n");
    let body = format!("{}\n", std::iter::once(head).chain(sections).collect::<Vec<_>>().join("\n\n---\n\n"));
    let disposition = content_disposition(&title, &session.id)?;
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/markdown; charset=utf-8"));
    headers.insert(header::CONTENT_DISPOSITION, disposition);
    Ok((StatusCode::OK, headers, body).into_response())
}

/// What `encodeURIComponent` leaves alone.
const JS_URI_COMPONENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');

// ---- the window

const MAX_TURNS: usize = 10;
const MAX_MESSAGES: i64 = 400;

pub(super) fn count(raw: Option<&String>, fallback: i64, min: i64) -> Result<i64, TurnError> {
    let Some(text) = raw.filter(|t| !t.is_empty()) else { return Ok(fallback) };
    let n = if js_trim(text).is_empty() { Some(0.0) } else { super::settings_config::js_number(text) }.ok_or_else(|| invalid("Invalid turn count"))?;
    Ok((n.floor() as i64).max(min).min(MAX_TURNS as i64))
}

pub(super) enum Which {
    Around { before: i64, after: i64 },
    After(i64),
    Before(i64),
}

pub(super) fn window_range(counts: &[usize], index: usize, which: &Which) -> (usize, usize) {
    let mut budget = MAX_MESSAGES;
    let mut room = MAX_TURNS as i64;
    let fits = |i: usize, room: i64, budget: i64| room > 0 && counts[i] as i64 <= budget;
    match which {
        Which::Around { before, after } => {
            let (mut from, mut to) = (index, index + 1);
            room -= 1;
            budget -= counts[index] as i64;
            budget = budget.max(0);
            let (mut older, mut newer) = (*before, *after);
            while older > 0 || newer > 0 {
                let mut moved = false;
                if older > 0 && from > 0 && fits(from - 1, room, budget) {
                    from -= 1;
                    room -= 1;
                    budget -= counts[from] as i64;
                    older -= 1;
                    moved = true;
                } else {
                    older = 0;
                }
                if newer > 0 && to < counts.len() && fits(to, room, budget) {
                    room -= 1;
                    budget -= counts[to] as i64;
                    to += 1;
                    newer -= 1;
                    moved = true;
                } else {
                    newer = 0;
                }
                if !moved {
                    break;
                }
            }
            (from, to)
        }
        Which::After(n) => {
            let mut to = index + 1;
            while to < counts.len() && ((to - index - 1) as i64) < *n && (to == index + 1 || fits(to, room, budget)) {
                room -= 1;
                budget -= counts[to] as i64;
                to += 1;
            }
            (index + 1, to)
        }
        Which::Before(n) => {
            let mut from = index;
            while from > 0 && ((index - from) as i64) < *n && (from == index || fits(from - 1, room, budget)) {
                from -= 1;
                room -= 1;
                budget -= counts[from] as i64;
            }
            (from, index)
        }
    }
}

/// Most bytes one turn is read from; a longer turn is read from its start up to this.
pub(crate) const MAX_TURN_READ_BYTES: u64 = 64 * 1024 * 1024;

/// The complete lines of `[from, to)` of an open file: a line the range ends in the middle of is left out.
pub(crate) fn read_lines(file: &mut File, from: u64, to: u64) -> std::io::Result<Vec<String>> {
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(from))?;
    let mut reader = BufReader::new(file.take(to.saturating_sub(from)));
    let mut lines = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
            break;
        }
        line.pop();
        lines.push(String::from_utf8_lossy(&line).into_owned());
    }
    Ok(lines)
}

/// One turn's messages from its lines, each compaction shown as one marker.
pub(crate) fn parse_turn(lines: &[String], summaries: &HashSet<String>, session_dir: Option<&std::path::Path>) -> Vec<Value> {
    let parsed = super::jsonl_parse::parse(
        lines,
        &super::jsonl_parse::Options { before_uuid: None, one_segment: false, session_dir },
    );
    let mut out: Vec<Value> = Vec::new();
    for msg in parsed {
        if msg.compaction.is_none() && !summaries.contains(&msg.id) {
            out.push(msg.to_value());
            continue;
        }
        if out.last().is_some_and(|m| m["content"] == COMPACTED) {
            continue;
        }
        let mut marker = Map::new();
        marker.insert("id".into(), json!(format!("{}:compacted", msg.id)));
        marker.insert("role".into(), json!("system"));
        marker.insert("content".into(), json!(COMPACTED));
        marker.insert("timestamp".into(), msg.timestamp.clone());
        marker.insert("synthetic".into(), json!(true));
        out.push(Value::Object(marker));
    }
    out
}

/// One turn's messages: its byte range, at most `MAX_TURN_READ_BYTES` of it, parsed on its own.
fn read_turn(path: &std::path::Path, from: u64, to: u64, summaries: &HashSet<String>) -> std::io::Result<Vec<Value>> {
    read_turn_capped(path, from, to, summaries, MAX_TURN_READ_BYTES)
}

fn read_turn_capped(path: &std::path::Path, from: u64, to: u64, summaries: &HashSet<String>, cap: u64) -> std::io::Result<Vec<Value>> {
    let mut file = File::open(path)?;
    let session_dir = path.with_extension("");
    Ok(parse_turn(&read_lines(&mut file, from, to.min(from.saturating_add(cap)))?, summaries, Some(&session_dir)))
}

async fn window(State(s): State<Server>, Path((name, id)): Path<(String, String)>, RawQuery(raw): RawQuery) -> Result<Json<Value>, TurnError> {
    let q = super::query_first(raw.as_deref());
    let (turn, after, before) = (q.get("turn"), q.get("afterTurn"), q.get("beforeTurn"));
    if [turn, after, before].iter().filter(|v| v.is_some()).count() != 1 {
        return Err(invalid("Give exactly one of turn, afterTurn or beforeTurn"));
    }
    let checked = |raw: &String| if turn_id_ok(raw) { Ok(raw.clone()) } else { Err(invalid("Invalid turn id")) };
    let (wanted, which) = if let Some(t) = turn {
        (checked(t)?, Which::Around { before: count(q.get("before"), 2, 0)?, after: count(q.get("after"), 3, 0)? })
    } else if let Some(t) = after {
        (checked(t)?, Which::After(count(q.get("count"), 3, 1)?))
    } else {
        (checked(before.unwrap())?, Which::Before(count(q.get("count"), 3, 1)?))
    };
    if is_codex(raw.as_deref()) {
        return super::turns_codex::window(&s, name, id, wanted, which).await;
    }
    let (session, scanned, _) = prepare(&s, name, id, raw).await?;
    let all = summaries(&s, &session, &scanned);
    let Some(index) = scanned.turns.iter().position(|t| t.id == wanted) else {
        return Err(TurnError("not_found", "No such turn in this session".into()));
    };
    let counts: Vec<usize> = scanned.turns.iter().map(|t| t.messages).collect();
    let (from, to) = window_range(&counts, index, &which);
    let spans: Vec<(usize, u64, u64)> = (from..to).map(|i| (i, scanned.turns[i].start, scanned.turns[i].end.unwrap_or(scanned.indexed_to))).collect();
    let path = session.path.clone();
    let summary_ids = scanned.summaries.clone();
    let turn_ids: Vec<String> = scanned.turns.iter().map(|t| t.id.clone()).collect();
    let out = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<Value>> {
        let mut out: Vec<Value> = Vec::new();
        for (index, start, end) in spans {
            for mut message in read_turn(&path, start, end, &summary_ids)? {
                if message["synthetic"] != true {
                    message["turnId"] = json!(turn_ids[index]);
                    message["turnN"] = json!(index + 1);
                }
                out.push(message);
            }
        }
        Ok(out)
    })
    .await
    .map_err(|_| invalid("Could not read the session's turns"))?
    .map_err(|_| invalid("Could not read the session's turns"))?;
    let picked: Vec<Value> = (from..to).map(|i| json!({"turnId": all[i]["turnId"], "n": all[i]["n"], "status": all[i]["status"]})).collect();
    Ok(crate::api::ok(json!({
        "sessionId": session.id,
        "turns": picked,
        "messages": out,
        "hasOlder": from > 0,
        "hasNewer": to < scanned.turns.len(),
        "latestTurnId": scanned.turns.last().map(|t| t.id.clone()),
    })))
}

#[cfg(test)]
mod cached_scan_tests {
    use super::*;
    use std::io::Write;

    fn prompt(n: usize) -> String {
        serde_json::json!({"type": "user", "uuid": format!("c0000000-0000-4000-8000-{n:012}"), "promptId": format!("p0000000-0000-4000-8000-{n:012}"), "timestamp": "2026-11-01T08:00:00.000Z", "message": {"role": "user", "content": format!("question {n}")}}).to_string() + "\n"
    }

    #[test]
    fn an_appended_transcript_is_scanned_on_from_where_it_ended_and_a_rewritten_one_again() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.write_all((prompt(1) + &prompt(2)).as_bytes()).unwrap();
        tmp.flush().unwrap();
        let path = tmp.path().to_path_buf();
        let ids = |p: &std::path::Path| with_cached_scan(p, |s| s.turns.iter().map(|t| t.id.clone()).collect::<Vec<_>>()).unwrap();
        assert_eq!(ids(&path).len(), 2);
        tmp.write_all(prompt(3).as_bytes()).unwrap();
        tmp.flush().unwrap();
        let appended = ids(&path);
        assert_eq!(appended, scan(&path).unwrap().turns.iter().map(|t| t.id.clone()).collect::<Vec<_>>());
        assert_eq!(appended.len(), 3);
        // Rewritten from the start: the cached scan no longer matches what it ended on.
        std::fs::write(&path, prompt(7)).unwrap();
        assert_eq!(ids(&path), vec!["p0000000-0000-4000-8000-000000000007".to_string()]);
    }
}

#[cfg(test)]
mod export_name_tests {
    use super::*;

    #[test]
    fn the_name_counts_utf16_units_keeps_letters_and_numbers_and_refuses_a_split_pair() {
        let id = "c2000000-0000";
        assert_eq!(export_file_name("Hello, World!", id).unwrap(), "hello-world.md");
        assert_eq!(export_file_name(&"a".repeat(70), id).unwrap(), format!("{}.md", "a".repeat(60)));
        assert_eq!(export_file_name(&format!("{}\u{20000}b", "a".repeat(58)), id).unwrap(), format!("{}\u{20000}.md", "a".repeat(58)));
        assert_eq!(export_file_name(&format!("{}\u{20000}", "a".repeat(59)), id).err().map(|e| e.0), Some("plain_500"));
        assert_eq!(export_file_name("\u{0915}\u{093F} \u{0916}", id).unwrap(), "\u{0915}-\u{0916}.md");
        assert_eq!(export_file_name("\u{1F389} !!", id).unwrap(), "chat-c2000000.md");
        assert_eq!(export_file_name(&format!("{} -- y", "x".repeat(59)), id).unwrap(), format!("{}.md", "x".repeat(59)));
    }

    #[test]
    fn the_ascii_fallback_writes_one_underscore_per_utf16_unit() {
        let value = content_disposition("\u{20000}", "c2000000").unwrap();
        assert_eq!(value.to_str().unwrap(), "attachment; filename=\"__.md\"; filename*=UTF-8''%F0%A0%80%80.md");
    }
}
