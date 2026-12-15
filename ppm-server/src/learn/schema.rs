//! Schema 7 (ppm/154 phase B): what PPM learned (`learn_items`), what learning spent (`learn_spend`), and the `lesson`
//! card kind. Every step is safe to run again: the tables are `IF NOT EXISTS`, and the card table is rebuilt only while
//! its recorded SQL lacks the kind.

use rusqlite::Connection;

pub(crate) fn ensure(db: &Connection) -> rusqlite::Result<()> {
    for sql in [
        "CREATE TABLE IF NOT EXISTS learn_items(
           id TEXT PRIMARY KEY,
           project TEXT NOT NULL,
           scope_kind TEXT NOT NULL,
           scope_id TEXT NOT NULL,
           target TEXT NOT NULL CHECK (target IN ('memory','agent_rules','project_rules')),
           target_ref TEXT,
           cue TEXT,
           cue_hash TEXT NOT NULL,
           lesson TEXT,
           evidence TEXT,
           confidence TEXT,
           status TEXT NOT NULL CHECK (status IN ('proposed','blocked','adopted','rejected','retired','superseded')),
           lint_json TEXT,
           card_id TEXT,
           base_revision TEXT,
           adopted_ref TEXT,
           locked INTEGER NOT NULL DEFAULT 0,
           source_session TEXT,
           source_turns_json TEXT,
           created_at INTEGER NOT NULL,
           decided_at INTEGER,
           retired_at INTEGER,
           retire_reason TEXT,
           cost_usd REAL)",
        "CREATE INDEX IF NOT EXISTS idx_learn_items_project ON learn_items(project, status)",
        "CREATE INDEX IF NOT EXISTS idx_learn_items_cue ON learn_items(project, cue_hash)",
        "CREATE INDEX IF NOT EXISTS idx_learn_items_session ON learn_items(source_session, created_at)",
        "CREATE TABLE IF NOT EXISTS learn_spend(day TEXT PRIMARY KEY, usd REAL NOT NULL DEFAULT 0, calls INTEGER NOT NULL DEFAULT 0)",
        // One row per project: answers in a row that were NO_ENTRY or Not useful, for the back-off.
        "CREATE TABLE IF NOT EXISTS learn_backoff(project TEXT PRIMARY KEY, misses INTEGER NOT NULL DEFAULT 0, skipped INTEGER NOT NULL DEFAULT 0)",
        // When each chat was last reviewed: one review per chat per 6 h.
        "CREATE TABLE IF NOT EXISTS learn_reviews(session_id TEXT PRIMARY KEY, at INTEGER NOT NULL)",
    ] {
        db.execute(sql, [])?;
    }
    allow_lesson_cards(db)
}

/// Schema 10 (ppm/154 phase D). Each column is added only when missing, so the step is safe to run again.
pub(crate) fn ensure_d(db: &Connection) -> rusqlite::Result<()> {
    // The lesson in force a new one corrects ("fix in place").
    add_column(db, "learn_items", "replaces_item", "TEXT")?;
    // A lesson kept in a project skill: the skill's name, its SKILL.md, and for a fix the exact text it replaces.
    add_column(db, "learn_items", "skill", "TEXT")?;
    add_column(db, "learn_items", "skill_path", "TEXT")?;
    add_column(db, "learn_items", "patch_old", "TEXT")?;
    rebuild_check(db, "learn_items", "'skill'", OLD_TARGETS, NEW_TARGETS)?;
    // The ledger: every change to what PPM learned, its before and after, each with its own Undo.
    for sql in [
        "CREATE TABLE IF NOT EXISTS learn_ledger(
           id INTEGER PRIMARY KEY,
           item_id TEXT NOT NULL,
           project TEXT NOT NULL,
           at INTEGER NOT NULL,
           by TEXT NOT NULL,
           action TEXT NOT NULL,
           place TEXT NOT NULL,
           before_json TEXT,
           after_json TEXT,
           undone_at INTEGER
         )",
        "CREATE INDEX IF NOT EXISTS idx_learn_ledger_project ON learn_ledger(project, at)",
        "CREATE INDEX IF NOT EXISTS idx_learn_ledger_item ON learn_ledger(item_id, id)",
    ] {
        db.execute(sql, [])?;
    }
    // One "Lessons today" card a day, whatever races (`daily::refresh` reads and writes in one transaction already).
    // A database that somehow holds two already keeps working without it.
    if let Err(e) = db.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_assistant_cards_daily_day ON assistant_cards(json_extract(payload_json,'$.daily.day'))
         WHERE kind='lesson' AND json_extract(payload_json,'$.daily.day') IS NOT NULL",
        [],
    ) {
        log_warn!("learn", "one daily card a day is not enforced by an index: {e}");
    }
    Ok(())
}

const OLD_TARGETS: &str = "'memory','agent_rules','project_rules'))";
const NEW_TARGETS: &str = "'memory','agent_rules','project_rules','skill'))";

fn add_column(db: &Connection, table: &str, column: &str, decl: &str) -> rusqlite::Result<()> {
    let present: bool = db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name=?1)"),
        [column],
        |r| r.get(0),
    )?;
    if !present {
        db.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"), [])?;
    }
    Ok(())
}

const OLD_KINDS: &str = "'rules_change','budget'))";
const NEW_KINDS: &str = "'rules_change','budget','lesson'))";

/// `assistant_cards.kind` is a CHECK list, so a new kind means rebuilding the table: from its own recorded SQL with
/// only that list replaced (a column a later step added is carried over), its indexes and triggers put back. Foreign
/// keys are switched off before `BEGIN` (the pragma is a no-op inside a transaction), read back, and restored after.
pub(crate) fn allow_lesson_cards(db: &Connection) -> rusqlite::Result<()> {
    rebuild_check(db, "assistant_cards", "'lesson'", OLD_KINDS, NEW_KINDS)
}

