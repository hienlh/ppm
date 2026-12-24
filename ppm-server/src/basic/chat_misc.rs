//! Chat routes that read or tidy one chat's files: models, prewarm, debug, account, cancel, side question,
//! uploads and the transcript's images.
use super::{not_found, parse_int_prefix};
use crate::api::{assistant_work_dir, bad, chat_project_path, db, ok, Failure, Reply};
use crate::Server;
use axum::{
    body::{Body, Bytes},
    extract::{FromRequest, Path, Request, State},
    http::{header, HeaderMap, StatusCode},
    response::Response,
    routing::{delete, get, post, put},
    Json, Router,
};
use base64::Engine;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    sync::OnceLock,
};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/chat/slash-items/cache", delete(slash_cache))
        .route("/api/project/{name}/chat/providers/{provider}/models", get(models))
        .route("/api/project/{name}/chat/prewarm", post(prewarm))
        .route("/api/project/{name}/chat/sessions/{id}/debug", get(debug))
        .route("/api/project/{name}/chat/sessions/{id}/account", put(account))
        .route("/api/project/{name}/chat/sessions/{id}/cancel", post(cancel))
        .route("/api/project/{name}/chat/sessions/{id}/side-question", post(side_question))
        .route("/api/project/{name}/chat/sessions/{id}/images", get(images))
        .route("/api/project/{name}/chat/sessions/{id}/images/strip", post(strip))
        // The app-wide 128 MiB (Bun.serve's default) applies: a bigger upload is a 413 (`upload_failure`).
        .route("/api/project/{name}/chat/upload", post(upload))
        .route("/api/project/{name}/chat/uploads/{filename}", get(upload_get).delete(upload_delete))
}

async fn project_exists(s: &Server, name: String) -> Result<String, Failure> {
    let home = s.home.clone();
    db(s.clone(), move |c| chat_project_path(c, &home, &name)).await
}

async fn slash_cache(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    // Nothing is cached here: the slash list is read from disk on every request.
    project_exists(&s, name).await?;
    Ok(ok(json!({"invalidated":true})))
}

async fn models(State(s): State<Server>, Path((name, provider)): Path<(String, String)>) -> Reply {
    project_exists(&s, name).await?;
    let known = crate::chat::prepare::available();
    if !known.as_array().is_some_and(|rows| rows.iter().any(|r| r["id"] == provider.as_str())) {
        return Err(not_found(format!("Provider \"{provider}\" not found")));
    }
    if provider == "claude" {
        return Ok(ok(json!(crate::chat::claude_models::list(&s.home))));
    }
    if provider == "cursor" {
        return Ok(ok(json!(crate::cursor::list_models().await)));
    }
    if provider == "antigravity" {
        return Ok(ok(json!(crate::antigravity::models::fetch_models_live(&s, None).await)));
    }
    Ok(ok(json!([])))
}

/// A new-chat tab is open here: start the Claude CLI its first message will run on (`chat::claude_spare::prewarm`).
/// Answered at once; a request nothing can be started for (another provider, a small host, no claimed account) starts
/// nothing. The body is read leniently, as TS does.
async fn prewarm(State(s): State<Server>, Path(name): Path<String>, body: Bytes) -> Result<(StatusCode, Json<Value>), Failure> {
    let path = project_exists(&s, name.clone()).await?;
    let body: Value = serde_json::from_slice(&body).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
    // provider-lint: allow(TS chat.service.ts:261 prewarm: only the Claude provider defines prewarm(), so a spare starts for it alone)
    if body["providerId"].as_str().is_none_or(|p| p == "claude") {
        tokio::spawn(crate::chat::claude_spare::prewarm(s, name, PathBuf::from(path), body));
    }
    Ok((StatusCode::ACCEPTED, ok(json!({"accepted":true}))))
}

// ---- finding a chat

struct Known {
    project: String,
    project_path: String,
    /// The provider the chat runs on (`basic::sessions::row_provider`; an Assistant-only row says it itself).
    provider: &'static str,
    thread: Option<String>,
}

impl Known {
    /// Whether the transcript is a Codex rollout. TS `resolveSessionJsonlPath` splits on exactly this: Codex's rollout, else a Claude JSONL.
    fn is_codex(&self) -> bool {
        // provider-lint: allow(TS chat.ts:~700 resolveSessionJsonlPath: `providerId === "codex"` picks the rollout, every other provider reads the Claude folder)
        self.provider == "codex"
    }
}

/// The chat as PPM stores it: its project, that project's folder, whether Codex runs it, and its thread id.
fn known(c: &Connection, home: &std::path::Path, id: &str) -> rusqlite::Result<Option<Known>> {
    let assistant_path = assistant_work_dir(home).to_string_lossy().into_owned();
    if let Some(found) = c
        .query_row(
            "SELECT coalesce(s.project,CASE WHEN s.id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END), coalesce(p.path,?2), s.id, x.thread_id
             FROM chat_sessions s LEFT JOIN projects p ON p.name=s.project LEFT JOIN codex_sessions x ON x.id=s.id
             WHERE s.id=?1 OR x.thread_id=?1 LIMIT 1",
            rusqlite::params![id, assistant_path],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)),
        )
        .optional()?
    {
        let (project, project_path, row, thread) = found;
        return Ok(Some(Known { project, project_path, provider: crate::basic::sessions::row_provider(c, &row), thread }));
    }
    c.query_row(
        "SELECT '__assistant__', ?2, provider, NULL FROM assistant_sessions WHERE id=?1 LIMIT 1",
        rusqlite::params![id, assistant_path],
        |r| Ok(Known { project: r.get(0)?, project_path: r.get(1)?, provider: crate::basic::sessions::provider_named(&r.get::<_, String>(2)?), thread: r.get(3)? }),
    )
    .optional()
}

