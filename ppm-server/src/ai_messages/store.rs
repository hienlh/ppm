//! The `ai_messages` table (`assistant/schema.sql`): one row per message an AI chat wrote to another. The wake source
//! reads the queued rows addressed to the Assistant; the Assistant's history tool reads them all.
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Attempts at a wake turn before a message is given up (as for report cards).
pub(crate) const MAX_ATTEMPTS: i64 = 3;
/// Rows older than this are pruned.
pub(crate) const KEEP_MS: i64 = 30 * 24 * 60 * 60_000;

/// A message about to be stored.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NewMessage {
    pub from_session: String,
    pub from_project: String,
    pub from_title: String,
    /// `manager`, or `session` for a chat whose message PPM routed (`collab::route`).
    pub from_kind: &'static str,
    /// `assistant` or `manager`.
    pub to_kind: &'static str,
    /// For a manager: its project and chat.
    pub to_project: Option<String>,
    pub to_session: Option<String>,
    pub text: String,
    pub about: Option<Value>,
    pub urgent: bool,
    /// `tool` (`message_assistant`), `blocked_card` (a card's `needs`), `route` / `forward` / `auto` (`collab::route`),
    /// `turn_end` (a manager's last words PPM brought back to the manager that asked, `collab::turn_routing`), or
    /// `route_failed` (one of those that went to the Assistant instead).
    pub via: &'static str,
}

/// A stored message.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub id: String,
    pub created_at: i64,
    pub from_session: String,
    pub from_project: String,
    pub from_title: String,
    pub to_kind: String,
    pub to_project: Option<String>,
    pub to_session: Option<String>,
    pub text: String,
    pub about: Value,
    pub urgent: bool,
    pub via: String,
    pub state: String,
    pub attempts: i64,
    pub delivered_at: Option<i64>,
    pub note: Option<String>,
}

impl Row {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "id": self.id, "at": self.created_at, "fromSession": self.from_session, "fromProject": self.from_project,
            "fromTitle": self.from_title, "to": self.to_kind, "toProject": self.to_project, "toSession": self.to_session, "text": self.text, "about": self.about, "urgent": self.urgent,
            "via": self.via, "state": self.state, "deliveredAt": self.delivered_at, "note": self.note,
        })
    }
}

/// The text's fingerprint for the duplicate check: SHA-256 of its words joined by single spaces, so a resend that only
/// differs in spacing or line breaks counts as the same message.
pub(crate) fn body_hash(text: &str) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Sha256::digest(words.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

const COLUMNS: &str = "id,created_at,from_session,from_project,from_title,to_kind,text,about_json,urgent,via,state,attempts,delivered_at,note,to_project,to_session";

fn read_row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    let about: Option<String> = r.get(7)?;
    Ok(Row {
        id: r.get(0)?,
        created_at: r.get(1)?,
        from_session: r.get(2)?,
        from_project: r.get(3)?,
        from_title: r.get(4)?,
        to_kind: r.get(5)?,
        text: r.get(6)?,
        about: about.and_then(|a| serde_json::from_str(&a).ok()).unwrap_or(Value::Null),
        urgent: r.get::<_, i64>(8)? != 0,
        via: r.get(9)?,
        state: r.get(10)?,
        attempts: r.get(11)?,
        delivered_at: r.get(12)?,
        note: r.get(13)?,
        to_project: r.get(14)?,
        to_session: r.get(15)?,
    })
}

/// Stores `m` in `state` (`queued`, or `refused` for the history) and answers its id.
pub(crate) fn insert(db: &Connection, m: &NewMessage, state: &str, note: Option<&str>, now: i64) -> rusqlite::Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    db.execute(
        "INSERT INTO ai_messages(id,created_at,from_session,from_project,from_title,from_kind,to_kind,to_project,to_session,text,about_json,urgent,body_hash,via,state,note)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
        params![
            id, now, m.from_session, m.from_project, m.from_title, m.from_kind, m.to_kind, m.to_project, m.to_session, m.text,
            m.about.as_ref().map(Value::to_string), m.urgent as i64, body_hash(&m.text), m.via, state, note
        ],
    )?;
    Ok(id)
}

