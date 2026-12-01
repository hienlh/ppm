//! Tables the basic routes add. All `IF NOT EXISTS`, so opening an older database upgrades it in place.
use rusqlite::Connection;

pub fn ensure(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_pins(session_id TEXT PRIMARY KEY, pinned_at TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS session_archive(session_id TEXT PRIMARY KEY, state TEXT NOT NULL CHECK(state IN ('archived','kept')), changed_at TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS session_titles(session_id TEXT PRIMARY KEY, title TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS session_tags(session_id TEXT PRIMARY KEY, tag_id INTEGER NOT NULL REFERENCES project_tags(id) ON DELETE CASCADE, project TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS session_unread(session_id TEXT PRIMARY KEY, count INTEGER NOT NULL, type TEXT, project TEXT, title TEXT);",
    )?;
    if !db.prepare("SELECT 1 FROM pragma_table_info('projects') WHERE name='default_tag_id'")?.exists([])? {
        db.execute_batch("ALTER TABLE projects ADD COLUMN default_tag_id INTEGER REFERENCES project_tags(id) ON DELETE SET NULL;")?;
    }
    Ok(())
}
