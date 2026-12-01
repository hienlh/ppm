//! `POST /chat/sessions/:id/fork`: a new chat that carries on from another, whole (no `messageId`) or up to one message.
//!
//! Without a message the fork is an empty chat that inherits the title. With one, the conversation up to that message is
//! copied into a new file under fresh record ids, as the reference's SDK does with its `forkSession`.
use super::{json_body, not_found};
use crate::api::{chat_project_path, db, Failure};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{name}/chat/sessions/{id}/fork", post(fork))
}

fn failed(status: StatusCode, message: impl Into<String>) -> Failure {
    Failure(status, message.into())
}

/// The prefix of a conversation up to the record named `message_id`, written under a new session id.
/// Records get new uuids and parents; a record's parent is its nearest kept ancestor.
fn fork_prefix(source: &std::path::Path, source_id: &str, project_path: &str, message_id: &str, new_id: &str, now: &str, title: Option<&str>) -> Result<String, String> {
    let text = std::fs::read_to_string(source).map_err(|_| format!("Session {source_id} not found in project directory for {project_path}"))?;
    let mut records: Vec<Map<String, Value>> = Vec::new();
    for line in text.lines() {
        let Ok(Value::Object(record)) = serde_json::from_str::<Value>(line) else { continue };
        if record.get("uuid").and_then(Value::as_str).is_none() || record.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        records.push(record);
    }
    if records.is_empty() {
        return Err(format!("Session {source_id} has no messages to fork"));
    }
    let uuid_of = |r: &Map<String, Value>| r.get("uuid").and_then(Value::as_str).unwrap_or("").to_string();
    let at = records
        .iter()
        .position(|r| uuid_of(r) == message_id)
        .ok_or_else(|| format!("Message {message_id} not found in session {source_id}"))?;
    records.truncate(at + 1);
    let kept: Vec<Map<String, Value>> = records.iter().filter(|r| r.get("type").and_then(Value::as_str) != Some("progress")).cloned().collect();
    if kept.is_empty() {
        return Err(format!("Session {source_id} has no messages to fork"));
    }
    let fresh: HashMap<String, String> = records.iter().map(|r| (uuid_of(r), uuid::Uuid::new_v4().to_string())).collect();
    let by_uuid: HashMap<String, &Map<String, Value>> = records.iter().map(|r| (uuid_of(r), r)).collect();
    let mut out = String::new();
    for (i, record) in kept.iter().enumerate() {
        let mut parent: Option<String> = None;
        let mut next = record.get("parentUuid").and_then(Value::as_str).map(str::to_string);
        let mut hops = 0;
        while let Some(id) = next {
            hops += 1;
            let Some(ancestor) = by_uuid.get(&id) else { break };
            if hops > records.len() {
                break;
            }
            if ancestor.get("type").and_then(Value::as_str) != Some("progress") {
                parent = fresh.get(&id).cloned();
                break;
            }
            next = ancestor.get("parentUuid").and_then(Value::as_str).map(str::to_string);
        }
        let mut copy = record.clone();
        copy.insert("uuid".into(), json!(fresh[&uuid_of(record)]));
        copy.insert("parentUuid".into(), parent.map_or(Value::Null, Value::String));
        copy.insert("sessionId".into(), json!(new_id));
        if i == kept.len() - 1 {
            copy.insert("timestamp".into(), json!(now));
        }
        copy.insert("forkedFrom".into(), json!({"sessionId": source_id, "messageUuid": uuid_of(record)}));
        out.push_str(&Value::Object(copy).to_string());
        out.push('\n');
    }
    // The fork's name, as the reference's SDK records it: the one given, else the opening prompt marked as a fork.
    let named = title.map(str::to_string).unwrap_or_else(|| {
        let first = kept.iter().find(|r| r.get("type").and_then(Value::as_str) == Some("user")).and_then(|r| r.get("message")).map(|m| &m["content"]);
        let text = match first {
            Some(Value::String(t)) => t.clone(),
            Some(Value::Array(blocks)) => blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join(" "),
            _ => String::new(),
        };
        format!("{} (fork)", text.split_whitespace().collect::<Vec<_>>().join(" "))
    });
    out.push_str(&json!({"type": "custom-title", "sessionId": new_id, "customTitle": named, "uuid": uuid::Uuid::new_v4().to_string(), "timestamp": now, "parentUuid": null}).to_string());
    out.push('\n');
    Ok(out)
}

