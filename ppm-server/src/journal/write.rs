//! The journal's write path for a chat's tools (`journal-store.ts` of the pinned reference): a chat's line or section is applied to
//! the page as it stands, in one transaction that bumps the revision and keeps a history row holding the body it replaced, so a chat
//! can never overwrite what the user wrote and every change can be undone from the page's history.
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;

/// Largest page the store keeps (UTF-16 units, as the reference counts).
pub(crate) const MAX_BODY_CHARS: usize = 200_000;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Page {
    pub body: String,
    pub revision: i64,
}

fn current(db: &Connection, key: &str, day: &str) -> rusqlite::Result<Option<Page>> {
    db.query_row("SELECT body,revision FROM journal_pages WHERE project=? AND day=?", [key, day], |r| Ok(Page { body: r.get(0)?, revision: r.get(1)? })).optional()
}

/// One change: `next` gets the body as it stands ("" for no page) and answers the new one. An unchanged body writes nothing and is
/// answered as the page stands. The `bool` says whether something was written.
pub(crate) fn change(db: &mut Connection, key: &str, day: &str, actor: &Value, kind: &str, next: impl FnOnce(&str) -> String) -> Result<(Option<Page>, bool), String> {
    let e = |e: rusqlite::Error| e.to_string();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(e)?;
    let before = current(&tx, key, day).map_err(e)?;
    let revision = before.as_ref().map_or(0, |p| p.revision);
    let previous = before.as_ref().map_or("", |p| p.body.as_str());
    let body = next(previous);
    if body.encode_utf16().count() > MAX_BODY_CHARS {
        return Err(format!("A journal page holds at most {MAX_BODY_CHARS} characters."));
    }
    if body == previous {
        return Ok((before, false));
    }
    let at = jiff::Timestamp::now().as_millisecond();
    let actor = actor.to_string();
    tx.execute(
        "INSERT INTO journal_pages VALUES(?,?,?,?,?,?) ON CONFLICT(project,day) DO UPDATE SET body=excluded.body,revision=excluded.revision,updated=excluded.updated,actor=excluded.actor",
        params![key, day, body, revision + 1, at, actor],
    )
    .map_err(e)?;
    tx.execute("INSERT INTO journal_history(project,day,previous,revision,at,actor,kind,undo_of) VALUES(?,?,?,?,?,?,?,NULL)", params![key, day, previous, revision + 1, at, actor, kind]).map_err(e)?;
    tx.commit().map_err(e)?;
    Ok((Some(Page { body, revision: revision + 1 }), true))
}

/// Pages of one project between two days, inclusive, oldest first.
pub(crate) fn read_range(db: &Connection, key: &str, from: &str, to: &str) -> rusqlite::Result<Vec<(String, Page)>> {
    let mut q = db.prepare("SELECT day,body,revision FROM journal_pages WHERE project=? AND day>=? AND day<=? AND body<>'' ORDER BY day")?;
    let rows = q.query_map([key, from, to], |r| Ok((r.get::<_, String>(0)?, Page { body: r.get(1)?, revision: r.get(2)? })))?;
    rows.collect()
}

/// Every page of one day (the project's key and the page), ordered by key.
pub(crate) fn read_day(db: &Connection, day: &str) -> rusqlite::Result<Vec<(String, Page)>> {
    let mut q = db.prepare("SELECT project,body,revision FROM journal_pages WHERE day=? AND body<>'' ORDER BY project")?;
    let rows = q.query_map([day], |r| Ok((r.get::<_, String>(0)?, Page { body: r.get(1)?, revision: r.get(2)? })))?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE journal_pages(project TEXT NOT NULL,day TEXT NOT NULL,body TEXT NOT NULL,revision INTEGER NOT NULL,updated INTEGER NOT NULL,actor TEXT NOT NULL,PRIMARY KEY(project,day));
             CREATE TABLE journal_history(id INTEGER PRIMARY KEY,project TEXT NOT NULL,day TEXT NOT NULL,previous TEXT NOT NULL,revision INTEGER NOT NULL,at INTEGER NOT NULL,actor TEXT NOT NULL,kind TEXT NOT NULL,undo_of INTEGER,undone_by INTEGER);",
        )
        .unwrap();
        db
    }

    #[test]
    fn a_change_bumps_the_revision_keeps_the_old_body_and_an_unchanged_page_writes_nothing() {
        let mut db = db();
        let actor = serde_json::json!({"kind":"chat","label":"Chat","sessionId":"s1"});
        let (page, changed) = change(&mut db, "/p", "2026-12-01", &actor, "append", |prev| format!("{prev}one")).unwrap();
        assert_eq!((page.unwrap(), changed), (Page { body: "one".into(), revision: 1 }, true));
        let (page, changed) = change(&mut db, "/p", "2026-12-01", &actor, "section", |prev| prev.to_owned()).unwrap();
        assert_eq!((page.unwrap().revision, changed), (1, false));
        change(&mut db, "/p", "2026-12-01", &actor, "section", |_| "two".into()).unwrap();
        let history: Vec<(String, i64, String)> = db.prepare("SELECT previous,revision,kind FROM journal_history ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(history, vec![("".into(), 1, "append".into()), ("one".into(), 2, "section".into())]);
        assert_eq!(read_range(&db, "/p", "2026-12-01", "2026-12-02").unwrap().len(), 1);
        assert!(change(&mut db, "/p", "2026-12-02", &actor, "append", |_| "x".repeat(MAX_BODY_CHARS + 1)).unwrap_err().contains("at most 200000"));
    }
}
