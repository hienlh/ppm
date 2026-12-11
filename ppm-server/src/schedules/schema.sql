CREATE TABLE IF NOT EXISTS schedules (
  id                      INTEGER PRIMARY KEY AUTOINCREMENT,
  name                    TEXT NOT NULL,
  cron_expr               TEXT NOT NULL,
  provider_id             TEXT NOT NULL,
  project_path            TEXT NOT NULL,
  prompt                  TEXT NOT NULL,
  permission_mode         TEXT NOT NULL DEFAULT 'bypassPermissions',
  max_turns               INTEGER,
  timeout_ms              INTEGER NOT NULL DEFAULT 1800000,
  enabled                 INTEGER NOT NULL DEFAULT 1,
  session_id              TEXT,
  last_run_at             TEXT,
  next_fire_at            TEXT,
  created_at              TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at              TEXT NOT NULL DEFAULT (datetime('now')),
  kind                    TEXT NOT NULL DEFAULT 'prompt' CHECK (kind IN ('prompt', 'script', 'session')),
  mode                    TEXT NOT NULL DEFAULT 'tick' CHECK (mode IN ('tick', 'always-on')),
  description             TEXT NOT NULL DEFAULT '',
  script                  TEXT,
  inputs_json             TEXT NOT NULL DEFAULT '[]',
  input_values_json       TEXT NOT NULL DEFAULT '{}',
  secrets_enc             TEXT,
  state_json              TEXT,
  target_session_id       TEXT,
  timezone                TEXT,
  recurring               INTEGER NOT NULL DEFAULT 1,
  pending_since           TEXT,
  paused_reason           TEXT,
  task_id                 TEXT,
  attention_dismissed     TEXT,
  created_by_session_id   TEXT
);
CREATE INDEX IF NOT EXISTS idx_schedules_enabled_next ON schedules(enabled, next_fire_at);
CREATE INDEX IF NOT EXISTS idx_schedules_target_session ON schedules(target_session_id);
CREATE INDEX IF NOT EXISTS idx_schedules_task ON schedules(task_id);
CREATE INDEX IF NOT EXISTS idx_schedules_created_by ON schedules(created_by_session_id);
CREATE TABLE IF NOT EXISTS schedule_runs (
  id                    INTEGER PRIMARY KEY AUTOINCREMENT,
  schedule_id           INTEGER NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
  session_id            TEXT,
  rotated_to_session_id TEXT,
  status                TEXT NOT NULL DEFAULT 'running',
  output_truncated      TEXT,
  context_window_pct    REAL,
  cost_usd              REAL,
  error                 TEXT,
  started_at            TEXT NOT NULL DEFAULT (datetime('now')),
  ended_at              TEXT,
  -- Which turn of its chat the run was (`turn_started`'s id, TS migration 90), so the Schedules window can open the
  -- run where it is in the chat. Older runs and script ticks keep NULL.
  turn_id               TEXT
);
CREATE INDEX IF NOT EXISTS idx_schedule_runs_sched ON schedule_runs(schedule_id, started_at DESC);
CREATE INDEX IF NOT EXISTS idx_schedule_runs_status ON schedule_runs(status);

-- A chat's explicit title (a rename, an inherited or task title), as the reference keeps it. The
-- Schedules window names an owner or target chat from here only; a chat never titled reads null.
CREATE TABLE IF NOT EXISTS session_titles (
  session_id TEXT PRIMARY KEY,
  title      TEXT NOT NULL,
  updated_at TEXT DEFAULT (datetime('now'))
);

-- The chat a script's ctx.ai.chat(key) talks to; title is the one the script last set.
CREATE TABLE IF NOT EXISTS schedule_chats (
  schedule_id  INTEGER NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
  key          TEXT NOT NULL,
  session_id   TEXT NOT NULL,
  title        TEXT,
  created_at   TEXT NOT NULL DEFAULT (datetime('now')),
  last_used_at TEXT,
  PRIMARY KEY (schedule_id, key)
);
-- Chat turns a script started without waiting; ctx.ai.finished() hands each out once.
CREATE TABLE IF NOT EXISTS schedule_ai_turns (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  schedule_id INTEGER NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
  key         TEXT NOT NULL,
  session_id  TEXT NOT NULL,
  status      TEXT NOT NULL CHECK (status IN ('running', 'done', 'error')),
  text        TEXT,
  cost_usd    REAL,
  error       TEXT,
  timed_out   INTEGER NOT NULL DEFAULT 0,
  started_at  TEXT NOT NULL DEFAULT (datetime('now')),
  finished_at TEXT,
  collected   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_schedule_ai_turns_sched ON schedule_ai_turns(schedule_id, collected, status);
-- The child process a script schedule runs in, so a restarted server can find one it left behind.
CREATE TABLE IF NOT EXISTS schedule_runtime (
  schedule_id  INTEGER PRIMARY KEY REFERENCES schedules(id) ON DELETE CASCADE,
  pid          INTEGER,
  token        TEXT,
  started_at   TEXT,
  restarts     INTEGER NOT NULL DEFAULT 0,
  last_exit_at TEXT,
  last_error   TEXT
);

-- A session schedule lives and dies with its chat: the chat's rows going (it was deleted, or its
-- project) takes the schedules aimed at it, under its own id or its Codex thread id.
CREATE TRIGGER IF NOT EXISTS schedules_follow_chat_delete AFTER DELETE ON chat_sessions
BEGIN
  DELETE FROM schedules WHERE kind = 'session'
    AND (target_session_id = OLD.id OR target_session_id IN (SELECT thread_id FROM codex_sessions WHERE id = OLD.id));
END;
