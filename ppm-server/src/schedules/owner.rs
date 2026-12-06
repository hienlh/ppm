//! `PATCH /api/schedules/:id/owner`: which chat owns a prompt schedule (`created_by_session_id`), as
//! `schedule-owner.ts` decides it. Owning gives a chat nothing but a place in its footer chip.
use super::{answer, fail, missing, numeric, read_body, store, view, Reply};
use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};

/// `SESSION_ID_RE`.
pub fn chat_id(v: &str) -> bool {
    (8..=64).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub async fn set(State(s): State<Server>, Path(id): Path<String>, bytes: Bytes) -> Reply {
    let out = api::db(s.clone(), move |db| {
        let Some(id) = numeric(&id) else { return Ok(missing()) };
        let Some(schedule) = store::get(db, id)? else { return Ok(missing()) };
        let owner = read_body(&bytes).and_then(|b| match b.get("sessionId") {
            Some(Value::Null) => Some(None),
            Some(Value::String(v)) => Some(Some(v.clone())),
            _ => None,
        });
        let Some(owner) = owner else {
            return Ok(fail(StatusCode::BAD_REQUEST, "The body must be { \"sessionId\": <chat id> | null }"));
        };
        let refuse = |m: &str| Ok(fail(StatusCode::BAD_REQUEST, m));
        let own = "A schedule that sends a prompt into a chat belongs to that chat; it has no other owner.";
        let Some(chat) = owner else {
            if schedule["kind"] == "session" {
                return refuse(own);
            }
            db.execute("UPDATE schedules SET created_by_session_id=NULL, updated_at=datetime('now') WHERE id=? AND kind IN ('script','prompt')", [id])?;
            return Ok(answer(StatusCode::OK, api::ok(json!({"id":id,"created_by_session_id":null})).0));
        };
        if schedule["kind"] == "session" {
            return refuse(own);
        }
        if !chat_id(&chat) {
            return refuse("That is not a chat id.");
        }
        let canonical: String = db
            .query_row("SELECT id FROM codex_sessions WHERE thread_id=?", [&chat], |r| r.get(0))
            .optional()?
            .unwrap_or(chat);
        let row: Option<(String, Option<String>)> = db
            .query_row(
                "SELECT s.project, p.path FROM chat_sessions s LEFT JOIN projects p ON p.name=s.project WHERE s.id=?1 AND s.id NOT IN (SELECT id FROM internal_chats)",
                [&canonical],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let designed: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?)", [&canonical], |r| r.get(0))?;
        if designed || row.as_ref().is_some_and(|(p, _)| p == "__assistant__") {
            return refuse("A PPM Assistant or design chat cannot own a project's schedule.");
        }
        let Some(folder) = row.and_then(|(_, path)| path) else {
            return refuse("PPM has no record of that chat.");
        };
        if view::folder_key(&folder) != view::folder_key(schedule["project_path"].as_str().unwrap_or("")) {
            return refuse("That chat belongs to another project than the schedule.");
        }
        let changed = db.execute("UPDATE schedules SET created_by_session_id=?, updated_at=datetime('now') WHERE id=? AND kind IN ('script','prompt')", rusqlite::params![canonical, id])?;
        if changed == 0 {
            return refuse("Schedule not found");
        }
        Ok(answer(StatusCode::OK, api::ok(json!({"id":id,"created_by_session_id":canonical})).0))
    })
    .await?;
    if out.0.is_success() {
        let _ = s.events.send(json!({"type":"schedules:changed"}).to_string());
    }
    Ok(out)
}
