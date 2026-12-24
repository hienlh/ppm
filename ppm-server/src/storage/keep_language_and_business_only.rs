//! The 0.28 line's version 12 (decided once by name since the merged schema, `storage::once`): two choices that used
//! to be built in for everyone become settings, and a database that ran an earlier build keeps what it ran on.
//!
//! - Voice recordings were sent as Vietnamese (`vi`) whenever the browser or Telegram named no language. New installs
//!   now follow the browser's language (and let Whisper detect it on the server and Telegram), so an existing database
//!   that has not chosen a language gets `vi` written out as its own choice.
//! - A Codex fallback was refused for any project whose name contained "nxsys" unless the account was a Business or
//!   Team one. That rule is now the per-project flag `codexBusinessOnly`, off unless set, so each existing project whose
//!   name contains "nxsys" gets the flag turned on where it has not set it.
//!
//! A value the database already stores is never touched, and a new database (`user_version` 0) keeps the new defaults.
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};

/// The `user_version` this migration brings a database to.
pub(super) const TO_VERSION: i64 = 12;

/// Whether a database opened at `version` ran an earlier build and so keeps the old behaviour.
pub(super) fn applies(version: i64) -> bool {
    (1..TO_VERSION).contains(&version)
}

/// Both changes in one transaction: a failure leaves the database as it was. `storage::run_once_migrations` decides the
/// two halves apart (a `rust-rewrite` database needs only the first), so this pair is kept for the tests below.
#[cfg(test)]
pub(super) fn keep(db: &Connection) -> rusqlite::Result<()> {
    let tx = db.unchecked_transaction()?;
    keep_voice_language(&tx)?;
    keep_business_only(&tx)?;
    tx.commit()
}

/// Writes `language: "vi"` into the Voice Input row unless it names a valid language. A missing row is created with
/// just that key: every other Voice Input value reads as its default from a row that does not name it. Also run for a
/// PPM 0.27 database `ppm start` imports (`import::build_db`): 0.27 listened for Vietnamese by default too, and an
/// imported database starts at the current version, so the migration above never sees it.
pub(crate) fn keep_voice_language(db: &Connection) -> rusqlite::Result<()> {
    let stored: Option<String> = db.query_row("SELECT value FROM settings WHERE key='voice_message'", [], |r| r.get(0)).optional()?;
    let mut row = match stored {
        None => Map::new(),
        Some(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(o)) => o,
            // Not an object: nothing of its own to keep, and nothing safe to rewrite.
            _ => return Ok(()),
        },
    };
    if row.get("language").and_then(Value::as_str).is_some_and(crate::voice_settings::valid_language) {
        return Ok(());
    }
    row.insert("language".into(), json!("vi"));
    db.execute(
        "INSERT INTO settings(key,value) VALUES('voice_message',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [Value::Object(row).to_string()],
    )?;
    Ok(())
}