/// The id of a message with the same fingerprint from the same sender to the same place since `since`, if any.
pub(crate) fn duplicate_of(db: &Connection, m: &NewMessage, hash: &str, since: i64) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT id FROM ai_messages WHERE from_session=?1 AND to_kind=?2 AND coalesce(to_session,'')=coalesce(?3,'') AND body_hash=?4
           AND created_at>=?5 AND state NOT IN ('refused','failed')
         ORDER BY created_at DESC LIMIT 1",
        params![m.from_session, m.to_kind, m.to_session, hash, since],
        |r| r.get(0),
    )
    .optional()
}

/// Messages a sender got through since `since` (refused ones do not count).
pub(crate) fn sent_since(db: &Connection, from_session: &str, since: i64) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT count(*) FROM ai_messages WHERE from_session=?1 AND created_at>=?2 AND state!='refused'",
        params![from_session, since],
        |r| r.get(0),
    )
}

/// Queued messages for the Assistant, oldest first.
pub(crate) fn pending_for_assistant(db: &Connection) -> rusqlite::Result<Vec<Row>> {
    let mut q = db.prepare_cached(&format!("SELECT {COLUMNS} FROM ai_messages WHERE to_kind='assistant' AND state='queued' ORDER BY created_at, rowid"))?;
    let rows = q.query_map([], read_row)?.collect();
    rows
}

/// A direct delivery (to a manager chat) that did not go through.
pub(crate) fn mark_failed(db: &Connection, id: &str, why: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE ai_messages SET state='failed', note=?2 WHERE id=?1", params![id, why.chars().take(300).collect::<String>()])?;
    Ok(())
}

pub(crate) fn mark_delivered(db: &Connection, id: &str, now: i64) -> rusqlite::Result<()> {
    db.execute("UPDATE ai_messages SET state='delivered', delivered_at=?2 WHERE id=?1 AND state='queued'", params![id, now])?;
    Ok(())
}

/// One more failed wake turn; `true` while the message should be tried again. Past [`MAX_ATTEMPTS`] it is `failed`.
pub(crate) fn failed_attempt(db: &Connection, id: &str, why: &str) -> rusqlite::Result<bool> {
    db.execute(
        "UPDATE ai_messages SET attempts=attempts+1, note=?2,
           state=CASE WHEN attempts+1>=?3 THEN 'failed' ELSE state END
         WHERE id=?1 AND state='queued'",
        params![id, why.chars().take(300).collect::<String>(), MAX_ATTEMPTS],
    )?;
    let state: Option<String> = db.query_row("SELECT state FROM ai_messages WHERE id=?1", [id], |r| r.get(0)).optional()?;
    Ok(state.as_deref() == Some("queued"))
}

/// The user stopped the turn that carried it: the message is read, as far as PPM is concerned.
pub(crate) fn mark_ended(db: &Connection, id: &str, by: &str, now: i64) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE ai_messages SET state='delivered', delivered_at=?2, note=?3 WHERE id=?1 AND state='queued'",
        params![id, now, format!("turn stopped by {by}")],
    )?;
    Ok(())
}

pub(crate) fn get(db: &Connection, id: &str) -> rusqlite::Result<Option<Row>> {
    db.query_row(&format!("SELECT {COLUMNS} FROM ai_messages WHERE id=?1"), [id], read_row).optional()
}

/// What the history tool asks for.
#[derive(Clone, Debug, Default)]
pub(crate) struct Filter {
    pub project: Option<String>,
    pub session: Option<String>,
    pub since: Option<i64>,
    pub state: Option<String>,
    pub limit: i64,
}

/// Newest first.
pub(crate) fn list(db: &Connection, f: &Filter) -> rusqlite::Result<Vec<Row>> {
    let mut q = db.prepare(&format!(
        "SELECT {COLUMNS} FROM ai_messages
          WHERE (?1 IS NULL OR lower(from_project)=lower(?1) OR lower(coalesce(to_project,''))=lower(?1))
            AND (?2 IS NULL OR from_session=?2 OR to_session=?2)
            AND (?3 IS NULL OR created_at>=?3) AND (?4 IS NULL OR state=?4)
          ORDER BY created_at DESC, rowid DESC LIMIT ?5"
    ))?;
    let rows = q.query_map(params![f.project, f.session, f.since, f.state, f.limit.clamp(1, 50)], read_row)?.collect();
    rows
}

pub(crate) fn prune(db: &Connection, now: i64) -> rusqlite::Result<usize> {
    db.execute("DELETE FROM ai_messages WHERE created_at<?1 AND state!='queued'", [now - KEEP_MS])
}
