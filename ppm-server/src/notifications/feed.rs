use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub const MAX_ROWS: i64 = 500;
pub const RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
pub const CHANGED_EVENT: &str = "notifications:feed_changed";
const KINDS: [&str; 5] = ["approval", "question", "done", "schedule", "other"];

/// One statement per execute, all `IF NOT EXISTS`, so running it on every use is safe.
pub fn ensure(db: &Connection) -> rusqlite::Result<()> {
    db.execute(
        "CREATE TABLE IF NOT EXISTS notification_feed (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, project TEXT NOT NULL DEFAULT '', session_id TEXT, schedule_id TEXT, title TEXT NOT NULL, body TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, read_at INTEGER)",
        [],
    )?;
    db.execute(
        "CREATE INDEX IF NOT EXISTS notification_feed_created ON notification_feed(created_at DESC)",
        [],
    )?;
    db.execute(
        "CREATE INDEX IF NOT EXISTS notification_feed_session ON notification_feed(session_id) WHERE session_id IS NOT NULL",
        [],
    )?;
    Ok(())
}

pub fn kind_for_event(event: &str) -> &'static str {
    match event {
        "approval_request" | "collab_approval" | "spec_review" | "approval" => "approval",
        "question" => "question",
        "done" => "done",
        "schedule" => "schedule",
        _ => "other",
    }
}

pub struct Input<'a> {
    pub kind: &'a str,
    pub project: &'a str,
    pub session_id: Option<&'a str>,
    pub schedule_id: Option<&'a str>,
    pub title: &'a str,
    pub body: &'a str,
}

const COLUMNS: &str = "id,kind,project,session_id,schedule_id,title,body,created_at,read_at";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let kind: String = r.get(1)?;
    Ok(json!({
        "id": r.get::<_, i64>(0)?,
        "kind": if KINDS.contains(&kind.as_str()) { kind } else { "other".into() },
        "project": r.get::<_, String>(2)?,
        "sessionId": r.get::<_, Option<String>>(3)?,
        "scheduleId": r.get::<_, Option<String>>(4)?,
        "title": r.get::<_, String>(5)?,
        "body": r.get::<_, String>(6)?,
        "createdAt": r.get::<_, i64>(7)?,
        "read": r.get::<_, Option<i64>>(8)?.is_some(),
    }))
}

pub fn record(db: &Connection, input: &Input) -> rusqlite::Result<Value> {
    ensure(db)?;
    let kind = if KINDS.contains(&input.kind) { input.kind } else { "other" };
    let now = super::now_ms();
    let session = input.session_id.filter(|v| !v.is_empty());
    let schedule = input.schedule_id.filter(|v| !v.is_empty());
    db.execute(
        "INSERT INTO notification_feed(kind,project,session_id,schedule_id,title,body,created_at,read_at) VALUES(?1,?2,?3,?4,?5,?6,?7,NULL)",
        params![kind, input.project.trim(), session, schedule, input.title, input.body, now],
    )?;
    let id = db.last_insert_rowid();
    prune(db, now)?;
    Ok(json!({"id":id,"kind":kind,"project":input.project.trim(),"sessionId":session,"scheduleId":schedule,"title":input.title,"body":input.body,"createdAt":now,"read":false}))
}