/// The provider chat `id` (its row id or a Codex thread id) runs on: `row_provider` for a chat row, which tells Antigravity
/// and Cursor chats apart from Claude's as `Known.codex` cannot, else what an Assistant-only row records. `known` now carries
/// the same provider, so only the tests still ask this directly.
#[cfg(test)]
fn provider_of(c: &Connection, id: &str) -> rusqlite::Result<&'static str> {
    let row: Option<String> = c
        .query_row("SELECT s.id FROM chat_sessions s LEFT JOIN codex_sessions x ON x.id=s.id WHERE s.id=?1 OR x.thread_id=?1 LIMIT 1", [id], |r| r.get(0))
        .optional()?;
    if let Some(row) = row {
        return Ok(crate::basic::sessions::row_provider(c, &row));
    }
    let own: Option<bool> = c.query_row("SELECT provider='codex' FROM assistant_sessions WHERE id=?1", [id], |r| r.get(0)).optional()?;
    Ok(if own == Some(true) { "codex" } else { "claude" })
}

fn claude_root() -> Option<PathBuf> {
    // `HOME`, else `USERPROFILE` (Windows has no `HOME`).
    crate::platform::claude_config_dir().map(|d| d.join("projects"))
}

pub(crate) struct Transcript {
    pub(crate) file: Option<PathBuf>,
    dir: String,
    pub(crate) exists: bool,
}

/// `resolveSessionJsonlPath`: the folder named by the stored project path, else any project folder holding `<id>.jsonl`.
fn locate(stored: &str, id: &str) -> Transcript {
    let Some(root) = claude_root() else { return Transcript { file: None, dir: String::new(), exists: false } };
    let encoded: String = stored.chars().map(|c| if matches!(c, '/' | '\\' | ':') { '-' } else { c }).collect();
    let mut dir = if encoded.is_empty() { String::new() } else { root.join(&encoded).to_string_lossy().into_owned() };
    let mut file = if dir.is_empty() { None } else { Some(PathBuf::from(&dir).join(format!("{id}.jsonl"))) };
    let mut exists = file.as_ref().is_some_and(|f| f.exists());
    if !exists {
        if let Ok(rd) = std::fs::read_dir(&root) {
            let mut names: Vec<_> = rd.filter_map(|e| e.ok()).collect();
            names.sort_by_key(|e| e.file_name());
            for e in names {
                let candidate = e.path().join(format!("{id}.jsonl"));
                if candidate.exists() {
                    dir = e.path().to_string_lossy().into_owned();
                    file = Some(candidate);
                    exists = true;
                    break;
                }
            }
        }
    }
    Transcript { file, dir, exists }
}

/// The transcript of a chat by its id, Claude's by folder and Codex's by rollout.
pub(crate) fn transcript_of(c: &Connection, home: &std::path::Path, id: &str) -> rusqlite::Result<(Transcript, String, &'static str)> {
    let k = known(c, home, id)?;
    // TS `getSessionProvider(id) ?? "claude"`, which the debug panel shows.
    let provider = k.as_ref().map_or("claude", |k| k.provider);
    let stored = k.as_ref().map(|k| k.project_path.clone()).unwrap_or_default();
    if k.as_ref().is_some_and(Known::is_codex) {
        let thread = k.as_ref().and_then(|k| k.thread.clone()).unwrap_or_else(|| id.to_owned());
        let found = crate::chat::rollout::find(&thread).or_else(|| crate::chat::rollout::find(id));
        let dir = found.as_ref().and_then(|f| f.parent()).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        return Ok((Transcript { exists: found.is_some(), file: found, dir }, stored, provider));
    }
    Ok((locate(&stored, id), stored, provider))
}

async fn debug(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Reply {
    let session = id.clone();
    let home = s.home.clone();
    let (t, stored, provider) = db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        Ok(transcript_of(c, &home, &id)?)
    })
    .await?;
    let (mut size, mut lines) = (Value::Null, Value::Null);
    if let (true, Some(file)) = (t.exists, t.file.as_ref()) {
        if let Ok(meta) = std::fs::metadata(file) {
            size = json!(meta.len());
            if meta.len() <= 64 * 1024 * 1024 {
                if let Ok(bytes) = std::fs::read(file) {
                    let mut n = bytes.iter().filter(|b| **b == b'\n').count();
                    if bytes.last().is_some_and(|b| *b != b'\n') {
                        n += 1;
                    }
                    lines = json!(n);
                }
            }
        }
    }
    let path = if t.exists { t.file.as_ref().map(|f| json!(f.to_string_lossy())).unwrap_or(Value::Null) } else { Value::Null };
    Ok(ok(json!({
        "ppmSessionId": session, "sdkSessionId": session, "providerId": provider, "sessionId": session,
        "jsonlPath": path, "jsonlDir": t.dir, "projectPath": stored, "jsonlSizeBytes": size, "jsonlLines": lines,
    })))
}

