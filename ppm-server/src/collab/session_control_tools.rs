//! `session_stop` and `session_delete`: what `ppm chat stop` and `ppm chat delete` did for a chat's own test and helper
//! chats, now that a chat's token opens no socket and reaches no delete route. A chat may stop or delete only a chat it
//! opened with `create_session`, or one opened below that (a grandchild counts): the `chat_spawns` chain from the target
//! up must reach the caller. Any other chat is refused, whatever the caller's mode.
//!
//! The stop is the Stop button's (`chats.cancel_by`, the same cancel the chat socket sends); the delete is the session
//! list's delete route with `stopRunning=1` (stops a running turn first, deletes nothing if it does not stop, refuses a
//! manager chat, revokes the chat's tokens).
use super::cli_tools::{answer, refuse, SESSION_STOP};
use crate::{
    api::{self, Failure},
    assistant::project_tools::encode_component,
    Server,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::time::Duration;

/// How long `session_stop` waits for the turn to end, as `ppm chat stop` did.
const STOP_WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);
/// How far up a spawn chain is followed.
const MAX_DEPTH: i64 = 64;

pub(crate) const NOT_YOURS: &str = "That chat was not opened by this chat or by a chat it opened, so it was left alone. Only the user stops or deletes other chats.";

/// The chat a call names, as PPM keeps it.
#[derive(Debug, PartialEq)]
pub(super) struct Target {
    pub original: String,
    pub project: String,
    pub title: Option<String>,
}

/// The target when the caller (`caller` in `caller_project`) opened it or one of its ancestors; `Err` is the refusal.
pub(super) fn owned_target(db: &Connection, caller_project: &str, caller: &str, raw: &str) -> Result<Result<Target, String>, Failure> {
    let Some(me) = super::original(db, caller_project, caller)? else {
        return Ok(Err("PPM does not know the chat this call came from.".into()));
    };
    let found = db
        .query_row(
            "SELECT s.id, s.project, coalesce(nullif(trim(t.title),''), nullif(trim(s.title),'')) FROM chat_sessions s
             LEFT JOIN codex_sessions c ON c.id=s.id LEFT JOIN antigravity_sessions a ON a.id=s.id
             LEFT JOIN session_titles t ON t.session_id=coalesce(c.thread_id,s.id)
             WHERE (s.id=?1 OR c.thread_id=?1 OR a.acp_id=?1) AND s.project IS NOT NULL AND s.id NOT IN (SELECT id FROM internal_chats)",
            [raw],
            |r| Ok(Target { original: r.get(0)?, project: r.get(1)?, title: r.get(2)? }),
        )
        .optional()?;
    let Some(target) = found else {
        return Ok(Err("No PPM chat with that id is known.".into()));
    };
    if target.original == me {
        return Ok(Err("That is this chat itself. A chat does not stop or delete itself.".into()));
    }
    let below: bool = db.query_row(
        "WITH RECURSIVE up(id,n) AS (SELECT ?1,0 UNION ALL SELECT p.parent,n+1 FROM up JOIN chat_spawns p ON p.child=up.id WHERE n<?3)
         SELECT EXISTS(SELECT 1 FROM up WHERE id=?2 AND n>0)",
        params![target.original, me, MAX_DEPTH],
        |r| r.get(0),
    )?;
    Ok(if below { Ok(target) } else { Err(NOT_YOURS.into()) })
}

fn session_arg(args: &Value) -> Option<String> {
    args["session_id"].as_str().map(str::trim).filter(|id| super::valid(id)).map(str::to_owned)
}

pub(super) async fn call(s: &Server, caller_project: &str, caller: &str, tool: &str, args: &Value) -> Result<Value, Failure> {
    if caller_project == crate::assistant::sessions::PROJECT {
        return Ok(refuse(super::cli_tools::ASSISTANT_STOPS_WITH_ITS_OWN));
    }
    let Some(raw) = session_arg(args) else {
        return Ok(refuse("`session_id` must be the id of a chat this chat opened (create_session gave it)."));
    };
    let (scope, me) = (caller_project.to_owned(), caller.to_owned());
    let target = match api::db(s.clone(), move |db| owned_target(db, &scope, &me, &raw)).await? {
        Ok(t) => t,
        Err(refusal) => return Ok(refuse(&refusal)),
    };
    if tool == SESSION_STOP {
        Ok(stop(s, target).await)
    } else {
        Ok(delete(s, target).await)
    }
}

fn running(s: &Server, t: &Target) -> bool {
    s.chats.phase(&t.project, &t.original)["running"] == true || s.chats.live_stop_info(&t.original).is_some_and(|l| l.running)
}

async fn stop(s: &Server, t: Target) -> Value {
    let base = json!({"sessionId": t.original, "project": t.project, "title": t.title});
    if !running(s, &t) {
        return answer(&json!({"outcome": "not_running", "message": "That chat is not running a turn; there is nothing to stop.", "chat": base}));
    }
    // "session": a chat stopped it, as the turn's end records it.
    if let Err(e) = s.chats.cancel_by(&t.project, &t.original, "session") {
        return refuse(&format!("PPM could not send the stop: {e}"));
    }
    let deadline = tokio::time::Instant::now() + STOP_WAIT;
    while running(s, &t) {
        if tokio::time::Instant::now() >= deadline {
            return answer(&json!({"outcome": "stop_sent", "message": format!("The stop was sent, but the turn is still running after {} s.", STOP_WAIT.as_secs()), "chat": base}));
        }
        tokio::time::sleep(POLL).await;
    }
    answer(&json!({"outcome": "stopped", "message": "Stopped. What the chat already wrote stays.", "chat": base}))
}

async fn delete(s: &Server, t: Target) -> Value {
    let path = format!(
        "/api/project/{}/chat/sessions/{}?stopRunning=1",
        encode_component(&t.project),
        encode_component(&t.original)
    );
    let res = crate::assistant::settings_route::dispatch(s, "DELETE", &path, None).await;
    if !res.ok {
        return refuse(&format!("Not deleted: {}", res.error_text()));
    }
    answer(&json!({"outcome": "deleted", "chat": {"sessionId": t.original, "project": t.project, "title": t.title}}))
}

#[cfg(test)]
#[path = "session_control_tools_tests.rs"]
mod tests;
