//! The change log behind Undo: one row per setting the PPM Assistant changed, per install or removal, and per undo
//! (`undoes` names the row it put back). Only the Assistant's changes are here — the user's own clicks in Settings
//! are not. A secret never reaches it: the catalog refuses secret keys outright.
//!
//! Every row written is passed to the listeners (Telegram posts its card from there); the caller announces
//! `assistant:settings_changes_changed` on `/ws/global` after a write (`announce`).
use crate::api::Failure;
use crate::Server;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::{LazyLock, Mutex};

pub const RETENTION_DAYS: i64 = 90;
pub const EVENT: &str = "assistant:settings_changes_changed";
const DAY_MS: i64 = 24 * 60 * 60_000;

pub struct NewChange {
    pub session_id: Option<String>,
    /// `ppm` or `telegram`.
    pub origin: &'static str,
    /// `full` (no card), `card` (the user allowed one) or `user` (the user's own Undo button).
    pub approval: &'static str,
    /// `setting`, `install` or `uninstall`.
    pub kind: &'static str,
    pub key: String,
    pub label: String,
    pub before: Value,
    pub after: Value,
    pub before_text: Option<String>,
    pub after_text: Option<String>,
    pub note: Option<String>,
    pub undoes: Option<i64>,
}

type Listener = Box<dyn Fn(&Value) + Send + Sync>;
static LISTENERS: LazyLock<Mutex<Vec<(u64, Listener)>>> = LazyLock::new(Default::default);
static NEXT_LISTENER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Told after every row written, the undo rows included. A listener that panics is skipped. Returns its handle.
pub fn on_change(listener: impl Fn(&Value) + Send + Sync + 'static) -> u64 {
    let id = NEXT_LISTENER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    LISTENERS.lock().unwrap().push((id, Box::new(listener)));
    id
}
pub fn off_change(handle: u64) {
    LISTENERS.lock().unwrap().retain(|(id, _)| *id != handle);
}

fn parse(text: Option<String>) -> Value {
    text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
}
fn json_text(v: &Value) -> Option<String> {
    (!v.is_null()).then(|| v.to_string())
}

fn view(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, i64>("id")?, "at": r.get::<_, i64>("at")?, "sessionId": r.get::<_, Option<String>>("session_id")?,
        "origin": r.get::<_, String>("origin")?, "approval": r.get::<_, String>("approval")?, "kind": r.get::<_, String>("kind")?,
        "key": r.get::<_, String>("key")?, "label": r.get::<_, String>("label")?,
        "before": parse(r.get("before_json")?), "after": parse(r.get("after_json")?),
        "beforeText": r.get::<_, Option<String>>("before_text")?, "afterText": r.get::<_, Option<String>>("after_text")?,
        "note": r.get::<_, Option<String>>("note")?, "undoes": r.get::<_, Option<i64>>("undoes")?,
        "undoneAt": r.get::<_, Option<i64>>("undone_at")?, "undoneBy": r.get::<_, Option<i64>>("undone_by")?,
    }))
}

/// Stores one change, prunes what is past retention, tells the listeners; answers the stored row.
pub fn record(db: &Connection, change: &NewChange, now: i64) -> Result<Value, Failure> {
    db.execute("DELETE FROM assistant_setting_changes WHERE at < ?1", [now - RETENTION_DAYS * DAY_MS])?;
    let id = insert(db, change, now)?;
    let row = get(db, id)?.expect("the row just written");
    for (_, listener) in LISTENERS.lock().unwrap().iter() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(&row)));
    }
    Ok(row)
}

fn insert(db: &Connection, change: &NewChange, now: i64) -> rusqlite::Result<i64> {
    db.execute(
        "INSERT INTO assistant_setting_changes (at, session_id, origin, approval, kind, key, label, before_json, after_json, before_text, after_text, note, undoes) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            now, change.session_id, change.origin, change.approval, change.kind, change.key, change.label, json_text(&change.before), json_text(&change.after),
            change.before_text, change.after_text, change.note, change.undoes
        ],
    )?;
    Ok(db.last_insert_rowid())
}

/// Whether `change` would be stored, without storing it or telling anyone: the insert runs in a transaction that is
/// rolled back. A setting is checked this way before it is written, so a row the table refuses never leaves a change
/// without its history (and its Undo).
pub fn would_record(db: &Connection, change: &NewChange, now: i64) -> Result<(), Failure> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Deferred)?;
    insert(&tx, change, now)?;
    tx.rollback()?;
    Ok(())
}

pub fn get(db: &Connection, id: i64) -> Result<Option<Value>, Failure> {
    Ok(db.query_row("SELECT * FROM assistant_setting_changes WHERE id = ?1", [id], view).optional()?)
}

/// Newest first. `key` narrows to one setting. The limit is held to 1..=500.
pub fn list(db: &Connection, limit: i64, key: Option<&str>) -> Result<Vec<Value>, Failure> {
    let limit = limit.clamp(1, 500);
    let mut stmt = match key {
        Some(_) => db.prepare("SELECT * FROM assistant_setting_changes WHERE key = ?1 ORDER BY id DESC LIMIT ?2")?,
        None => db.prepare("SELECT * FROM assistant_setting_changes ORDER BY id DESC LIMIT ?1")?,
    };
    let rows = match key {
        Some(k) => stmt.query_map(params![k, limit], view)?.collect::<rusqlite::Result<Vec<_>>>()?,
        None => stmt.query_map(params![limit], view)?.collect::<rusqlite::Result<Vec<_>>>()?,
    };
    Ok(rows)
}