/// Turns `codexBusinessOnly` on for each project whose name contains "nxsys" (any case) that has not set it.
pub(super) fn keep_business_only(db: &Connection) -> rusqlite::Result<()> {
    let names: Vec<String> = db
        .prepare("SELECT name FROM projects WHERE lower(name) LIKE '%nxsys%'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for name in names {
        let stored: Option<String> = db.query_row("SELECT extra FROM project_settings WHERE name=?1", [&name], |r| r.get(0)).optional()?;
        let mut extra = match stored {
            None => Map::new(),
            Some(raw) => match serde_json::from_str::<Value>(&raw) {
                Ok(Value::Object(o)) => o,
                _ => continue,
            },
        };
        if extra.contains_key(crate::accounts::codex_fallback::BUSINESS_ONLY) {
            continue;
        }
        extra.insert(crate::accounts::codex_fallback::BUSINESS_ONLY.into(), json!(true));
        db.execute(
            "INSERT INTO project_settings(name,extra) VALUES(?1,?2) ON CONFLICT(name) DO UPDATE SET extra=excluded.extra",
            rusqlite::params![name, Value::Object(extra).to_string()],
        )?;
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
    fn extra(db: &Connection, project: &str) -> Option<Value> {
        db.query_row("SELECT extra FROM project_settings WHERE name=?1", [project], |r| r.get::<_, String>(0)).optional().unwrap().map(|raw| serde_json::from_str(&raw).unwrap())
    }
    fn project(db: &Connection, name: &str, path: &str) {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES(?1,?2,0)", [name, path]).unwrap();
    }

    /// A database that last ran at `version` with an Nxsys project (fallback list set), a second Nxsys project with
    /// nothing set, an ordinary project, and a Voice Input row that names no language.
    fn database_at(dir: &std::path::Path, version: i64) {
        let db = open_known(dir, None).unwrap();
        project(&db, "Nxsys", "/fixture/nxsys");
        project(&db, "nxsys-backend", "/fixture/nxsys-backend");
        project(&db, "ppm", "/fixture/ppm");
        db.execute("INSERT INTO project_settings(name,extra) VALUES('Nxsys','{\"codexFallbackAccounts\":[\"work\"]}')", []).unwrap();
        db.execute("INSERT INTO settings(key,value) VALUES('voice_message','{\"enabled\":true,\"words\":[\"PPM\"]}')", []).unwrap();
        crate::storage::once::make_pre_merge(&db, version, false);
    }

    #[test]
    fn an_existing_database_keeps_vietnamese_recordings_and_business_only_nxsys_projects() {
        let dir = tempfile::tempdir().unwrap();
        database_at(dir.path(), TO_VERSION - 1);
        let db = open_known(dir.path(), None).unwrap();
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let voice = setting(&db, "voice_message").unwrap();
        assert_eq!(voice["language"], json!("vi"));
        assert_eq!((voice["enabled"].clone(), voice["words"].clone()), (json!(true), json!(["PPM"])), "the rest of the row is untouched");
        let nxsys = extra(&db, "Nxsys").unwrap();
        assert_eq!((nxsys["codexBusinessOnly"].clone(), nxsys["codexFallbackAccounts"].clone()), (json!(true), json!(["work"])));
        assert_eq!(extra(&db, "nxsys-backend").unwrap()["codexBusinessOnly"], json!(true), "a project with no row gets one");
        assert!(extra(&db, "ppm").is_none(), "an ordinary project gets nothing");
        assert!(crate::accounts::codex_fallback::business_only(&db, "Nxsys"));
        assert!(!crate::accounts::codex_fallback::business_only(&db, "ppm"));
        assert_eq!(crate::voice_settings::chosen_language(&crate::voice_settings::read_config(&db)), Some("vi"));
        // Opened again at the current version: a change made since stays.
        db.execute("UPDATE settings SET value='{\"language\":\"en\"}' WHERE key='voice_message'", []).unwrap();
        db.execute("UPDATE project_settings SET extra='{\"codexBusinessOnly\":false}' WHERE name='Nxsys'", []).unwrap();
        drop(db);
        let db = open_known(dir.path(), None).unwrap();
        assert_eq!(setting(&db, "voice_message").unwrap()["language"], json!("en"));
        assert_eq!(extra(&db, "Nxsys").unwrap()["codexBusinessOnly"], json!(false));
    }

    #[test]
    fn a_language_or_flag_the_database_already_stores_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        database_at(dir.path(), TO_VERSION - 1);
        {
            let db = open_known(dir.path(), None).unwrap();
            db.execute("UPDATE settings SET value='{\"language\":\"auto\"}' WHERE key='voice_message'", []).unwrap();
            db.execute("UPDATE project_settings SET extra='{\"codexBusinessOnly\":false}' WHERE name='Nxsys'", []).unwrap();
            db.execute_batch(&format!("PRAGMA user_version={};", TO_VERSION - 1)).unwrap();
        }
        let db = open_known(dir.path(), None).unwrap();
        assert_eq!(setting(&db, "voice_message").unwrap()["language"], json!("auto"));
        assert_eq!(extra(&db, "Nxsys").unwrap()["codexBusinessOnly"], json!(false));
    }

    #[test]
    fn an_existing_database_with_no_voice_row_gets_one_naming_only_the_language() {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = open_known(dir.path(), None).unwrap();
            crate::storage::once::make_pre_merge(&db, 10, false);
        }
        let db = open_known(dir.path(), None).unwrap();
        assert_eq!(setting(&db, "voice_message").unwrap(), json!({"language": "vi"}));
    }

    /// A `rust-rewrite` database (its marker table, at one of its own versions) ran with `vi` recordings and fixed 15/10 GB
    /// memory floors, and keeps them. It never had the Nxsys rule, and is given the flag as an existing 0.28-line
    /// database is: the rule is the user's own, the same on every machine.
    #[test]
    fn a_rust_rewrite_database_keeps_vietnamese_and_its_floors_and_gets_business_only_nxsys() {
        for version in [10, 13] {
            let dir = tempfile::tempdir().unwrap();
            {
                let db = open_known(dir.path(), None).unwrap();
                project(&db, "Nxsys", "/fixture/nxsys");
                db.execute("INSERT INTO settings(key,value) VALUES('ai','{}')", []).unwrap();
                crate::storage::once::make_pre_merge(&db, version, true);
            }
            let db = open_known(dir.path(), None).unwrap();
            assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), SCHEMA_VERSION);
            assert_eq!(setting(&db, "voice_message").unwrap()["language"], json!("vi"), "version {version}");
            assert_eq!(extra(&db, "Nxsys").unwrap()["codexBusinessOnly"], json!(true), "version {version}");
            let ai = setting(&db, "ai").unwrap();
            assert_eq!((ai["memory_warn_free_gb"].as_f64(), ai["memory_block_free_gb"].as_f64()), (Some(15.0), Some(10.0)));
        }
    }

    /// The 0.28.0 release's databases are at 12: none of these migrations runs, and once decided, a lowered
    /// `user_version` does not make one run later.
    #[test]
    fn a_0_28_0_database_runs_none_and_a_decided_database_never_decides_again() {
        let dir = tempfile::tempdir().unwrap();
        database_at(dir.path(), TO_VERSION);
        {
            let db = open_known(dir.path(), None).unwrap();
            assert!(setting(&db, "voice_message").unwrap().get("language").is_none());
            assert!(extra(&db, "Nxsys").unwrap().get("codexBusinessOnly").is_none());
            db.execute_batch("PRAGMA user_version=11;").unwrap();
        }
        let db = open_known(dir.path(), None).unwrap();
        assert!(setting(&db, "voice_message").unwrap().get("language").is_none(), "decided at 12, not again at 11");
        assert_eq!(crate::storage::once::ran(&db, "keep_voice_language"), Some(false));
    }

    #[test]
    fn a_new_database_keeps_the_new_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_known(dir.path(), None).unwrap();
        assert!(setting(&db, "voice_message").is_none());
        project(&db, "Nxsys", "/fixture/nxsys");
        assert!(!crate::accounts::codex_fallback::business_only(&db, "Nxsys"), "a name alone restricts nothing");
        assert_eq!(crate::voice_settings::chosen_language(&crate::voice_settings::read_config(&db)), None);
    }

    #[test]
    fn rows_that_are_not_objects_are_left_alone() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
             CREATE TABLE projects(name TEXT PRIMARY KEY, path TEXT, sort_order INTEGER);
             CREATE TABLE project_settings(name TEXT PRIMARY KEY, extra TEXT NOT NULL);
             INSERT INTO settings VALUES('voice_message','[1]');
             INSERT INTO projects VALUES('Nxsys','/n',0);
             INSERT INTO project_settings VALUES('Nxsys','not json');",
        )
        .unwrap();
        keep(&db).unwrap();
        assert_eq!(setting(&db, "voice_message").unwrap(), json!([1]));
        let raw: String = db.query_row("SELECT extra FROM project_settings WHERE name='Nxsys'", [], |r| r.get(0)).unwrap();
        assert_eq!(raw, "not json");
    }
}
