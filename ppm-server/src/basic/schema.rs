//! Tables the basic routes add. All `IF NOT EXISTS`, so opening an older database upgrades it in place.
use rusqlite::Connection;

pub fn ensure(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_pins(session_id TEXT PRIMARY KEY, pinned_at TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS session_archive(session_id TEXT PRIMARY KEY, state TEXT NOT NULL CHECK(state IN ('archived','kept')), changed_at TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS session_titles(session_id TEXT PRIMARY KEY, title TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS session_tags(session_id TEXT PRIMARY KEY, tag_id INTEGER NOT NULL REFERENCES project_tags(id) ON DELETE CASCADE, project TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS session_unread(session_id TEXT PRIMARY KEY, count INTEGER NOT NULL, type TEXT, project TEXT, title TEXT);
         CREATE TABLE IF NOT EXISTS approval_rules(id TEXT PRIMARY KEY, project_key TEXT NOT NULL, project_name TEXT NOT NULL, kind TEXT NOT NULL, pattern TEXT NOT NULL, label TEXT NOT NULL, created_at INTEGER NOT NULL, created_via TEXT NOT NULL, last_used_at INTEGER, use_count INTEGER NOT NULL DEFAULT 0, UNIQUE(project_key, kind, pattern));
         CREATE TABLE IF NOT EXISTS approval_pattern_tallies(project_key TEXT NOT NULL, kind TEXT NOT NULL, pattern TEXT NOT NULL, approvals INTEGER NOT NULL DEFAULT 0, last_at INTEGER NOT NULL, PRIMARY KEY(project_key, kind, pattern));",
    )?;
    if !db.prepare("SELECT 1 FROM pragma_table_info('projects') WHERE name='default_tag_id'")?.exists([])? {
        db.execute_batch("ALTER TABLE projects ADD COLUMN default_tag_id INTEGER REFERENCES project_tags(id) ON DELETE SET NULL;")?;
    }
    Ok(())
}
