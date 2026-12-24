//! One-time data migrations, each recorded by name once it has been decided, instead of being inferred from
//! `user_version`.
//!
//! Two builds of this server numbered their schemas on their own from version 4: the 0.28 line went to 12 and the
//! `rust-rewrite` line to 13, and the numbers 5 to 12 mean different changes in each (on one line 10 is "the release
//! before the unattended budget", on the other "`learn_items.replaces_item`"). The tables and columns are safe to create
//! again on either, but a data migration gated on `version == 10` would run on the wrong database. So the merged schema
//! starts at [`MERGED_SCHEMA_FIRST`], above both, and each data migration is decided once per database and recorded in
//! `schema_once`:
//!
//! - a database at or above [`MERGED_SCHEMA_FIRST`] was made or already upgraded by a merged build: a migration written
//!   for an older line does not apply;
//! - a database below it came from one of the two lines, told apart by [`Line::of`] before any table is created;
//! - the decision (ran, or did not apply) is recorded either way, so a later open never decides again, whatever
//!   `user_version` says by then.
//!
//! A new one-time migration adds a name here and decides from the database's line and version; it never compares
//! `user_version` with a number of its own.
use rusqlite::{params, Connection, OptionalExtension};

/// The first `user_version` of the merged schema, above both lines' numbers (0.28 line: 12, `rust-rewrite`: 13).
pub(crate) const MERGED_SCHEMA_FIRST: i64 = 20;

/// The highest `user_version` the 0.28 line ever wrote.
const LINE_028_LAST: i64 = 12;

/// The table `rust-rewrite` created at its version 6 and the 0.28 line never had: a pre-merge database that holds it
/// was run by a `rust-rewrite` build.
const REWRITE_MARKER_TABLE: &str = "run_outcomes";

/// Which build line a database was last opened by, decided from what it holds before this build creates anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Line {
    /// The 0.28 line (or a database new to every build), at this `user_version`.
    Line028(i64),
    /// The `rust-rewrite` line, at any of its versions.
    Rewrite,
    /// A merged build made or already upgraded it.
    Merged,
}

impl Line {
    /// Must run before `open_new` creates any table: the merged schema creates the marker table on every database.
    pub(crate) fn of(db: &Connection, version: i64) -> rusqlite::Result<Self> {
        if version >= MERGED_SCHEMA_FIRST {
            return Ok(Self::Merged);
        }
        let marked = db
            .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1")?
            .exists([REWRITE_MARKER_TABLE])?;
        // 13 was only ever written by `rust-rewrite`; a database at 5 from it (before the marker) reads as the 0.28
        // line's 5, which decides every migration below the same way it does for that line.
        Ok(if marked || version > LINE_028_LAST { Self::Rewrite } else { Self::Line028(version) })
    }
}

pub(crate) fn ensure_table(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS schema_once(name TEXT PRIMARY KEY, ran INTEGER NOT NULL, at INTEGER NOT NULL);")
}

/// Runs `migrate` when `name` was never decided for this database and `applies`, then records the decision. A
/// migration that fails is not recorded, so the next start tries again.
pub(crate) fn decide<E>(db: &Connection, name: &str, applies: bool, migrate: impl FnOnce() -> Result<(), E>) -> Result<(), E>
where
    E: From<rusqlite::Error>,
{
    let decided = db.query_row("SELECT 1 FROM schema_once WHERE name=?1", [name], |_| Ok(())).optional()?.is_some();
    if decided {
        return Ok(());
    }
    if applies {
        migrate()?;
    }
    db.execute(
        "INSERT OR IGNORE INTO schema_once(name, ran, at) VALUES(?1, ?2, ?3)",
        params![name, applies, jiff::Timestamp::now().as_millisecond()],
    )?;
    Ok(())
}

/// Whether `name` ran on this database (`None`: never decided).
#[cfg(test)]
pub(crate) fn ran(db: &Connection, name: &str) -> Option<bool> {
    db.query_row("SELECT ran FROM schema_once WHERE name=?1", [name], |r| r.get(0)).optional().unwrap()
}

/// Turns a database made by this build into one a pre-merge build of `line` left at `version`: no decisions recorded,
/// and the `rust-rewrite` marker present only for that line. Tests build "older" databases this way.
#[cfg(test)]
pub(crate) fn make_pre_merge(db: &Connection, version: i64, rewrite: bool) {
    db.execute_batch("DROP TABLE IF EXISTS schema_once;").unwrap();
    if rewrite {
        db.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {REWRITE_MARKER_TABLE}(id INTEGER PRIMARY KEY);")).unwrap();
    } else {
        db.execute_batch(&format!("PRAGMA foreign_keys=OFF; DROP TABLE IF EXISTS {REWRITE_MARKER_TABLE}; PRAGMA foreign_keys=ON;"))
            .unwrap();
    }
    db.execute_batch(&format!("PRAGMA user_version={version};")).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        ensure_table(&db).unwrap();
        db
    }

    #[test]
    fn each_line_is_told_apart_before_any_table_is_made() {
        let db = Connection::open_in_memory().unwrap();
        assert_eq!(Line::of(&db, 0).unwrap(), Line::Line028(0));
        assert_eq!(Line::of(&db, 10).unwrap(), Line::Line028(10));
        assert_eq!(Line::of(&db, 12).unwrap(), Line::Line028(12));
        assert_eq!(Line::of(&db, 13).unwrap(), Line::Rewrite, "only rust-rewrite ever wrote 13");
        assert_eq!(Line::of(&db, MERGED_SCHEMA_FIRST).unwrap(), Line::Merged);
        db.execute_batch("CREATE TABLE run_outcomes(id INTEGER PRIMARY KEY);").unwrap();
        assert_eq!(Line::of(&db, 10).unwrap(), Line::Rewrite, "rust-rewrite's 10 is not the 0.28 line's 10");
        assert_eq!(Line::of(&db, MERGED_SCHEMA_FIRST + 3).unwrap(), Line::Merged);
    }

    #[test]
    fn a_migration_is_decided_once_whether_it_ran_or_not() {
        let db = memory_db();
        let mut runs = 0;
        decide::<rusqlite::Error>(&db, "a", true, || {
            runs += 1;
            Ok(())
        })
        .unwrap();
        decide::<rusqlite::Error>(&db, "a", true, || {
            runs += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!((runs, ran(&db, "a")), (1, Some(true)));
        decide::<rusqlite::Error>(&db, "b", false, || panic!("does not apply")).unwrap();
        assert_eq!(ran(&db, "b"), Some(false));
        decide::<rusqlite::Error>(&db, "b", true, || panic!("already decided")).unwrap();
    }

    #[test]
    fn a_failed_migration_is_tried_again() {
        let db = memory_db();
        let failed = decide(&db, "a", true, || Err(rusqlite::Error::InvalidQuery));
        assert!(failed.is_err());
        assert_eq!(ran(&db, "a"), None);
        decide::<rusqlite::Error>(&db, "a", true, || Ok(())).unwrap();
        assert_eq!(ran(&db, "a"), Some(true));
    }
}