/// Rebuilds `table` with the CHECK list `old` replaced by `new`, unless its recorded SQL already names `done`.
fn rebuild_check(db: &Connection, table: &str, done: &str, old: &str, new: &str) -> rusqlite::Result<()> {
    let sql: Option<String> = db
        .query_row("SELECT sql FROM sqlite_schema WHERE type='table' AND name=?1", [table], |r| r.get(0))
        .ok();
    let Some(sql) = sql else { return Ok(()) };
    if sql.contains(done) {
        return Ok(());
    }
    if !sql.contains(old) {
        // A list this step does not know: leave it rather than guess, and say so.
        log_warn!("learn", "{table} has an unexpected CHECK list; it is left as it is");
        return Ok(());
    }
    let fk: bool = db.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
    db.execute_batch("PRAGMA foreign_keys=OFF")?;
    if db.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, bool>(0))? {
        // A caller's transaction kept it on: rebuilding now could cascade deletes.
        return Err(rusqlite::Error::InvalidParameterName(format!("{table} rebuild needs foreign keys off")));
    }
    let result = (|| {
        db.execute_batch("PRAGMA legacy_alter_table=ON; BEGIN IMMEDIATE")?;
        let objects = db
            .prepare("SELECT sql FROM sqlite_schema WHERE tbl_name=?1 AND type IN ('trigger','index') AND sql IS NOT NULL")?
            .query_map([table], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next = format!("{table}_rebuilt");
        let create = sql.replacen(table, &next, 1).replace(old, new);
        db.execute_batch(&create)?;
        db.execute_batch(&format!(
            "INSERT INTO {next} SELECT * FROM {table};
             DROP TABLE {table};
             ALTER TABLE {next} RENAME TO {table};"
        ))?;
        for o in objects {
            db.execute_batch(&o)?;
        }
        db.execute_batch("COMMIT")
    })();
    if result.is_err() {
        let _ = db.execute_batch("ROLLBACK");
    }
    db.execute_batch("PRAGMA legacy_alter_table=OFF")?;
    if fk {
        db.execute_batch("PRAGMA foreign_keys=ON")?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_table_is_rebuilt_once_keeping_rows_indexes_and_added_columns() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        // The table as schema 6 has it (the CHECK list from `assistant/schema.sql` before `lesson`), with the column a
        // later step added.
        db.execute_batch(
            "CREATE TABLE assistant_cards (
               id TEXT PRIMARY KEY,
               kind TEXT NOT NULL CHECK (kind IN ('needs_decision','urgent','approval','question','done','failed','digest','rules_note','rules_change','budget')),
               title TEXT NOT NULL, status TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
             ALTER TABLE assistant_cards ADD COLUMN outbound_error TEXT;
             CREATE INDEX idx_assistant_cards_open ON assistant_cards(status, kind);
             INSERT INTO assistant_cards VALUES('c1','budget','Over budget','open',1,1,'boom');",
        )
        .unwrap();
        assert!(db.execute("INSERT INTO assistant_cards VALUES('c2','lesson','L','open',1,1,NULL)", []).is_err());
        ensure(&db).unwrap();
        db.execute("INSERT INTO assistant_cards VALUES('c2','lesson','L','open',1,1,NULL)", []).unwrap();
        let kept: String = db.query_row("SELECT outbound_error FROM assistant_cards WHERE id='c1'", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, "boom");
        let index: i64 = db.query_row("SELECT count(*) FROM sqlite_schema WHERE name='idx_assistant_cards_open'", [], |r| r.get(0)).unwrap();
        assert_eq!(index, 1);
        assert!(db.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, bool>(0)).unwrap(), "foreign keys back on");
        assert!(db.execute("INSERT INTO assistant_cards VALUES('c3','nope','x','open',1,1,NULL)", []).is_err(), "the CHECK still holds");
        ensure(&db).unwrap(); // a second run changes nothing
        let rows: i64 = db.query_row("SELECT count(*) FROM assistant_cards", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 2);
    }

    /// Schema 10 lets a lesson be kept in a skill: the target list is rebuilt once, keeping rows and added columns.
    #[test]
    fn learn_items_take_the_skill_target_once_rebuilt() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        db.execute(
            "INSERT INTO learn_items(id,project,scope_kind,scope_id,target,cue_hash,status,created_at,skill,skill_path)
             VALUES('li-1','p','project','p','skill','h','proposed',1,'deploy','/p/.claude/skills/deploy/SKILL.md')",
            [],
        )
        .unwrap();
        ensure_d(&db).unwrap(); // a second run changes nothing
        let skill: String = db.query_row("SELECT skill FROM learn_items WHERE id='li-1'", [], |r| r.get(0)).unwrap();
        assert_eq!(skill, "deploy");
        assert!(db.execute("INSERT INTO learn_items(id,project,scope_kind,scope_id,target,cue_hash,status,created_at) VALUES('li-2','p','project','p','nowhere','h','proposed',1)", []).is_err());
        let index: i64 = db.query_row("SELECT count(*) FROM sqlite_schema WHERE name='idx_learn_items_cue'", [], |r| r.get(0)).unwrap();
        assert_eq!(index, 1, "indexes put back");
    }

    #[test]
    fn a_fresh_database_takes_lesson_cards() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        let sql: String = db.query_row("SELECT sql FROM sqlite_schema WHERE name='assistant_cards'", [], |r| r.get(0)).unwrap();
        assert!(sql.contains("'lesson'"));
        let v: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, crate::storage::SCHEMA_VERSION);
    }
}