/// Claims `id` for an undo about to be written; false when another undo holds or did it.
pub fn claim_undo(db: &Connection, id: i64, now: i64) -> Result<bool, Failure> {
    Ok(db.execute("UPDATE assistant_setting_changes SET undone_at = ?1 WHERE id = ?2 AND undone_at IS NULL", params![now, id])? > 0)
}

/// Gives a claim back after the write failed, so the change can be undone later.
pub fn release_undo(db: &Connection, id: i64) -> Result<(), Failure> {
    db.execute("UPDATE assistant_setting_changes SET undone_at = NULL WHERE id = ?1 AND undone_by IS NULL", [id])?;
    Ok(())
}

/// Marks `id` as undone by row `by`, only if no other undo did it first; false when one did.
pub fn mark_undone(db: &Connection, id: i64, by: i64, now: i64) -> Result<bool, Failure> {
    Ok(db.execute("UPDATE assistant_setting_changes SET undone_at = ?1, undone_by = ?2 WHERE id = ?3 AND undone_by IS NULL", params![now, by, id])? > 0)
}

/// Tells every open PPM the log moved: the Changes tab reads it again.
pub fn announce(s: &Server) {
    let _ = s.events.send(json!({"type": EVENT}).to_string());
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db
    }

    fn change(key: &str, before: Value, after: Value) -> NewChange {
        NewChange {
            session_id: Some("s".into()), origin: "ppm", approval: "full", kind: "setting", key: key.into(), label: "L".into(), before_text: Some("a".into()),
            after_text: Some("b".into()), before, after, note: None, undoes: None,
        }
    }

    #[test]
    fn a_change_round_trips_and_lists_newest_first() {
        let db = scratch();
        let first = record(&db, &change("a", json!(false), json!(true)), 1000).unwrap();
        let second = record(&db, &change("b", json!([1, 2]), json!(null)), 2000).unwrap();
        assert_eq!(first["before"], json!(false));
        assert_eq!(first["after"], json!(true));
        assert_eq!(second["after"], Value::Null);
        assert_eq!(second["undoneAt"], Value::Null);
        let all = list(&db, 100, None).unwrap();
        assert_eq!(all.iter().map(|r| r["key"].as_str().unwrap()).collect::<Vec<_>>(), ["b", "a"]);
        assert_eq!(list(&db, 100, Some("a")).unwrap().len(), 1);
        assert_eq!(list(&db, 0, None).unwrap().len(), 1, "a limit under 1 is held to 1");
    }

    #[test]
    fn rows_past_retention_are_pruned_on_write() {
        let db = scratch();
        record(&db, &change("old", json!(1), json!(2)), 1000).unwrap();
        record(&db, &change("new", json!(1), json!(2)), 1000 + RETENTION_DAYS * DAY_MS + 1).unwrap();
        assert_eq!(list(&db, 100, None).unwrap().len(), 1);
    }

    #[test]
    fn an_undo_is_claimed_once_and_can_be_given_back() {
        let db = scratch();
        let row = record(&db, &change("a", json!(1), json!(2)), 1000).unwrap();
        let id = row["id"].as_i64().unwrap();
        assert!(claim_undo(&db, id, 5).unwrap());
        assert!(!claim_undo(&db, id, 6).unwrap(), "a second press does nothing");
        release_undo(&db, id).unwrap();
        assert!(claim_undo(&db, id, 7).unwrap());
        let undo = record(&db, &NewChange { undoes: Some(id), ..change("a", json!(2), json!(1)) }, 8).unwrap();
        assert!(mark_undone(&db, id, undo["id"].as_i64().unwrap(), 9).unwrap());
        assert!(!mark_undone(&db, id, 99, 10).unwrap());
        release_undo(&db, id).unwrap();
        let after = get(&db, id).unwrap().unwrap();
        assert_eq!(after["undoneBy"], undo["id"], "a claim cannot be released once the undo is marked");
        assert_eq!(after["undoneAt"], 9);
    }

    #[test]
    fn listeners_hear_each_row_and_a_panic_is_skipped() {
        let db = scratch();
        let heard = std::sync::Arc::new(Mutex::new(vec![]));
        let sink = heard.clone();
        let loud = on_change(move |row| sink.lock().unwrap().push(row["key"].as_str().unwrap().to_owned()));
        let broken = on_change(|_| panic!("a listener's own problem"));
        record(&db, &change("heard", json!(1), json!(2)), 1).unwrap();
        off_change(loud);
        off_change(broken);
        record(&db, &change("unheard", json!(1), json!(2)), 2).unwrap();
        // Other tests write rows meanwhile (the listeners are process-wide), so judge only the two keys named here.
        let heard = heard.lock().unwrap();
        assert!(heard.iter().any(|k| k == "heard"));
        assert!(!heard.iter().any(|k| k == "unheard"));
    }
}