async fn fork(State(s): State<Server>, Path((name, source)): Path<(String, String)>, RawQuery(raw): RawQuery, body: Bytes) -> Result<(StatusCode, Json<Value>), Failure> {
    let q = super::query_first(raw.as_deref());
    let provider = q.get("providerId").cloned().unwrap_or_else(|| "claude".into());
    let is_edit = q.get("mode").is_some_and(|m| m == "edit");
    let message_id = json_body(&body).ok().and_then(|b| b["messageId"].as_str().filter(|m| !m.is_empty()).map(str::to_string));
    let codex = match provider.as_str() {
        "claude" => false,
        "codex" => true,
        _ => return Err(not_found("Provider not found")),
    };
    let home = s.home.clone();
    let created = db(s.clone(), move |c| {
        let path = chat_project_path(c, &home, &name)?;
        let assistant = name == crate::assistant::sessions::PROJECT;
        let inherited: Option<String> = c.query_row("SELECT title FROM session_titles WHERE session_id=?1", [&source], |r| r.get(0)).optional()?;
        let design: Option<String> = if assistant { None } else { c.query_row("SELECT design_slug FROM session_designs WHERE session_id=?1", [&source], |r| r.get(0)).optional()? };
        let title = inherited.clone().unwrap_or_else(|| "Forked Chat".into());
        let now: String = c.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| r.get(0))?;
        let (id, created_at) = if let Some(message) = message_id.as_deref() {
            if codex {
                return Err(failed(StatusCode::BAD_REQUEST, "Cannot fork at message: this build cannot fork a Codex thread"));
            }
            let new_id = uuid::Uuid::new_v4().to_string();
            let from = super::turns::session_file(&path, &source).map_err(|e| failed(StatusCode::BAD_REQUEST, format!("Cannot fork at message: {}", e.1)))?;
            let text = fork_prefix(&from, &source, &path, message, &new_id, &now, inherited.as_deref()).map_err(|e| failed(StatusCode::BAD_REQUEST, format!("Cannot fork at message: {e}")))?;
            let to = from.with_file_name(format!("{new_id}.jsonl"));
            std::fs::write(&to, text).map_err(|e| failed(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            c.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES (?1,nullif(?2,'__assistant__'),?3,?4)", rusqlite::params![new_id, name, title, now])?;
            if assistant {
                c.execute("INSERT OR IGNORE INTO assistant_sessions VALUES(?1,'claude',?2,?3)", rusqlite::params![new_id, title, now])?;
            }
            (new_id, now.clone())
        } else if assistant {
            let new_id = uuid::Uuid::new_v4().to_string();
            let provider = if codex { "codex" } else { "claude" };
            c.execute("INSERT INTO assistant_sessions VALUES(?1,?2,?3,?4)", rusqlite::params![new_id, provider, title, now])?;
            (new_id, now.clone())
        } else {
            let tx = c.transaction()?;
            let made = crate::chat::sessions::insert_session(&tx, &name, &title, codex)?;
            tx.commit()?;
            made
        };
        if let Some(t) = &inherited {
            c.execute("INSERT INTO session_titles(session_id,title) VALUES (?1,?2) ON CONFLICT(session_id) DO UPDATE SET title=excluded.title", rusqlite::params![id, t])?;
        }
        if let Some(slug) = design {
            c.execute("INSERT OR REPLACE INTO session_designs(session_id,design_slug) VALUES (?1,?2)", rusqlite::params![id, slug])?;
        }
        if message_id.is_some() {
            c.execute("INSERT OR REPLACE INTO chat_branches(child,parent) VALUES (?1,?2)", rusqlite::params![id, source])?;
            if is_edit {
                // An edit keeps the original's clean title.
                if let Some(t) = &inherited {
                    c.execute("UPDATE chat_sessions SET title=?1 WHERE id=?2", rusqlite::params![t, id])?;
                }
            }
        }
        let provider = if codex { "codex" } else { "claude" };
        let shown = if message_id.is_some() { now } else { created_at };
        Ok(json!({"id": id, "providerId": provider, "title": title, "projectName": name, "projectPath": path, "createdAt": shown, "forkedFrom": source}))
    })
    .await?;
    super::announce_list(&s, created["projectName"].as_str().unwrap_or(""), None);
    Ok((StatusCode::CREATED, crate::api::ok(created)))
}
