//! Version 11: what a database was doing under the release it came from stays what it is doing.
//!
//! Two defaults changed for everyone else: the Assistant's unattended-send budget is on, and the memory guard's
//! free-memory floors scale with the machine. A database at version 10 had run a build in which the budget was off and
//! the floors were a fixed 15 GB (warn) and 10 GB (hold heavy commands), so those are written out as its own settings
//! once, and from then on it is the stored value that decides. A value the database already stores is never touched,
//! and a database from any other version (or a new one) keeps the new defaults.
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

/// The `user_version` whose databases this applies to.
pub(super) const FROM_VERSION: i64 = 10;

/// Writes out the values a version-10 database was running on, where it has no value of its own.
pub(super) fn keep(db: &Connection) -> rusqlite::Result<()> {
    fill(db, "assistant", &[("unattended_budget", json!(false))])?;
    fill(db, "ai", &[("memory_warn_free_gb", json!(15)), ("memory_block_free_gb", json!(10))])
}

/// Adds each `(key, value)` to the JSON object stored in the `settings` row `row` when the object has no such key.
/// A row that is missing, is not JSON, or is not an object is left as it is: there is nothing of its own to keep.
fn fill(db: &Connection, row: &str, wanted: &[(&str, Value)]) -> rusqlite::Result<()> {
    let stored: Option<String> = db.query_row("SELECT value FROM settings WHERE key=?1", [row], |r| r.get(0)).optional()?;
    let Some(mut value) = stored.and_then(|raw| serde_json::from_str::<Value>(&raw).ok()) else {
        return Ok(());
    };
    let Some(object) = value.as_object_mut() else {
        return Ok(());
    };
    let mut changed = false;
    for (key, v) in wanted {
        if !object.contains_key(*key) {
            object.insert((*key).to_owned(), v.clone());
            changed = true;
        }
    }
    if changed {
        db.execute("UPDATE settings SET value=?2 WHERE key=?1", rusqlite::params![row, value.to_string()])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{open_known, SCHEMA_VERSION};

    fn setting(db: &Connection, key: &str) -> Option<Value> {
        db.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get::<_, String>(0)).optional().unwrap().map(|raw| serde_json::from_str(&raw).unwrap())
    }

    fn put(db: &Connection, key: &str, value: Value) {
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)", rusqlite::params![key, value.to_string()]).unwrap();
    }

    /// A database that last ran at `version`, with an Assistant row and an AI row that name neither setting.
    fn database_at(dir: &std::path::Path, version: i64) {
        let db = open_known(dir, None).unwrap();
        put(&db, "assistant", json!({"instructions": "mine", "quiet_hours": {"enabled": true}}));
        put(&db, "ai", json!({"default_provider": "claude"}));
        db.execute_batch(&format!("PRAGMA user_version={version};")).unwrap();
    }

    #[test]
    fn a_version_10_database_keeps_the_budget_off_and_the_floors_it_ran_on() {
        let dir = tempfile::tempdir().unwrap();
        database_at(dir.path(), FROM_VERSION);
        let db = open_known(dir.path(), None).unwrap();
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let assistant = setting(&db, "assistant").unwrap();
        assert_eq!(assistant["unattended_budget"], json!(false));
        assert_eq!(assistant["instructions"], json!("mine"), "the rest of the row is untouched");
        let ai = setting(&db, "ai").unwrap();
        assert_eq!((ai["memory_warn_free_gb"].as_f64(), ai["memory_block_free_gb"].as_f64()), (Some(15.0), Some(10.0)));
        assert_eq!(ai["default_provider"], json!("claude"));
        // Opened again at the current version: nothing is written a second time, and a change made since stays.
        put(&db, "assistant", json!({"unattended_budget": true}));
        drop(db);
        let db = open_known(dir.path(), None).unwrap();
        assert_eq!(setting(&db, "assistant").unwrap()["unattended_budget"], json!(true));
    }

    #[test]
    fn a_value_the_database_already_stores_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        database_at(dir.path(), FROM_VERSION);
        {
            let db = open_known(dir.path(), None).unwrap();
            put(&db, "assistant", json!({"unattended_budget": true}));
            put(&db, "ai", json!({"memory_warn_free_gb": 20, "memory_block_free_gb": 0}));
            db.execute_batch(&format!("PRAGMA user_version={FROM_VERSION};")).unwrap();
        }
        let db = open_known(dir.path(), None).unwrap();
        assert_eq!(setting(&db, "assistant").unwrap()["unattended_budget"], json!(true));
        let ai = setting(&db, "ai").unwrap();
        assert_eq!((ai["memory_warn_free_gb"].as_f64(), ai["memory_block_free_gb"].as_f64()), (Some(20.0), Some(0.0)));
    }

    #[test]
    fn a_database_from_any_other_version_keeps_the_new_defaults() {
        for version in [0, 5, 9] {
            let dir = tempfile::tempdir().unwrap();
            database_at(dir.path(), version);
            let db = open_known(dir.path(), None).unwrap();
            assert!(setting(&db, "assistant").unwrap().get("unattended_budget").is_none(), "version {version}");
            assert!(setting(&db, "ai").unwrap().get("memory_block_free_gb").is_none(), "version {version}");
        }
        // A new database has no such rows, and none are made.
        let dir = tempfile::tempdir().unwrap();
        let db = open_known(dir.path(), None).unwrap();
        assert!(setting(&db, "assistant").is_none() && setting(&db, "ai").is_none());
    }

    #[test]
    fn rows_that_are_missing_or_not_objects_are_left_alone() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);").unwrap();
        keep(&db).unwrap();
        assert!(setting(&db, "assistant").is_none() && setting(&db, "ai").is_none(), "no row is created");
        db.execute("INSERT INTO settings(key,value) VALUES('assistant','not json'),('ai','[1,2]')", []).unwrap();
        keep(&db).unwrap();
        let raw: String = db.query_row("SELECT value FROM settings WHERE key='assistant'", [], |r| r.get(0)).unwrap();
        assert_eq!(raw, "not json");
        assert_eq!(setting(&db, "ai").unwrap(), json!([1, 2]));
    }
}
