//! `POST /chat/sessions/:id/messages`: run a prompt in a chat with no browser attached. It answers 202 once the turn is
//! accepted; the turn itself runs on, and `GET …/messages` or `/sessions/running` shows it.
use super::appearance::utf16_len;
use super::{json_body, not_found};
use crate::api::{assistant_work_dir, bad, chat_project_path, db, Failure};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Map, Value};

pub fn routes() -> Router<Server> {
    // No limit of its own: the app-wide 128 MiB (Bun.serve's default) applies, and the `Bytes` extractor answers 413 above it.
    Router::new().route("/api/project/{name}/chat/sessions/{id}/messages", post(send))
}

const MAX_CONTENT: usize = 1_000_000;

/// `Number.isInteger` on a JSON value.
fn whole(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite() && n.fract() == 0.0)
}

/// `validateHeadlessSend`: the first rule the body breaks, in the reference's order.
fn invalid(body: &Map<String, Value>) -> Option<String> {
    let images = body.get("images");
    let has_images = images.and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    let Some(content) = body.get("content").and_then(Value::as_str) else { return Some("content is required".into()) };
    if super::appearance::js_trim(content).is_empty() && !has_images {
        return Some("content is required".into());
    }
    if utf16_len(content) > MAX_CONTENT {
        return Some(format!("content too large (max {MAX_CONTENT} chars)"));
    }
    if let Some(t) = body.get("timeoutMs") {
        if !whole(t).is_some_and(|n| (1000.0..=86_400_000.0).contains(&n)) {
            return Some("timeoutMs must be an integer between 1000 and 86400000".into());
        }
    }
    if let Some(m) = body.get("permissionMode") {
        if !matches!(m.as_str(), Some("default" | "acceptEdits" | "plan" | "bypassPermissions")) {
            return Some("permissionMode must be one of: default, acceptEdits, plan, bypassPermissions".into());
        }
    }
    match images {
        None => None,
        Some(Value::Array(list)) => {
            if list.is_empty() {
                return None;
            }
            if list.len() > 5 {
                return Some("Max 5 images per message".into());
            }
            for image in list {
                let (Some(data), Some(kind)) = (image["data"].as_str(), image["mediaType"].as_str()) else { return Some("Each image needs data and mediaType".into()) };
                if utf16_len(data) > 7_000_000 {
                    return Some("Image too large (max 5MB)".into());
                }
                if !matches!(kind, "image/png" | "image/jpeg" | "image/gif" | "image/webp") {
                    return Some(format!("Unsupported image type: {kind}"));
                }
            }
            None
        }
        Some(_) => Some("images must be an array".into()),
    }
}

/// `validateReply`: a reply reference must be this shape, and name this very chat and provider.
fn reply_ok(reply: &Value, session: &str, provider: &str) -> bool {
    let id = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty() && utf16_len(s) <= 512);
    let Some(r) = reply.as_object() else { return false };
    let shaped = r.get("version") == Some(&json!(1))
        && id(&reply["sessionId"])
        && id(&reply["providerId"])
        && id(&reply["messageId"])
        && r.get("sdkUuid").is_none_or(id)
        && matches!(reply["role"].as_str(), Some("user" | "assistant"))
        && reply["timestamp"].as_str().is_some_and(|t| t.len() <= 64 && t.parse::<jiff::Timestamp>().is_ok())
        && reply["quote"].as_str().is_some_and(|q| !super::appearance::js_trim(q).is_empty() && q.chars().count() <= 12_000)
        && reply["truncated"].is_boolean();
    shaped && reply["sessionId"] == session && reply["providerId"] == provider
}

async fn send(State(s): State<Server>, Path((name, raw_id)): Path<(String, String)>, body: Bytes) -> Result<(StatusCode, Json<Value>), Failure> {
    let parsed = json_body(&body).ok();
    let (path, row) = {
        let id = raw_id.clone();
        let name = name.clone();
        let home = s.home.clone();
        db(s.clone(), move |c| {
            let path = chat_project_path(c, &home, &name)?;
            let assistant_path = assistant_work_dir(&home).to_string_lossy().into_owned();
            let row: Option<(String, String, &'static str, String)> = c
                .query_row(
                    "SELECT s.id, coalesce(p.path,?2), coalesce(s.project,CASE WHEN s.id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END)
                     FROM chat_sessions s LEFT JOIN projects p ON p.name=s.project LEFT JOIN codex_sessions x ON x.id=s.id
                     WHERE s.id=?1 OR x.thread_id=?1 LIMIT 1",
                    rusqlite::params![id, assistant_path],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                )
                .optional()?
                .map(|(row, path, project)| {
                    let provider = crate::basic::sessions::row_provider(c, &row);
                    (row, path, provider, project)
                })
                .or_else(|| {
                    // An Assistant session with no chat row says its provider itself.
                    c.query_row(
                        "SELECT id, ?2, provider FROM assistant_sessions WHERE id=?1 LIMIT 1",
                        rusqlite::params![id, assistant_path],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .map(|(row, path, own)| (row, path, crate::basic::sessions::provider_named(&own), "__assistant__".to_owned()))
                });
            Ok((path, row))
        })
        .await?
    };
    let Some(body) = parsed.as_ref().and_then(Value::as_object) else { return Err(bad("content is required")) };
    if let Some(message) = invalid(body) {
        return Err(bad(message));
    }
    let Some((id, owner_path, provider, project)) = row else { return Err(not_found("Session not found")) };
    if owner_path != path {
        return Err(bad("Session belongs to a different project"));
    }
    if let Some(reply) = body.get("replyTo").filter(|r| !r.is_null()) {
        if !reply_ok(reply, &id, provider) {
            return Err(bad("Invalid reply reference for this session"));
        }
    }
    let mut message = Map::new();
    message.insert("content".into(), body["content"].clone());
    for key in ["model", "effort", "thinking", "images", "timeoutMs", "permissionMode", "replyTo", "priority", "notifyOnDone"] {
        if let Some(v) = body.get(key) {
            message.insert(key.into(), v.clone());
        }
    }
    let queued = crate::chat::headless::send_rest(s, project, id.clone(), provider, Value::Object(message)).await?;
    Ok((StatusCode::ACCEPTED, crate::api::ok(json!({"sessionId": id, "queued": queued}))))
}
