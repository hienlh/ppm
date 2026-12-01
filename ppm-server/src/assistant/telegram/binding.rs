//! Which Assistant session a Telegram chat talks to (`assistant_telegram_bindings`, one row per
//! chat). Session ids are stored as given and answered as the session goes by now; Rust has no
//! session-rename table yet, so `current` is the identity until the Codex rename lands.
use super::access;
use crate::api::Failure;
use axum::http::StatusCode;
use rusqlite::{params, Connection, OptionalExtension};

pub const BINDING_CHANGED_EVENT: &str = "assistant:telegram_binding_changed";

pub struct Binding {
    pub chat_id: String,
    pub session_id: String,
    pub provider_id: String,
}

/// 400 unless asked otherwise (a session that is not an Assistant session is a 404).
pub struct BindingError(pub StatusCode, pub String);
impl From<BindingError> for Failure {
    fn from(e: BindingError) -> Self {
        Failure(e.0, e.1)
    }
}
impl From<rusqlite::Error> for BindingError {
    fn from(e: rusqlite::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}
fn refuse(message: &str) -> BindingError {
    BindingError(StatusCode::BAD_REQUEST, message.into())
}

/// The id a session goes by now (its migrated Codex thread id when renamed, else itself).
pub fn current(db: &Connection, id: &str) -> String {
    db.query_row(
        "SELECT thread_id FROM codex_sessions WHERE id=?1 AND thread_id IS NOT NULL",
        [id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or_else(|| id.to_owned())
}

/// Providers that can run an Assistant session.
pub fn supports_assistant(provider: &str) -> bool {
    crate::chat::prepare::available()
        .as_array()
        .is_some_and(|all| all.iter().any(|p| p["id"] == provider && p["supportsAssistantSessions"] == true))
}

fn assistant_provider(db: &Connection, session: &str) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT a.provider FROM assistant_sessions a LEFT JOIN codex_sessions c ON c.id=a.id WHERE a.id=?1 OR c.thread_id=?1 LIMIT 1",
        [session],
        |r| r.get(0),
    )
    .optional()
}

/// The chat's session while it still is one, else None. A deleted session loses its Assistant mark.
pub fn bound_session(db: &Connection, chat_id: &str) -> rusqlite::Result<Option<Binding>> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT session_id, provider_id FROM assistant_telegram_bindings WHERE telegram_chat_id=?",
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((stored, provider_id)) = row else { return Ok(None) };
    let session_id = current(db, &stored);
    Ok(assistant_provider(db, &session_id)?.map(|_| Binding { chat_id: chat_id.to_owned(), session_id, provider_id }))
}

/// Binds a connected chat to an Assistant session, replacing the one it had. The caller announces.
pub fn bind_chat(db: &Connection, chat_id: &str, session_id: &str, now: i64) -> Result<Binding, BindingError> {
    if !access::can_send_to(db, chat_id)? {
        return Err(refuse("That Telegram chat is not connected"));
    }
    let Some(provider) = assistant_provider(db, &current(db, session_id))?.or(assistant_provider(db, session_id)?) else {
        return Err(BindingError(StatusCode::NOT_FOUND, "Not a PPM Assistant session".into()));
    };
    if !supports_assistant(&provider) {
        return Err(refuse("That session's provider cannot run PPM Assistant sessions"));
    }
    db.execute(
        "INSERT INTO assistant_telegram_bindings(telegram_chat_id,session_id,provider_id,updated_at) VALUES(?1,?2,?3,?4)
         ON CONFLICT(telegram_chat_id) DO UPDATE SET session_id=excluded.session_id,provider_id=excluded.provider_id,updated_at=excluded.updated_at",
        params![chat_id, session_id, provider, now],
    )?;
    Ok(Binding { chat_id: chat_id.to_owned(), session_id: current(db, session_id), provider_id: provider })
}