/// `before` is a feed row id used as a cursor; an unknown id falls back to comparing it as a timestamp.
pub fn list(db: &Connection, limit: Option<f64>, before: Option<f64>) -> rusqlite::Result<Value> {
    ensure(db)?;
    let limit = limit.unwrap_or(50.0).clamp(1.0, 200.0) as i64;
    let fetch = limit + 1;
    let mut rows: Vec<Value> = Vec::new();
    match before {
        Some(b) => {
            let cursor: Option<(i64, i64)> = db
                .query_row(
                    "SELECT id,created_at FROM notification_feed WHERE id=?1",
                    [b],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((id, at)) = cursor {
                let mut st = db.prepare(&format!("SELECT {COLUMNS} FROM notification_feed WHERE created_at<?1 OR (created_at=?1 AND id<?2) ORDER BY created_at DESC,id DESC LIMIT ?3"))?;
                for r in st.query_map(params![at, id, fetch], row)? {
                    rows.push(r?);
                }
            } else {
                let mut st = db.prepare(&format!("SELECT {COLUMNS} FROM notification_feed WHERE created_at<?1 ORDER BY created_at DESC,id DESC LIMIT ?2"))?;
                for r in st.query_map(params![b, fetch], row)? {
                    rows.push(r?);
                }
            }
        }
        None => {
            let mut st = db.prepare(&format!("SELECT {COLUMNS} FROM notification_feed ORDER BY created_at DESC,id DESC LIMIT ?1"))?;
            for r in st.query_map([fetch], row)? {
                rows.push(r?);
            }
        }
    }
    let has_more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    Ok(json!({"rows":rows,"hasMore":has_more}))
}

/// `None` when the row does not exist.
pub fn set_read(db: &Connection, id: i64, read: bool) -> rusqlite::Result<Option<Value>> {
    ensure(db)?;
    db.execute(
        "UPDATE notification_feed SET read_at=?1 WHERE id=?2",
        params![read.then(super::now_ms), id],
    )?;
    db.query_row(&format!("SELECT {COLUMNS} FROM notification_feed WHERE id=?1"), [id], row)
        .optional()
}

pub fn read_all(db: &Connection) -> rusqlite::Result<()> {
    ensure(db)?;
    db.execute(
        "UPDATE notification_feed SET read_at=?1 WHERE read_at IS NULL",
        [super::now_ms()],
    )
    .map(|_| ())
}

/// Marks a session's rows read. True when something changed, for producers that clear a feed on open.
#[allow(dead_code)]
pub fn mark_session_read(db: &Connection, session: &str) -> rusqlite::Result<bool> {
    if session.is_empty() {
        return Ok(false);
    }
    ensure(db)?;
    Ok(db.execute(
        "UPDATE notification_feed SET read_at=?1 WHERE session_id=?2 AND read_at IS NULL",
        params![super::now_ms(), session],
    )? > 0)
}

fn prune(db: &Connection, now: i64) -> rusqlite::Result<()> {
    db.execute("DELETE FROM notification_feed WHERE created_at<?1", [now - RETENTION_MS])?;
    db.execute(
        "DELETE FROM notification_feed WHERE id NOT IN (SELECT id FROM notification_feed ORDER BY created_at DESC,id DESC LIMIT ?1)",
        [MAX_ROWS],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input<'a>(title: &'a str) -> Input<'a> {
        Input { kind: "done", project: " p ", session_id: Some(""), schedule_id: None, title, body: "" }
    }
    #[test]
    fn schema_is_idempotent_and_rows_page_newest_first() {
        let db = Connection::open_in_memory().unwrap();
        ensure(&db).unwrap();
        ensure(&db).unwrap();
        for n in 0..5 {
            record(&db, &input(&format!("t{n}"))).unwrap();
        }
        let first = list(&db, Some(2.0), None).unwrap();
        assert_eq!(first["rows"].as_array().unwrap().len(), 2);
        assert_eq!(first["hasMore"], true);
        assert_eq!(first["rows"][0]["title"], "t4");
        assert_eq!(first["rows"][0]["project"], "p");
        assert!(first["rows"][0]["sessionId"].is_null());
        let cursor = first["rows"][1]["id"].as_f64();
        let next = list(&db, Some(10.0), cursor).unwrap();
        assert_eq!(next["rows"].as_array().unwrap().len(), 3);
        assert_eq!(next["hasMore"], false);
        assert_eq!(next["rows"][0]["title"], "t2");
    }
    #[test]
    fn read_state_round_trips_and_a_missing_row_is_none() {
        let db = Connection::open_in_memory().unwrap();
        let row = record(&db, &input("x")).unwrap();
        let id = row["id"].as_i64().unwrap();
        assert_eq!(set_read(&db, id, true).unwrap().unwrap()["read"], true);
        assert_eq!(set_read(&db, id, false).unwrap().unwrap()["read"], false);
        assert!(set_read(&db, id + 99, true).unwrap().is_none());
        read_all(&db).unwrap();
        assert_eq!(list(&db, None, None).unwrap()["rows"][0]["read"], true);
    }
    #[test]
    fn kinds_follow_the_event() {
        assert_eq!(kind_for_event("spec_review"), "approval");
        assert_eq!(kind_for_event("jira"), "other");
        assert_eq!(kind_for_event("question"), "question");
    }
}
