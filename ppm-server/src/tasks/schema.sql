CREATE TABLE IF NOT EXISTS manager_chats (
  project_key TEXT PRIMARY KEY,
  project_path TEXT NOT NULL,
  session_id TEXT NOT NULL UNIQUE,
  provider_id TEXT NOT NULL,
  digest INTEGER NOT NULL DEFAULT 1,
  telegram_detail TEXT NOT NULL DEFAULT 'full' CHECK (telegram_detail IN ('full','title')),
  rules_approved TEXT,
  rules_accepted TEXT,
  rules_proposed TEXT,
  rules_pending_hash TEXT,
  rules_approved_at INTEGER,
  assigned_by TEXT NOT NULL CHECK (assigned_by IN ('user','assistant')),
  assigned_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS task_projects (
    project_key TEXT PRIMARY KEY,
    project_path TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 0,
    enabled_changed_at INTEGER,
    enabled_by TEXT CHECK (enabled_by IN ('user','manager_assign','migration')),
    next_number INTEGER NOT NULL DEFAULT 1,
    manager_news_history_id INTEGER NOT NULL DEFAULT 0,
    manager_news_at INTEGER NOT NULL DEFAULT 0,
    check_interval_min INTEGER NOT NULL DEFAULT 30
  );

CREATE TABLE IF NOT EXISTS task_statuses (
    id TEXT PRIMARY KEY,
    project_key TEXT NOT NULL,
    name TEXT NOT NULL,
    base_group TEXT NOT NULL CHECK (base_group IN ('not_started','active','waiting','closed')),
    closed_as TEXT CHECK (closed_as IN ('done','dropped') OR closed_as IS NULL),
    position INTEGER NOT NULL DEFAULT 0,
    UNIQUE (project_key, name COLLATE NOCASE)
  );

CREATE TABLE IF NOT EXISTS task_members (
    id TEXT PRIMARY KEY,
    project_key TEXT NOT NULL,
    name TEXT NOT NULL,
    jira_account_id TEXT,
    github_login TEXT,
    slack_user_id TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    archived_at INTEGER
  );

CREATE TABLE IF NOT EXISTS task_field_defs (
    project_key TEXT NOT NULL,
    key TEXT NOT NULL,
    label TEXT NOT NULL,
    type TEXT NOT NULL CHECK (type IN ('text','number','select','date','link')),
    options_json TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (project_key, key)
  );

CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    project_key TEXT NOT NULL,
    number INTEGER NOT NULL,
    title TEXT NOT NULL,
    type TEXT NOT NULL DEFAULT 'task',
    status_id TEXT NOT NULL,
    urgency TEXT NOT NULL CHECK (urgency IN ('now','today','week','later')),
    importance TEXT NOT NULL CHECK (importance IN ('must','should','nice')),
    rank REAL NOT NULL DEFAULT 0,
    why TEXT,
    next_step TEXT,
    notes TEXT,
    due_date TEXT,
    tags_json TEXT,
    assignee_member_id TEXT,
    waiting_on_member_id TEXT,
    waiting_since INTEGER,
    parent_id TEXT,
    working_session_id TEXT,
    decision_json TEXT,
    fields_json TEXT,
    result_text TEXT,
    result_at INTEGER,
    result_by TEXT,
    handed_off_at INTEGER,
    revision INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    closed_at INTEGER,
    deleted_at INTEGER,
    snoozed_until TEXT,
    snooze_until_change INTEGER NOT NULL DEFAULT 0,
    snoozed_at INTEGER,
    resurfaced_at INTEGER,
    UNIQUE (project_key, number)
  );

CREATE INDEX IF NOT EXISTS idx_tasks_project_open ON tasks(project_key, deleted_at, closed_at);

CREATE INDEX IF NOT EXISTS idx_tasks_parent ON tasks(parent_id);

CREATE INDEX IF NOT EXISTS idx_tasks_working_session ON tasks(working_session_id);

CREATE TABLE IF NOT EXISTS task_links (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('jira','pr','session','url')),
    ref TEXT NOT NULL,
    label TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    added_at INTEGER NOT NULL,
    UNIQUE (task_id, kind, ref)
  );

CREATE TABLE IF NOT EXISTS task_link_state (
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    project_key TEXT NOT NULL,
    state_json TEXT,
    error TEXT,
    checked_at INTEGER,
    changed_at INTEGER,
    snooze_changed_at INTEGER,
    PRIMARY KEY (kind, ref, project_key)
  );

CREATE TABLE IF NOT EXISTS task_child_checks (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    session_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('running','waiting_card','stalled','finished_no_report')),
    checked_at INTEGER NOT NULL,
    last_progress_at INTEGER,
    transcript_offset INTEGER,
    recent_forms_json TEXT,
    alerts INTEGER NOT NULL DEFAULT 0,
    last_alert_at INTEGER,
    last_alert_state TEXT
  );

CREATE TABLE IF NOT EXISTS task_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT,
    project_key TEXT NOT NULL,
    at INTEGER NOT NULL,
    actor_kind TEXT NOT NULL,
    actor_session_id TEXT,
    actor_label TEXT NOT NULL,
    via TEXT NOT NULL,
    unattended INTEGER NOT NULL DEFAULT 0,
    kind TEXT NOT NULL,
    changes_json TEXT NOT NULL DEFAULT '[]',
    reason TEXT,
    undo_of INTEGER,
    undone_by INTEGER
  );

CREATE INDEX IF NOT EXISTS idx_task_history_task ON task_history(task_id, at);

CREATE INDEX IF NOT EXISTS idx_task_history_project ON task_history(project_key, id);

CREATE INDEX IF NOT EXISTS idx_task_history_at ON task_history(at);

CREATE INDEX IF NOT EXISTS idx_tasks_snoozed ON tasks(project_key) WHERE snoozed_until IS NOT NULL OR snooze_until_change = 1;

-- A task's due time (`kind` 'due', at most one) and milestones: wall-clock moments in a zone. Each future one gets a
-- one-off session schedule bound to the task (`schedules.milestone_id`, `schedule_id` while it exists); `scheduled_at` records that it was made once,
-- so a schedule the user deletes is not put back (the task then warns that nothing wakes a chat).
CREATE TABLE IF NOT EXISTS task_milestones (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('due','milestone')),
    label TEXT NOT NULL,
    at_local TEXT NOT NULL,
    timezone TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    schedule_id INTEGER,
    schedule_target TEXT,
    scheduled_at INTEGER,
    created_at INTEGER NOT NULL
  );
CREATE INDEX IF NOT EXISTS idx_task_milestones_task ON task_milestones(task_id);
CREATE INDEX IF NOT EXISTS idx_task_milestones_at ON task_milestones(at_ms);

-- How often PPM reminded a project's manager about a task waiting on the user with nothing in front of the user
-- (`tasks::wait_nudge`): at most twice per wait. `waiting_key` names the wait the count belongs to (status and when the
-- wait began); a new wait starts the count again. Kept apart from `tasks` so a reminder is no edit of the task: no
-- revision bump and no history row.
CREATE TABLE IF NOT EXISTS task_wait_nudges (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    project_key TEXT NOT NULL,
    nudges INTEGER NOT NULL,
    last_at INTEGER NOT NULL,
    waiting_key TEXT NOT NULL
  );
CREATE INDEX IF NOT EXISTS idx_task_wait_nudges_project ON task_wait_nudges(project_key, last_at);