/// The name PPM's Assistant session list shows: the user's rename (`session_titles`). A provider-derived
/// title only exists once the provider has written a transcript, which Rust does not read here yet.
pub fn session_title(db: &Connection, session: &str) -> rusqlite::Result<Option<String>> {
    Ok(db
        .query_row("SELECT title FROM session_titles WHERE session_id=?", [session], |r| r.get::<_, String>(0))
        .optional()?
        .filter(|t| !t.is_empty()))
}

/// Removes the chat's binding; false when it had none.
pub fn unbind_chat(db: &Connection, chat_id: &str) -> rusqlite::Result<bool> {
    Ok(db.execute("DELETE FROM assistant_telegram_bindings WHERE telegram_chat_id=?", [chat_id])? > 0)
}

/// The Telegram chats bound to a session.
pub fn chats_bound_to(db: &Connection, session: &str) -> rusqlite::Result<Vec<String>> {
    let target = current(db, session);
    let mut stmt = db.prepare("SELECT telegram_chat_id, session_id FROM assistant_telegram_bindings ORDER BY updated_at DESC")?;
    let all = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(all.into_iter().filter(|(_, s)| current(db, s) == target).map(|(c, _)| c).collect())
}

/// The main session moved: every chat bound to `previous` now follows `new_main`. Chats on
/// one-off sessions stay put. Returns `(chat_id, new_main, provider_id)` for announcement.
pub fn follow_main_session(
    db: &Connection,
    previous: &str,
    new_main: &str,
    now: i64,
) -> rusqlite::Result<Vec<(String, String, String)>> {
    let moved = chats_bound_to(db, previous)?;
    let next_id = current(db, new_main);
    if moved.is_empty() || current(db, previous) == next_id {
        return Ok(Vec::new());
    }
    let Some(provider_id) = assistant_provider(db, &next_id)?.or(assistant_provider(db, new_main)?) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(moved.len());
    for chat_id in moved {
        db.execute(
            "INSERT INTO assistant_telegram_bindings(telegram_chat_id,session_id,provider_id,updated_at) VALUES(?1,?2,?3,?4)
             ON CONFLICT(telegram_chat_id) DO UPDATE SET session_id=excluded.session_id,provider_id=excluded.provider_id,updated_at=excluded.updated_at",
            params![chat_id, next_id, provider_id, now],
        )?;
        out.push((chat_id, next_id.clone(), provider_id.clone()));
    }
    Ok(out)
}

pub fn announce(s: &crate::Server, chat_id: &str, session_id: Option<&str>, provider_id: Option<&str>) {
    super::bridge::chats_changed();
    let _ = s.events.send(
        serde_json::json!({"type":BINDING_CHANGED_EVENT,"chatId":chat_id,"sessionId":session_id,"providerId":provider_id}).to_string(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn follow_main_session_moves_only_chats_bound_to_previous_main() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE assistant_sessions(id TEXT PRIMARY KEY, provider TEXT NOT NULL);
             CREATE TABLE codex_sessions(id TEXT PRIMARY KEY, thread_id TEXT);
             CREATE TABLE assistant_telegram_bindings(telegram_chat_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, provider_id TEXT NOT NULL, updated_at INTEGER NOT NULL);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO assistant_sessions VALUES ('old-main','claude'),('new-main','claude'),('one-off-codex','codex')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO assistant_telegram_bindings VALUES ('1001','old-main','claude',10),('1005','one-off-codex','codex',10)",
            [],
        )
        .unwrap();
        let moved = follow_main_session(&db, "old-main", "new-main", 20).unwrap();
        assert_eq!(moved, vec![("1001".into(), "new-main".into(), "claude".into())]);
        let rows: Vec<(String, String, String)> = db
            .prepare("SELECT telegram_chat_id,session_id,provider_id FROM assistant_telegram_bindings ORDER BY telegram_chat_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            rows,
            vec![
                ("1001".into(), "new-main".into(), "claude".into()),
                ("1005".into(), "one-off-codex".into(), "codex".into()),
            ]
        );
        // Same main session is a no-op.
        let noop = follow_main_session(&db, "new-main", "new-main", 30).unwrap();
        assert!(noop.is_empty());
    }
}
