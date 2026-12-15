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
  kind TEXT NOT NULL CHECK (kind IN ('needs_decision','urgent','approval','question','done','failed','digest','rules_note','rules_change','budget','lesson')),
  project_key TEXT,
  session_id TEXT,
  title TEXT NOT NULL,
  body TEXT NOT NULL DEFAULT '',
  payload_json TEXT,
  status TEXT NOT NULL CHECK (status IN ('open','answered','dismissed','resolved','gone','info')),
  answer_json TEXT,
  outbound TEXT NOT NULL DEFAULT 'pending' CHECK (outbound IN ('pending','held','sent','skipped')),
  outbound_error TEXT,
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
CREATE TABLE IF NOT EXISTS manager_project_settings (
    project_key TEXT PRIMARY KEY, digest INTEGER NOT NULL DEFAULT 1,
    telegram_detail TEXT NOT NULL DEFAULT 'full' CHECK(telegram_detail IN ('full','title')),
    approves INTEGER NOT NULL DEFAULT 0, rules_approved TEXT, rules_accepted TEXT,
    rules_proposed TEXT, rules_pending_hash TEXT, rules_approved_at INTEGER
);
CREATE TABLE IF NOT EXISTS clawbot_paired_chats (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  telegram_chat_id TEXT NOT NULL UNIQUE,
  telegram_user_id TEXT,
  display_name TEXT,
  pairing_code TEXT,
  status TEXT NOT NULL DEFAULT 'pending',
  created_at INTEGER NOT NULL DEFAULT (unixepoch()),
  approved_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_clawbot_paired_status ON clawbot_paired_chats(status);

CREATE TABLE IF NOT EXISTS clawbot_memories (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project TEXT NOT NULL,
  content TEXT NOT NULL,
  category TEXT NOT NULL DEFAULT 'fact',
  importance REAL NOT NULL DEFAULT 1.0,
  created_at INTEGER NOT NULL DEFAULT (unixepoch()),
  updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
  session_id TEXT,
  superseded_by INTEGER REFERENCES clawbot_memories(id)
);
CREATE INDEX IF NOT EXISTS idx_clawbot_memories_project ON clawbot_memories(project, superseded_by);

CREATE TABLE IF NOT EXISTS assistant_telegram_bindings (
  telegram_chat_id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL,
  provider_id TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS assistant_watches (
  id TEXT PRIMARY KEY,
  assistant_session_id TEXT NOT NULL,
  target_session_id TEXT NOT NULL,
  target_project TEXT NOT NULL,
  target_provider TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  armed_running INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'fired', 'cancelled', 'expired')),
  last_event TEXT,
  fired_at INTEGER,
  delivered_at INTEGER,
  event_json TEXT
);
CREATE INDEX IF NOT EXISTS idx_assistant_watches_status ON assistant_watches(status);
CREATE INDEX IF NOT EXISTS idx_assistant_watches_target ON assistant_watches(target_session_id);

-- The change log behind Undo: one row per setting the Assistant changed, per install or removal, and per undo.
CREATE TABLE IF NOT EXISTS assistant_setting_changes (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at INTEGER NOT NULL,
  session_id TEXT,
  origin TEXT NOT NULL CHECK (origin IN ('ppm', 'telegram')),
  approval TEXT NOT NULL CHECK (approval IN ('full', 'card', 'user')),
  kind TEXT NOT NULL CHECK (kind IN ('setting', 'install', 'uninstall')),
  key TEXT NOT NULL,
  label TEXT NOT NULL,
  before_json TEXT,
  after_json TEXT,
  before_text TEXT,
  after_text TEXT,
  note TEXT,
  undoes INTEGER,
  undone_at INTEGER,
  undone_by INTEGER
);
CREATE INDEX IF NOT EXISTS idx_assistant_setting_changes_at ON assistant_setting_changes(at);
