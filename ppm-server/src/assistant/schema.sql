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
  updated_at INTEGER NOT NULL,
  -- A snooze (`card_snooze.rs`): the card stays open and leaves Waiting on you until `snoozed_until`, then comes back
  -- on top (`resurfaced_at`). A database from before these columns gets them in `storage.rs` (`SNOOZE_COLUMNS`).
  snoozed_until INTEGER,
  snoozed_at INTEGER,
  snooze_by TEXT,
  snooze_channel TEXT,
  resurfaced_at INTEGER,
  snooze_count INTEGER NOT NULL DEFAULT 0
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

-- A reply is an obligation separate from the original decision and its approval history.
CREATE TABLE IF NOT EXISTS assistant_card_replies (
 id TEXT PRIMARY KEY, card_id TEXT NOT NULL REFERENCES assistant_cards(id) ON DELETE CASCADE,
 session_id TEXT NOT NULL, origin_json TEXT NOT NULL, reply TEXT NOT NULL,
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','blocked','result','closed')),
 result TEXT NOT NULL DEFAULT '', outcome TEXT NOT NULL DEFAULT 'progress', result_card TEXT,
 created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, due_at INTEGER NOT NULL,
 unread INTEGER NOT NULL DEFAULT 0, revision INTEGER NOT NULL DEFAULT 0,
 manager_reminded INTEGER NOT NULL DEFAULT 0, user_notified INTEGER NOT NULL DEFAULT 0,
 delivery TEXT NOT NULL DEFAULT 'sending'
);
CREATE INDEX IF NOT EXISTS assistant_card_replies_card ON assistant_card_replies(card_id);
CREATE INDEX IF NOT EXISTS assistant_card_replies_due ON assistant_card_replies(state,due_at);
-- One event per result revision or escalation. Destination sends are claimed before enqueue.
CREATE TABLE IF NOT EXISTS assistant_reply_outbox (
 id TEXT PRIMARY KEY, reply_id TEXT NOT NULL REFERENCES assistant_card_replies(id) ON DELETE CASCADE,
 kind TEXT NOT NULL, revision INTEGER NOT NULL, created_at INTEGER NOT NULL,
 dispatched INTEGER NOT NULL DEFAULT 0, next_attempt_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS assistant_reply_deliveries (
 event_id TEXT NOT NULL REFERENCES assistant_reply_outbox(id) ON DELETE CASCADE,
 chat_id TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'claimed', message_id INTEGER,
 PRIMARY KEY(event_id,chat_id)
);

-- Preserve legacy unanswered history without creating new obligations or waking managers.
INSERT OR IGNORE INTO assistant_card_replies(id,card_id,session_id,origin_json,reply,state,result,created_at,updated_at,due_at,manager_reminded,user_notified,delivery)
SELECT coalesce(json_extract(CASE WHEN json_valid(r.value) THEN r.value ELSE '{}' END,'$.id'),'legacy-'||c.id||'-'||r.key),c.id,c.session_id,'{"channel":"ppm"}',
 coalesce(json_extract(CASE WHEN json_valid(r.value) THEN r.value ELSE '{}' END,'$.reply'),''),'closed','This reply was not completed before durable tracking was enabled.',
 coalesce(json_extract(CASE WHEN json_valid(r.value) THEN r.value ELSE '{}' END,'$.repliedAt'),c.updated_at),c.updated_at,c.updated_at,1,1,'unknown'
FROM assistant_cards c,json_each(CASE WHEN json_valid(c.answer_json) THEN c.answer_json ELSE '{}' END,'$.followUps') r
WHERE c.status!='open' AND c.session_id IS NOT NULL AND json_extract(CASE WHEN json_valid(r.value) THEN r.value ELSE '{}' END,'$.state') IN ('waiting','unanswered','stopped');

-- Messages one AI chat wrote to another (a manager to the PPM Assistant), kept for the wake turn that carries them and
-- for the Assistant's history tool. Never the user's words: see `ai_messages/mod.rs`.
CREATE TABLE IF NOT EXISTS ai_messages (
 id TEXT PRIMARY KEY, created_at INTEGER NOT NULL,
 from_session TEXT NOT NULL, from_project TEXT NOT NULL, from_title TEXT NOT NULL DEFAULT '', from_kind TEXT NOT NULL,
 to_kind TEXT NOT NULL, to_project TEXT, to_session TEXT,
 text TEXT NOT NULL, about_json TEXT, urgent INTEGER NOT NULL DEFAULT 0, body_hash TEXT NOT NULL,
 via TEXT NOT NULL DEFAULT 'tool', state TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
 delivered_at INTEGER, note TEXT
);
CREATE INDEX IF NOT EXISTS ai_messages_pending ON ai_messages(to_kind,state,created_at);
CREATE INDEX IF NOT EXISTS ai_messages_sender ON ai_messages(from_session,created_at);
-- Answers back and forth between two chats with no message from the user in between (`ai_messages/pairs.rs`):
-- `last_from` and `last_subject` say who sent the last one and what about. A database from before them gets the
-- two columns in `storage.rs` (`PAIR_COLUMNS`).
CREATE TABLE IF NOT EXISTS ai_message_pairs (
 pair_key TEXT PRIMARY KEY, a TEXT NOT NULL, b TEXT NOT NULL, consecutive INTEGER NOT NULL DEFAULT 0,
 last_at INTEGER, closed_at INTEGER, card_id TEXT, last_from TEXT, last_subject TEXT
);
-- Decision cards PPM holds back so the user sees one card of a series (a task, or a numbered "3/8" run) at a time
-- (`card_queue.rs`). A row is the manager's checked report; it becomes a card when the series' open card is answered,
-- withdrawn, replaced, expired, snoozed or asked about, or after 6 hours at the latest.
CREATE TABLE IF NOT EXISTS assistant_card_queue (
 id TEXT PRIMARY KEY, project_key TEXT NOT NULL, session_id TEXT NOT NULL, series TEXT NOT NULL,
 task_id TEXT, title TEXT NOT NULL, args_json TEXT NOT NULL, created_at INTEGER NOT NULL,
 released_at INTEGER, released_card TEXT, outcome TEXT
);
CREATE INDEX IF NOT EXISTS assistant_card_queue_pending ON assistant_card_queue(series, released_at, created_at);
