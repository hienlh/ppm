CREATE TABLE IF NOT EXISTS jira_config (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER UNIQUE NOT NULL,
    base_url TEXT NOT NULL,
    email TEXT NOT NULL,
    api_token_encrypted TEXT NOT NULL,
    created_at TEXT DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS jira_watchers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    jira_config_id INTEGER NOT NULL REFERENCES jira_config(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    jql TEXT NOT NULL,
    prompt_template TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,
    mode TEXT NOT NULL DEFAULT 'debug',
    interval_ms INTEGER NOT NULL DEFAULT 120000,
    last_polled_at TEXT,
    created_at TEXT DEFAULT (datetime('now'))
);
CREATE INDEX IF NOT EXISTS idx_jira_watchers_config
    ON jira_watchers(jira_config_id);
CREATE INDEX IF NOT EXISTS idx_jira_watchers_enabled
    ON jira_watchers(enabled);

CREATE TABLE IF NOT EXISTS jira_watch_results (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    watcher_id INTEGER REFERENCES jira_watchers(id) ON DELETE CASCADE,
    issue_key TEXT NOT NULL,
    issue_summary TEXT,
    issue_updated TEXT,
    session_id TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    ai_summary TEXT,
    source TEXT NOT NULL DEFAULT 'watcher',
    deleted INTEGER NOT NULL DEFAULT 0,
    read_at TEXT,
    triggered_by TEXT DEFAULT 'auto',
    created_at TEXT DEFAULT (datetime('now')),
    UNIQUE(watcher_id, issue_key, issue_updated)
);
CREATE INDEX IF NOT EXISTS idx_jira_results_watcher
    ON jira_watch_results(watcher_id, deleted);
CREATE INDEX IF NOT EXISTS idx_jira_results_status
    ON jira_watch_results(status);
CREATE INDEX IF NOT EXISTS idx_jira_results_unread
    ON jira_watch_results(status, read_at) WHERE deleted = 0;