/// What `c.req.json().catch(() => ({}))` gives: the parsed body, or an empty object when it does not parse.
fn lenient(body: &Bytes) -> Value {
    serde_json::from_slice(body).unwrap_or_else(|_| json!({}))
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(t) => !t.is_empty(),
        _ => true,
    }
}

/// Why a manual switch of chat `id` onto `record` is refused for its usage caps, if it is. A Fable chat's turns also
/// count the account's Fable weekly cap, so the switch counts it too.
fn switch_cap_refusal(c: &Connection, provider: &str, id: &str, record: &Value) -> rusqlite::Result<Option<Failure>> {
    use crate::accounts::usage_caps as caps;
    let model = crate::chat::session_picks::stored(c, id)?.0;
    let now = chrono::Utc::now().timestamp_millis();
    let (block, label) = if provider == "antigravity" {
        // Antigravity's caps are per quota group: the one the chat's model draws on.
        let group = caps::agy_group_of_model(model.as_deref()).unwrap_or(caps::AGY_GEMINI);
        (caps::agy_block_for(c, record, model.as_deref(), now), format!("{} ({})", caps::label_of(record), caps::agy_group_label(group)))
    } else {
        (caps::block_for(c, provider, record, now, provider == "claude" && caps::is_fable_model(model.as_deref())), caps::label_of(record))
    };
    let Some(b) = block else { return Ok(None) };
    let why = if b.early {
        format!("{label} is close to its {}% {} cap and likely to reach it before the next usage reading", b.cap, b.window.label())
    } else {
        format!("{label} is at its {}% {} cap", b.cap, b.window.label())
    };
    Ok(Some(Failure(caps::REFUSAL_STATUS, why)))
}

async fn account(State(s): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Reply {
    let body = lenient(&body);
    if body.is_null() {
        return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "null is not an object (evaluating 'body.accountId')".into()));
    }
    let home = s.home.clone();
    db(s, move |c| {
        let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let c=&tx;
        let path=chat_project_path(c, &home, &name)?;
        let target=known(c,&home,&id)?.ok_or_else(||not_found("Session not found"))?;
        if target.project_path!=path { return Err(bad("Session belongs to a different project")); }
        if !truthy(&body["accountId"]) {
            return Err(bad("accountId is required"));
        }
        // TS: `getSessionProvider(id) ?? "claude"`.
        let provider=known(c,&home,&id)?.map_or("claude",|k|k.provider);
        let account_id=body["accountId"].as_str().unwrap_or_default();
        if let Some(expected)=body.get("expectedAccountId") {
            let current=crate::accounts::session_status::read(c,&id,provider)?;
            if &current["account"]["id"]!=expected { return Err(bad("The chat's account changed while approval waited")); }
        }
        // A switch onto an account at its own usage cap is refused: the chat's next turn would only move it away again.
        let record=if provider=="antigravity" {crate::antigravity::get_account(c,account_id)?} else {crate::accounts::store::account(c,provider,account_id)?};
        if let Some(record)=record {
            if record["reauthRequired"]==true { return Err(bad("That account needs to sign in again.")); }
            if provider=="codex" && crate::accounts::codex_credit_hold::active(&record,chrono::Utc::now().timestamp()) { // provider-lint: allow(credit depletion metadata is Codex-specific; other providers still receive the common cap check)
                return Err(bad("That account is held because its credits are depleted."));
            }
            if let Some(refusal)=switch_cap_refusal(c,provider,&id,&record)? {
                return Err(refusal);
            }
        }
        crate::accounts::bind(c,&id,provider,account_id)?;
        tx.commit()?;
        Ok(crate::api::ok(json!({"accountId":body["accountId"]})))
    })
    .await
}

async fn cancel(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Reply {
    let chats = s.chats.clone();
    let events = s.clone();
    let _ = events;
    let home = s.home.clone();
    let row = db(s, move |c| {
        let path = chat_project_path(c, &home, &name)?;
        let k = known(c, &home, &id)?.ok_or_else(|| not_found("Session not found"))?;
        if k.project_path != path {
            return Err(bad("Session belongs to a different project"));
        }
        Ok((k.project, id))
    })
    .await?;
    chats.cancel_by(&row.0, &row.1, "extension").map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(ok(json!({"cancelled":true})))
}

async fn side_question(State(s): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Reply {
    let body = lenient(&body);
    let question = body.get("question").and_then(Value::as_str).map(|q| q.trim().to_owned()).unwrap_or_default();
    if question.is_empty() || question.encode_utf16().count() > 8_000 {
        return Err(bad("question must be 1\u{2013}8000 characters"));
    }
    let home = s.home.clone();
    let chats = s.chats.clone();
    let (project, session) = (name.clone(), id.clone());
    let codex = db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        Ok(known(c, &home, &id)?.is_some_and(|k| k.is_codex()))
    })
    .await?;
    if codex {
        return Err(bad("Side questions (/btw) need a Claude chat"));
    }
    // Answered by the chat's live Claude process, mid-turn or between turns, and never added to the chat.
    let Some(control) = chats.claude_controller(&project, &session) else {
        return Err(Failure(StatusCode::CONFLICT, "This chat's Claude process is not running. Send a message first, then ask with /btw.".into()));
    };
    match crate::chat::claude_live::ask_side_question(&control, &question).await {
        Ok(response) => Ok(ok(json!({"response": response}))),
        Err(message) => Err(Failure(StatusCode::BAD_GATEWAY, if message.is_empty() { "Claude did not answer".into() } else { message })),
    }
}

