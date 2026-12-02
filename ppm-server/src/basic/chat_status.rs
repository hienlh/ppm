//! Chat routes that are not scoped to one project: every chat with a turn in flight, and every recent chat's status.
//!
//! The reference answers the status from its session-trace database (one row per event). This server keeps none, so
//! what the trace would say is read back from the conversation file, the stored turn stop and the chat's live state.
use super::settings_config::js_number;
use super::turns::{real_prompt, session_file, title_of};
use super::query_first;
use crate::api::{bad, db, ok, Reply};
use crate::Server;
use axum::{
    extract::{RawQuery, State},
    routing::get,
    Router,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub fn routes() -> Router<Server> {
    Router::new().route("/api/chat/sessions/running", get(running)).route("/api/chat/sessions/status", get(status))
}

async fn running(State(s): State<Server>) -> Reply {
    Ok(ok(json!(s.chats.running(None))))
}

const DEFAULT_HOURS: f64 = 336.0;
const MAX_HOURS: f64 = 2160.0;
/// A turn whose rows stopped mid-way is still taken as running this long after its last write.
const OTHER_PROCESS_GRACE_MS: i64 = 2 * 60_000;

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map(|t| t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()).unwrap_or_default()
}

fn parse_ms(text: &str) -> Option<i64> {
    text.parse::<jiff::Timestamp>().ok().map(|t| t.as_millisecond())
}

/// What the end of a conversation file says about its last turn.
#[derive(Default)]
struct Tail {
    last_user_at: Option<i64>,
    last_answer_at: Option<i64>,
    /// The turn's last record is the CLI's note that the person stopped it.
    interrupted_at: Option<i64>,
    /// Any assistant record after the last prompt.
    answered: bool,
}

