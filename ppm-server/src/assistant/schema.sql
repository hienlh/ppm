CREATE TABLE IF NOT EXISTS assistant_notes (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  text TEXT NOT NULL,
  source TEXT NOT NULL CHECK (source IN ('user','assistant')),
  unverified INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS assistant_cards (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('needs_decision','urgent','approval','question','done','failed','digest','rules_note','rules_change','budget')),
  project_key TEXT,
  session_id TEXT,
  title TEXT NOT NULL,
  body TEXT NOT NULL DEFAULT '',
  payload_json TEXT,
  status TEXT NOT NULL CHECK (status IN ('open','answered','dismissed','resolved','gone','info')),
  answer_json TEXT,
  outbound TEXT NOT NULL DEFAULT 'pending' CHECK (outbound IN ('pending','held','sent','skipped')),
  wake TEXT NOT NULL DEFAULT 'none' CHECK (wake IN ('none','pending','delivered')),
  telegram_refs_json TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_assistant_cards_open ON assistant_cards(status, kind);
CREATE INDEX IF NOT EXISTS idx_assistant_cards_created ON assistant_cards(created_at);

CREATE TABLE IF NOT EXISTS assistant_sessions(
    id TEXT PRIMARY KEY, provider TEXT NOT NULL, title TEXT NOT NULL, created TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS assistant_main(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    session_id TEXT NOT NULL REFERENCES assistant_sessions(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS manager_approvals (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_key TEXT NOT NULL,
    manager_session_id TEXT NOT NULL,
    spec_slug TEXT NOT NULL,
    action TEXT NOT NULL,
    phase TEXT,
    task_id TEXT,
    detail TEXT,
    summary TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL,
    at INTEGER NOT NULL,
    undone_at INTEGER
);
CREATE INDEX IF NOT EXISTS manager_approvals_project ON manager_approvals(project_key, at DESC);