// ---- images in a transcript

const IMAGE_LIMIT: u32 = 2000;

#[derive(Default, Clone)]
pub(crate) struct Audit {
    total: u64,
    oversized: u64,
    bytes: u64,
    oversized_bytes: u64,
    largest: u32,
    attachments: u64,
    oversized_attachments: u64,
}

impl Audit {
    fn json(&self) -> Value {
        json!({"total":self.total,"oversized":self.oversized,"bytes":self.bytes,"oversizedBytes":self.oversized_bytes,"largestSide":self.largest,"attachments":self.attachments,"oversizedAttachments":self.oversized_attachments,"limit":IMAGE_LIMIT})
    }
}

/// Node's lenient `Buffer.from(text, "base64")`: either alphabet, blanks ignored, stops at the first `=`.
fn base64_lenient(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for ch in text.chars() {
        let v = match ch {
            'A'..='Z' => ch as u32 - 'A' as u32,
            'a'..='z' => ch as u32 - 'a' as u32 + 26,
            '0'..='9' => ch as u32 - '0' as u32 + 52,
            '+' | '-' => 62,
            '/' | '_' => 63,
            '=' => break,
            _ => continue,
        };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

pub(crate) fn dimensions(b: &[u8]) -> Option<(u32, u32)> {
    let be32 = |o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let le16 = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as u32;
    let be16 = |o: usize| u16::from_be_bytes([b[o], b[o + 1]]) as u32;
    let le24 = |o: usize| b[o] as u32 | (b[o + 1] as u32) << 8 | (b[o + 2] as u32) << 16;
    if b.len() >= 24 && b[..4] == [0x89, 0x50, 0x4e, 0x47] {
        return Some((be32(16), be32(20)));
    }
    if b.len() >= 10 && &b[..3] == b"GIF" {
        return Some((le16(6), le16(8)));
    }
    if b.len() >= 30 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        match &b[12..16] {
            b"VP8X" => return Some((le24(24) + 1, le24(27) + 1)),
            b"VP8 " => return Some((le16(26) & 0x3fff, le16(28) & 0x3fff)),
            b"VP8L" => {
                let bits = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
                return Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1));
            }
            _ => {}
        }
    }
    if b.len() >= 4 && b[0] == 0xff && b[1] == 0xd8 {
        let mut o = 2usize;
        while o + 9 <= b.len() {
            if b[o] != 0xff {
                o += 1;
                continue;
            }
            let m = b[o + 1];
            if (0xc0..=0xcf).contains(&m) && ![0xc4, 0xc8, 0xcc].contains(&m) {
                return Some((be16(o + 7), be16(o + 5)));
            }
            let len = be16(o + 2) as usize;
            if len < 2 {
                return None;
            }
            o += 2 + len;
        }
    }
    None
}

fn longest_side(data: &str) -> u32 {
    if data.is_empty() {
        return 0;
    }
    let head: String = data.chars().take(4096).collect();
    let n = head.chars().count();
    let whole: String = head.chars().take(n - n % 4).collect();
    dimensions(&base64_lenient(&whole)).map(|(w, h)| w.max(h)).unwrap_or(0)
}

fn base64_len(data: &str) -> u64 {
    let n = data.encode_utf16().count() as u64;
    let padding = if data.ends_with("==") { 2 } else if data.ends_with('=') { 1 } else { 0 };
    (n * 3 / 4).saturating_sub(padding)
}