fn read_tail(path: &std::path::Path) -> Tail {
    let mut tail = Tail::default();
    let Ok(bytes) = std::fs::read(path) else { return tail };
    let mut interrupted: Option<i64> = None;
    for line in bytes.split(|&b| b == b'\n').rev() {
        if !line.windows(6).any(|w| w == b"\"type\"") {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<Value>(line) else { continue };
        let at = record["timestamp"].as_str().and_then(parse_ms);
        match record["type"].as_str() {
            Some("assistant") => {
                if tail.last_user_at.is_none() {
                    tail.answered = true;
                    if tail.last_answer_at.is_none() {
                        tail.last_answer_at = at;
                    }
                }
            }
            Some("user") => {
                let text = record["message"]["content"].as_str().map(str::to_string).or_else(|| {
                    record["message"]["content"].as_array().map(|blocks| blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join(""))
                });
                if text.as_deref().is_some_and(|t| t.trim_start().starts_with("[Request interrupted by user")) && !tail.answered && tail.last_user_at.is_none() && interrupted.is_none() {
                    interrupted = at;
                    continue;
                }
                if real_prompt(&record) {
                    tail.last_user_at = at;
                    break;
                }
            }
            _ => (),
        }
    }
    tail.interrupted_at = interrupted;
    if let Some(at) = interrupted {
        tail.last_answer_at = Some(tail.last_answer_at.map_or(at, |a| a.max(at)));
    }
    tail
}

struct Row {
    id: String,
    project: String,
    path: String,
    title: Option<String>,
    unread: Option<String>,
    stop: Option<String>,
    cancelled_at: Option<i64>,
}

async fn status(State(s): State<Server>, RawQuery(raw): RawQuery) -> Reply {
    let q = query_first(raw.as_deref());
    let hours = match q.get("sinceHours") {
        None => DEFAULT_HOURS,
        Some(text) if super::appearance::js_trim(text).is_empty() => 0.0,
        Some(text) => js_number(text).unwrap_or(f64::NAN),
    };
    if !hours.is_finite() || hours.fract() != 0.0 || hours < 1.0 || hours > MAX_HOURS {
        return Err(bad(format!("sinceHours must be a whole number from 1 to {}", MAX_HOURS as i64)));
    }
    let project = q.get("project").filter(|p| !p.is_empty()).cloned();
    s.unread_order.flush().await;
    let rows: Vec<Row> = db(s.clone(), move |c| {
        let mut out = Vec::new();
        let mut stmt = c.prepare(
            "SELECT s.id, s.project, p.path FROM chat_sessions s JOIN projects p ON p.name=s.project \
             WHERE NOT EXISTS (SELECT 1 FROM codex_sessions x WHERE x.id=s.id) ORDER BY s.rowid",
        )?;
        let found = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?.collect::<Result<Vec<_>, _>>()?;
        for (id, name, path) in found {
            if project.as_ref().is_some_and(|p| *p != name) {
                continue;
            }
            let unread: Option<String> = c.query_row("SELECT type FROM session_unread WHERE session_id=?1", [&id], |r| r.get(0)).optional()?.flatten();
            let stop: Option<String> = c.query_row("SELECT stop FROM chat_turn_stops WHERE id=?1", [&id], |r| r.get(0)).optional()?;
            let cancelled_at: Option<i64> = c.query_row("SELECT at FROM chat_cancels WHERE session_id=?1", [&id], |r| r.get(0)).optional()?;
            let title = title_of(c, &id)?;
            out.push(Row { id, project: name, path, title, unread, stop, cancelled_at });
        }
        Ok(out)
    })
    .await?;
    let now = jiff::Timestamp::now().as_millisecond();
    let since = now - (hours * 3_600_000.0) as i64;
    let live: HashMap<String, Value> = rows.iter().filter_map(|r| s.chats.state_of(&r.project, &r.id).map(|state| (r.id.clone(), state))).collect();
    let mut sessions: Vec<(i64, Value)> = Vec::new();
    for row in rows {
        let Ok(file) = session_file(&row.path, &row.id) else { continue };
        let modified = std::fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
        let state = live.get(&row.id);
        let phase = state.and_then(|st| st["phase"].as_str()).unwrap_or("idle").to_string();
        // A chat that never ran has nothing to report.
        let Some(updated) = modified.or_else(|| (phase != "idle").then_some(now)) else { continue };
        if updated <= since {
            continue;
        }
        let mut tail = read_tail(&file);
        // A stop the person asked for after their last message: the turn was cancelled, and the run's end counts as its answer.
        if let (Some(at), Some(user)) = (row.cancelled_at, tail.last_user_at) {
            if at >= user && tail.interrupted_at.is_none() {
                tail.interrupted_at = Some(at);
                tail.last_answer_at = Some(tail.last_answer_at.map_or(at, |a| a.max(at)));
            }
        }
        let running = phase != "idle";
        let last_turn = if running {
            Some(json!({"outcome": "running", "at": iso(tail.last_user_at.unwrap_or(updated))}))
        } else if let Some(at) = tail.interrupted_at {
            Some(json!({"outcome": "cancelled", "at": iso(at)}))
        } else if let Some(stop) = row.stop.as_deref().and_then(|t| serde_json::from_str::<Value>(t).ok()) {
            let subtype = stop["subtype"].as_str().filter(|t| !t.is_empty());
            let mut turn = Map::new();
            turn.insert("outcome".into(), json!(if subtype == Some("error_max_turns") { "max_turns" } else { "error" }));
            turn.insert("at".into(), json!(stop["at"].as_i64().map(iso).unwrap_or_else(|| iso(updated))));
            turn.insert("message".into(), json!(stop["message"].as_str().filter(|m| !m.is_empty()).unwrap_or("The turn ended with an error.")));
            if let Some(t) = subtype {
                turn.insert("subtype".into(), json!(t));
            }
            Some(Value::Object(turn))
        } else if tail.last_user_at.is_none() {
            None
        } else if tail.answered {
            Some(json!({"outcome": "done", "at": iso(tail.last_answer_at.unwrap_or(updated))}))
        } else if now - updated < OTHER_PROCESS_GRACE_MS {
            Some(json!({"outcome": "running", "at": iso(updated)}))
        } else {
            Some(json!({"outcome": "error", "at": iso(updated), "message": "The turn ended without finishing"}))
        };
        let pending = state.map(|st| &st["pendingApproval"]).filter(|p| !p.is_null()).map(|p| {
            let tool = p["tool"].as_str().unwrap_or("");
            json!({"kind": if tool == "AskUserQuestion" { "question" } else { "approval" }, "tool": tool, "requestId": p["requestId"], "since": iso(now)})
        });
        sessions.push((
            updated,
            json!({
                "sessionId": row.id, "providerId": "claude", "projectName": row.project, "title": row.title, "updatedAt": iso(updated),
                "phase": phase, "pending": pending, "lastTurn": last_turn,
                "lastAnswerAt": tail.last_answer_at.map(iso), "lastUserMessageAt": tail.last_user_at.map(iso),
                "userRepliedSinceAnswer": matches!((tail.last_user_at, tail.last_answer_at), (Some(u), Some(a)) if u > a),
                "unreadType": row.unread,
            }),
        ));
    }
    sessions.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(ok(json!({"generatedAt": iso(now), "sessions": sessions.into_iter().map(|(_, v)| v).collect::<Vec<_>>()})))
}
