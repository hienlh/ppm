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
         CREATE TABLE IF NOT EXISTS approval_rules_removed(id TEXT PRIMARY KEY, project_key TEXT NOT NULL, project_name TEXT NOT NULL, kind TEXT NOT NULL, pattern TEXT NOT NULL, label TEXT NOT NULL, created_at INTEGER NOT NULL, created_via TEXT NOT NULL, last_used_at INTEGER, use_count INTEGER NOT NULL DEFAULT 0, removed_at INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS turn_usage(id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, model TEXT, input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0, cache_read_tokens INTEGER NOT NULL DEFAULT 0, cache_write_tokens INTEGER NOT NULL DEFAULT 0, context_window INTEGER, cost_usd REAL, cold_start INTEGER NOT NULL DEFAULT 0, cold_reason TEXT, account_id TEXT, account_label TEXT, context_tokens INTEGER, cache_ttl_ms INTEGER, compacted_at INTEGER, recorded_at TEXT DEFAULT (datetime('now')));
         CREATE TABLE IF NOT EXISTS mcp_servers(name TEXT PRIMARY KEY, transport TEXT NOT NULL, config TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT (datetime('now')), updated_at TEXT NOT NULL DEFAULT (datetime('now')));
         CREATE TABLE IF NOT EXISTS chat_cancels(session_id TEXT PRIMARY KEY, at INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS config(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS themes(id TEXT PRIMARY KEY, name TEXT NOT NULL, mode TEXT NOT NULL, source TEXT, data_json TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS idx_turn_usage_session ON turn_usage(session_id, id);
         CREATE TABLE IF NOT EXISTS approval_pattern_tallies(project_key TEXT NOT NULL, kind TEXT NOT NULL, pattern TEXT NOT NULL, approvals INTEGER NOT NULL DEFAULT 0, last_at INTEGER NOT NULL, PRIMARY KEY(project_key, kind, pattern));",
    )?;
    crate::chat::session_worktree::ensure(db)?;
    if !db.prepare("SELECT 1 FROM pragma_table_info('projects') WHERE name='default_tag_id'")?.exists([])? {
        db.execute_batch("ALTER TABLE projects ADD COLUMN default_tag_id INTEGER REFERENCES project_tags(id) ON DELETE SET NULL;")?;
    }
    Ok(())
}