fn placeholder(bytes: u64) -> String {
    if bytes == 0 {
        return "[image]".into();
    }
    if bytes >= 1024 * 1024 {
        format!("[image \u{b7} {:.1}MB]", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("[image \u{b7} {}KB]", (bytes as f64 / 1024.0).round() as u64)
    } else {
        format!("[image \u{b7} {bytes}B]")
    }
}

fn is_image(v: &Value) -> bool {
    v["type"] == "image"
}

/// An image offered to `visit`, which may answer with the block that replaces it.
fn visit_images(node: &mut Value, visit: &mut dyn FnMut(&Value) -> Option<Value>) {
    match node {
        Value::Array(items) => {
            for item in items.iter_mut() {
                if is_image(item) {
                    if let Some(next) = visit(item) {
                        *item = next;
                    }
                } else {
                    visit_images(item, visit);
                }
            }
        }
        Value::Object(map) => {
            for value in map.values_mut() {
                visit_images(value, visit);
            }
        }
        _ => {}
    }
}

/// Images in a record's `message.content`: those inside a tool result, then the user's own attachments.
fn visit_record(record: &mut Value, visit: &mut dyn FnMut(&Value, bool) -> Option<Value>) {
    let Some(content) = record.get_mut("message").and_then(|m| m.get_mut("content")).and_then(Value::as_array_mut) else { return };
    for block in content.iter_mut() {
        if block["type"] == "tool_result" {
            if let Some(inner) = block.get_mut("content") {
                visit_images(inner, &mut |img| visit(img, false));
            }
        } else if is_image(block) {
            if let Some(next) = visit(block, true) {
                *block = next;
            }
        }
    }
}

fn image_data(image: &Value) -> &str {
    image["source"]["data"].as_str().unwrap_or("")
}

fn audit_line(audit: &mut Audit, line: &str) {
    if line.is_empty() {
        return;
    }
    let Ok(mut record) = serde_json::from_str::<Value>(line) else { return };
    visit_record(&mut record, &mut |image, attachment| {
        let data = image_data(image);
        let bytes = base64_len(data);
        let side = longest_side(data);
        audit.total += 1;
        audit.bytes += bytes;
        if attachment {
            audit.attachments += 1;
        }
        audit.largest = audit.largest.max(side);
        if side >= IMAGE_LIMIT {
            audit.oversized += 1;
            audit.oversized_bytes += bytes;
            if attachment {
                audit.oversized_attachments += 1;
            }
        }
        None
    });
}

/// The record with its in-scope images replaced by their placeholder, and how much that freed.
fn strip_line(line: &str, all: bool, attachments: bool) -> (Option<String>, u64, u64) {
    if line.is_empty() {
        return (None, 0, 0);
    }
    let Ok(mut record) = serde_json::from_str::<Value>(line) else { return (None, 0, 0) };
    let (mut removed, mut freed) = (0u64, 0u64);
    visit_record(&mut record, &mut |image, attachment| {
        if attachment && !attachments {
            return None;
        }
        let data = image_data(image);
        if !all && longest_side(data) < IMAGE_LIMIT {
            return None;
        }
        let bytes = base64_len(data);
        removed += 1;
        freed += bytes;
        Some(json!({"type":"text","text":placeholder(bytes)}))
    });
    if removed == 0 {
        return (None, 0, 0);
    }
    (serde_json::to_string(&record).ok(), removed, freed)
}

/// Walks a file one record at a time, with whether each ended in a newline.
fn for_each_line(path: &std::path::Path, mut f: impl FnMut(&[u8], bool) -> std::io::Result<()>) -> std::io::Result<()> {
    let mut reader = BufReader::new(std::fs::File::open(path)?);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            return Ok(());
        }
        let terminated = buf.last() == Some(&b'\n');
        if terminated {
            buf.pop();
        }
        f(&buf, terminated)?;
    }
}

const SESSION_ID_RULE: &str = "Invalid session id";

fn valid_session_id(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The conversation file an image route works on, or the refusal it answers with.
async fn conversation(s: &Server, name: String, id: String) -> Result<PathBuf, Failure> {
    let id2 = id.clone();
    let home = s.home.clone();
    let (t, _, _) = db(s.clone(), move |c| {
        chat_project_path(c, &home, &name)?;
        if !valid_session_id(&id2) {
            return Err(bad(SESSION_ID_RULE));
        }
        Ok(transcript_of(c, &home, &id2)?)
    })
    .await?;
    match (t.exists, t.file) {
        (true, Some(file)) => Ok(file),
        _ => Err(not_found("Transcript not found for this session")),
    }
}

async fn images(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Reply {
    let file = conversation(&s, name, id).await?;
    let audit = tokio::task::spawn_blocking(move || {
        let mut audit = Audit::default();
        for_each_line(&file, |line, _| {
            audit_line(&mut audit, &String::from_utf8_lossy(line));
            Ok(())
        })
        .map(|_| audit)
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(ok(audit.json()))
}

async fn strip(State(s): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Reply {
    let body = lenient(&body);
    let all = body["mode"] == "all";
    let attachments = body["includeAttachments"] == true;
    let running = s.chats.running(None).iter().any(|r| r["sessionId"] == id.as_str());
    if running {
        return Err(Failure(StatusCode::CONFLICT, "Session is running \u{2014} wait for the turn to finish".into()));
    }
    let file = conversation(&s, name, id).await?;
    let result = tokio::task::spawn_blocking(move || strip_file(&file, all, attachments))
        .await
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(ok(json!({"removed":result.0,"bytesFreed":result.1,"remaining":result.2.json()})))
}

/// Rewrites a transcript with its images replaced, in the same inode, and says nothing changed when nothing did.
pub(crate) fn strip_file(path: &std::path::Path, all: bool, attachments: bool) -> std::io::Result<(u64, u64, Audit)> {
    let tmp = path.with_extension(format!("jsonl.strip-{}", std::process::id()));
    let before = std::fs::metadata(path)?;
    let (mut removed, mut freed) = (0u64, 0u64);
    let mut remaining = Audit::default();
    let mut out = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    let walked = for_each_line(path, |line, terminated| {
        let text = String::from_utf8_lossy(line);
        let (changed, r, f) = strip_line(&text, all, attachments);
        removed += r;
        freed += f;
        match changed {
            Some(next) => {
                audit_line(&mut remaining, &next);
                out.write_all(next.as_bytes())?;
            }
            None => {
                audit_line(&mut remaining, &text);
                out.write_all(line)?;
            }
        }
        if terminated {
            out.write_all(b"\n")?;
        }
        Ok(())
    });
    let finish = (|| -> std::io::Result<()> {
        walked?;
        out.flush()?;
        drop(out);
        if removed == 0 {
            return Ok(());
        }
        let size = std::fs::metadata(&tmp)?.len();
        if size == 0 && before.len() > 0 {
            return Err(std::io::Error::other("Refusing to replace transcript with an empty rewrite"));
        }
        let after = std::fs::metadata(path)?;
        if after.len() != before.len() || after.modified()? != before.modified()? {
            return Err(std::io::Error::other(
                "Transcript changed while it was being rewritten \u{2014} the session is still running. Nothing was modified; stop the session and try again.",
            ));
        }
        let mut from = std::fs::File::open(&tmp)?;
        let mut to = std::fs::OpenOptions::new().write(true).truncate(true).open(path)?;
        std::io::copy(&mut from, &mut to)?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&tmp);
    finish?;
    Ok((removed, freed, remaining))
}

// ---- uploads

static RECEIPT_KEY: OnceLock<hmac::Key> = OnceLock::new();
/// How long a voice upload receipt stays good after the upload (`VOICE_RECEIPT_TTL_MS`, 6 hours).
const VOICE_RECEIPT_TTL_MS: u64 = 6 * 60 * 60 * 1000;
const VOICE_RECEIPT_FUTURE_SKEW_MS: u64 = 60_000;

fn receipt_key() -> &'static hmac::Key {
    RECEIPT_KEY.get_or_init(|| {
        let mut k = [0u8; 32];
        SystemRandom::new().fill(&mut k).expect("the system has random bytes");
        hmac::Key::new(hmac::HMAC_SHA256, &k)
    })
}

fn sign_voice_receipt(path: &str, issued_at: u64) -> String {
    let tag = hmac::sign(receipt_key(), format!("ppm-voice-upload-v1\n{path}\n{issued_at}").as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(tag.as_ref())
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// The receipt for a recording just stored at `path`: `<issued ms>.<hmac>`, good only for this run of the server.
pub(crate) fn mint_voice_upload_receipt(path: &str) -> String {
    mint_voice_upload_receipt_at(path, now_epoch_ms())
}

pub(crate) fn mint_voice_upload_receipt_at(path: &str, now_ms: u64) -> String {
    format!("{now_ms}.{}", sign_voice_receipt(path, now_ms))
}

/// Whether `receipt` was handed out for this very path by this run of PPM, and is still good.
pub(crate) fn verify_voice_upload_receipt(path: &str, receipt: Option<&str>) -> bool {
    verify_voice_upload_receipt_at(path, receipt, now_epoch_ms())
}

pub(crate) fn verify_voice_upload_receipt_at(path: &str, receipt: Option<&str>, now_ms: u64) -> bool {
    let Some(receipt) = receipt else { return false };
    let Some((ts_str, sig)) = receipt.split_once('.') else { return false };
    if ts_str.is_empty()
        || ts_str.len() > 15
        || !ts_str.bytes().all(|b| b.is_ascii_digit())
        || sig.len() != 43
        || !sig.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return false;
    }
    let Ok(issued_at) = ts_str.parse::<u64>() else { return false };
    // A receipt from the future (>60s skew) is as forged as one with the wrong signature.
    if issued_at > now_ms.saturating_add(VOICE_RECEIPT_FUTURE_SKEW_MS)
        || now_ms.saturating_sub(issued_at) > VOICE_RECEIPT_TTL_MS
    {
        return false;
    }
    let Ok(tag) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(sig) else { return false };
    hmac::verify(receipt_key(), format!("ppm-voice-upload-v1\n{path}\n{issued_at}").as_bytes(), &tag).is_ok()
}

/// A body over the route's limit is a 413, as Bun.serve answers; any other failure to read it stays a 500.
fn upload_failure(status: StatusCode, message: String) -> Failure {
    let status = if status == StatusCode::PAYLOAD_TOO_LARGE { status } else { StatusCode::INTERNAL_SERVER_ERROR };
    Failure(status, message)
}

async fn upload(State(s): State<Server>, Path(name): Path<String>, req: Request) -> Result<(StatusCode, Json<Value>), Failure> {
    project_exists(&s, name).await?;
    let kind = req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    let mut entries: Vec<Option<(String, Vec<u8>)>> = Vec::new();
    if kind.starts_with("multipart/form-data") {
        let mut form = axum::extract::Multipart::from_request(req, &())
            .await
            .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        while let Some(mut field) = form.next_field().await.map_err(|e| upload_failure(e.status(), e.to_string()))? {
            if field.name() != Some("files") {
                continue;
            }
            let file_name = field.file_name().map(str::to_owned);
                        let mut data = Vec::new();
            while let Some(chunk) = field.chunk().await.map_err(|e| upload_failure(e.status(), e.to_string()))? {
                data.extend_from_slice(&chunk);
            }
            entries.push(file_name.map(|n| (n, data)));
        }
    } else if kind.starts_with("application/x-www-form-urlencoded") {
        let body = Bytes::from_request(req, &()).await.map_err(|e| upload_failure(e.status(), e.body_text()))?;
        for (key, _) in url::form_urlencoded::parse(&body) {
            if key == "files" {
                entries.push(None);
            }
        }
    }
    if entries.is_empty() {
        return Err(bad("No files provided"));
    }
    let dir = s.home.join("uploads");
    std::fs::create_dir_all(&dir).map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut results = Vec::new();
    for (original, data) in entries.into_iter().flatten() {
        let id = &uuid::Uuid::new_v4().to_string()[..8];
        let safe: String = original.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
        let dest = dir.join(format!("{id}-{safe}"));
        std::fs::write(&dest, &data).map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let shown = dest.to_string_lossy().into_owned();
        // The type is the name's own, whatever the part said; a name Bun does not know has none.
        let mut row = json!({"name":original,"path":shown,"type":mime_lookup(&original).unwrap_or_default(),"size":data.len()});
        if safe.starts_with("voice-") && crate::assistant::card_actions::is_stored_voice_path(&shown) {
            row["voiceReceipt"] = json!(mint_voice_upload_receipt(&shown));
        }
        results.push(row);
    }
    Ok((StatusCode::CREATED, ok(json!(results))))
}

fn bad_filename(name: &str) -> bool {
    name.is_empty() || name.contains('/') || name.contains("..")
}

/// The stored upload: the durable folder first, then the temporary folder older builds wrote to.
fn upload_path(s: &Server, filename: &str) -> Option<PathBuf> {
    let current = s.home.join("uploads").join(filename);
    if current.exists() {
        return Some(current);
    }
    let legacy = std::env::temp_dir().join("ppm-uploads").join(filename);
    legacy.exists().then_some(legacy)
}

async fn upload_delete(State(s): State<Server>, Path((name, filename)): Path<(String, String)>) -> Reply {
    project_exists(&s, name).await?;
    if bad_filename(&filename) {
        return Err(bad("Invalid filename"));
    }
    if let Some(path) = upload_path(&s, &filename) {
        let _ = std::fs::remove_file(path);
    }
    Ok(ok(json!({"deleted":true})))
}

async fn upload_get(State(s): State<Server>, Path((name, filename)): Path<(String, String)>, headers: HeaderMap) -> Result<Response, Failure> {
    project_exists(&s, name).await?;
    if bad_filename(&filename) {
        return Err(bad("Invalid filename"));
    }
    let path = upload_path(&s, &filename).ok_or_else(|| not_found("Not found"))?;
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let etag = format!("\"{filename}-{size}\"");
    if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(etag.as_str()) {
        return Ok(Response::builder().status(StatusCode::NOT_MODIFIED).header(header::ETAG, etag).header(header::CONTENT_LENGTH, "0").body(Body::empty()).unwrap_or_default());
    }
    let bytes = std::fs::read(&path).map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, mime_of(&filename))
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .header(header::ETAG, etag)
        .body(Body::from(bytes))
        .unwrap_or_default())
}

/// `Bun.file(path).type` for a name, None when its extension is unknown to Bun (it is case-sensitive).
fn mime_lookup(filename: &str) -> Option<String> {
    let ext = filename.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    if ext.is_empty() || ext != ext.to_ascii_lowercase() {
        return None;
    }
    let essence = match ext {
        "md" => "text/markdown",
        "csv" => "text/csv",
        "wav" => "audio/x-wav",
        "xml" => "application/xml",
        "js" | "mjs" | "ts" | "tsx" => "text/javascript",
        "yaml" | "yml" => "text/yaml",
        "bmp" => "image/x-ms-bmp",
        "flac" => "audio/x-flac",
        "m4a" => "audio/x-m4a",
        "woff" => "font/woff",
        "rtf" => "text/rtf",
        "py" => return None,
        "rs" => "application/rls-services+xml",
        "toml" => "application/toml",
        "map" => "application/json",
        _ => match mime_guess::from_ext(ext).first() {
            Some(m) => return Some(with_charset(m.essence_str())),
            None => return None,
        },
    };
    Some(with_charset(essence))
}

fn with_charset(essence: &str) -> String {
    if matches!(essence, "text/plain" | "text/html" | "text/css" | "text/javascript" | "application/json") {
        format!("{essence};charset=utf-8")
    } else {
        essence.to_owned()
    }
}

fn mime_of(filename: &str) -> String {
    mime_lookup(filename).unwrap_or_else(|| "application/octet-stream".into())
}

#[allow(unused)]
fn _keep(_: &dyn Read) {
    let _ = parse_int_prefix;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn account_switch_checks_scope_cap_and_atomic_expected_binding() {
        let dir=tempfile::tempdir().unwrap();
        let server=crate::test_server(dir.path());
        let sid={
            let db=server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0),('other',?2,1)",rusqlite::params![dir.path().join("demo").to_string_lossy(),dir.path().join("other").to_string_lossy()]).unwrap();
            crate::chat::sessions::insert_session(&db,"demo","test",false).unwrap().0
        };
        for id in ["a","b","c"] { crate::accounts::seed_claude_account(&server,id,&format!("sk-ant-oat-test-{id}")); }
        let call=|project:&str,body:Value|account(State(server.clone()),Path((project.to_owned(),sid.clone())),Bytes::from(body.to_string()));
        assert!(call("other",json!({"accountId":"a"})).await.is_err());
        let _=call("demo",json!({"accountId":"a","expectedAccountId":null})).await.unwrap();
        assert!(call("demo",json!({"accountId":"b","expectedAccountId":null})).await.is_err());
        let (first,second)=tokio::join!(call("demo",json!({"accountId":"b","expectedAccountId":"a"})),call("demo",json!({"accountId":"c","expectedAccountId":"a"})));
        assert_ne!(first.is_ok(),second.is_ok(),"exactly one concurrent compare-and-set wins");
        crate::accounts::seed_claude_usage(&server,"a",0.1,0.95);
        {
            let db=server._db_anchor.lock().unwrap();
            let mut a=crate::accounts::store::account(&db,"claude","a").unwrap().unwrap();a["usageCaps"]=json!({"weekly":95});
            crate::accounts::store::update(&db,"claude",&a).unwrap();
        }
        assert!(call("demo",json!({"accountId":"a"})).await.unwrap_err().1.contains("95%"));
        assert!(call("demo",json!({"accountId":"absent"})).await.is_err());
    }

    /// An Antigravity chat is switched as Antigravity: its account is looked up among Antigravity's and bound there, so
    /// the switch checks that account's group caps (before, every chat that was not Codex's was taken for Claude's).
    #[tokio::test]
    async fn an_antigravity_chat_is_switched_onto_an_antigravity_account() {
        let dir=tempfile::tempdir().unwrap();
        let server=crate::test_server(dir.path());
        let sid={
            let db=server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",[dir.path().join("demo").to_string_lossy()]).unwrap();
            let sid=crate::chat::sessions::insert_session(&db,"demo","test",false).unwrap().0;
            db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES(?1,'acp-1')",[&sid]).unwrap();
            db.execute("INSERT INTO antigravity_accounts(id,label,home,status) VALUES('g1','Lan','/h','active')",[]).unwrap();
            assert_eq!(provider_of(&db,&sid).unwrap(),"antigravity");
            assert_eq!(provider_of(&db,"no-such-chat").unwrap(),"claude");
            sid
        };
        account(State(server.clone()),Path(("demo".to_owned(),sid.clone())),Bytes::from(json!({"accountId":"g1"}).to_string())).await.unwrap();
        let db=server._db_anchor.lock().unwrap();
        let bound:String=db.query_row("SELECT account FROM managed_session_accounts WHERE session=?1 AND provider='antigravity'",[&sid],|r|r.get(0)).unwrap();
        assert_eq!(bound,"g1");
    }

    /// A manual switch counts the Fable cap only for a chat on a Fable model: such a chat could otherwise be moved onto an
    /// account its next turn would leave at once.
    #[tokio::test]
    async fn a_fable_chat_is_not_switched_onto_an_account_at_its_fable_cap() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        crate::accounts::seed_claude_account(&server, "a2", "sk-ant-oat-a2");
        let db = server._db_anchor.lock().unwrap();
        let usage = json!({"session":{"utilization":0.1},"weekly":{"utilization":0.3},"weeklyScoped":[{"label":"Fable","utilization":0.95}]});
        db.execute("INSERT INTO managed_usage(account_id,usage) VALUES(?,?)", rusqlite::params!["a2", usage.to_string()]).unwrap();
        let mut record = crate::accounts::store::account(&db, "claude", "a2").unwrap().unwrap();
        record["usageCaps"] = json!({"fable": 90});
        crate::accounts::store::update(&db, "claude", &record).unwrap();
        crate::chat::session_picks::store_model(&db, "s-opus", "claude-opus-5-5").unwrap();
        crate::chat::session_picks::store_model(&db, "s-fable", "claude-fable-5-2").unwrap();
        assert!(switch_cap_refusal(&db, "claude", "s-opus", &record).unwrap().is_none(), "an Opus chat does not spend the Fable limit");
        assert!(switch_cap_refusal(&db, "claude", "s-unpicked", &record).unwrap().is_none(), "a chat with no stored model is not a Fable chat");
        let refused = switch_cap_refusal(&db, "claude", "s-fable", &record).unwrap().expect("a Fable chat is refused");
        assert_eq!(refused.0, StatusCode::CONFLICT);
        assert!(refused.1.contains("Fable weekly cap"), "{}", refused.1);
        // The same account under a plain weekly cap holds every chat, Fable or not.
        record["usageCaps"] = json!({"weekly": 25});
        assert!(switch_cap_refusal(&db, "claude", "s-opus", &record).unwrap().is_some());
    }

    #[test]
    fn voice_upload_receipt_roundtrips_and_enforces_path_ttl_skew_and_format() {
        let path = "/home/me/.ppm/uploads/12345678-voice-note.webm";
        let t0 = 1_700_000_000_000u64;
        let receipt = mint_voice_upload_receipt_at(path, t0);

        assert!(verify_voice_upload_receipt_at(path, Some(&receipt), t0));
        assert!(verify_voice_upload_receipt_at(path, Some(&receipt), t0 + VOICE_RECEIPT_TTL_MS));
        assert!(!verify_voice_upload_receipt_at(path, Some(&receipt), t0 + VOICE_RECEIPT_TTL_MS + 1));

        // Future skew up to 60s is allowed; beyond 60s is rejected.
        assert!(verify_voice_upload_receipt_at(path, Some(&receipt), t0 - VOICE_RECEIPT_FUTURE_SKEW_MS));
        assert!(!verify_voice_upload_receipt_at(path, Some(&receipt), t0 - VOICE_RECEIPT_FUTURE_SKEW_MS - 1));

        // Bound to the exact stored path and signature.
        assert!(!verify_voice_upload_receipt_at("/home/me/.ppm/uploads/other-voice-note.webm", Some(&receipt), t0));
        let mut tampered = receipt.clone().into_bytes();
        let last = tampered.last_mut().unwrap();
        *last = if *last == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(tampered).unwrap();
        assert!(!verify_voice_upload_receipt_at(path, Some(&tampered), t0));

        // Format checks: missing, empty, wrong lengths, extra dots, non-digits.
        for bad in ["", "123", "abc.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "1234567890123456.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "123.short", "123.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA.extra"] {
            assert!(!verify_voice_upload_receipt_at(path, Some(bad), t0), "should reject {bad}");
        }
        assert!(!verify_voice_upload_receipt_at(path, None, t0));
    }
}
