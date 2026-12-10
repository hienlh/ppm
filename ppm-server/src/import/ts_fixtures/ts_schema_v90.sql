-- TS PPM ppm.db schema v90, built by TS v0.27.0's own migrations in a scratch PPM_HOME; test fixture only.
CREATE TABLE config (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL,
        updated_at TEXT DEFAULT (datetime('now'))
      );
CREATE TABLE projects (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        path TEXT NOT NULL UNIQUE,
        name TEXT NOT NULL UNIQUE,
        color TEXT,
        sort_order INTEGER NOT NULL DEFAULT 0,
        created_at TEXT DEFAULT (datetime('now'))
      , default_tag_id INTEGER REFERENCES project_tags(id) ON DELETE SET NULL, settings TEXT DEFAULT '{}', image TEXT);
CREATE TABLE session_map (
        ppm_id TEXT PRIMARY KEY,
        sdk_id TEXT NOT NULL,
        project_name TEXT,
        created_at TEXT DEFAULT (datetime('now'))
      , project_path TEXT);
CREATE TABLE usage_history (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        cost_usd REAL,
        input_tokens INTEGER,
        output_tokens INTEGER,
        model TEXT,
        session_id TEXT,
        project_name TEXT,
        five_hour_pct REAL,
        weekly_pct REAL,
        recorded_at TEXT DEFAULT (datetime('now'))
      );
CREATE INDEX idx_usage_session ON usage_history(session_id);
CREATE INDEX idx_usage_recorded ON usage_history(recorded_at);
CREATE INDEX idx_projects_sort ON projects(sort_order);
CREATE TABLE connection_table_cache (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        connection_id INTEGER NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
        table_name TEXT NOT NULL,
        schema_name TEXT NOT NULL DEFAULT 'public',
        row_count INTEGER NOT NULL DEFAULT 0,
        cached_at TEXT DEFAULT (datetime('now')),
        UNIQUE(connection_id, schema_name, table_name)
      );
CREATE INDEX idx_table_cache_conn ON connection_table_cache(connection_id);
CREATE TABLE claude_limit_snapshots (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        five_hour_util REAL,
        five_hour_resets_at TEXT,
        weekly_util REAL,
        weekly_resets_at TEXT,
        weekly_opus_util REAL,
        weekly_opus_resets_at TEXT,
        weekly_sonnet_util REAL,
        weekly_sonnet_resets_at TEXT,
        recorded_at TEXT DEFAULT (datetime('now'))
      , account_id TEXT, provider TEXT NOT NULL DEFAULT 'claude', extra_json TEXT);
CREATE INDEX idx_limit_snapshots_recorded ON claude_limit_snapshots(recorded_at);
CREATE TABLE accounts (
        id TEXT PRIMARY KEY,
        label TEXT,
        email TEXT,
        access_token TEXT NOT NULL,
        refresh_token TEXT NOT NULL,
        expires_at INTEGER,
        status TEXT NOT NULL DEFAULT 'active',
        cooldown_until INTEGER,
        priority INTEGER NOT NULL DEFAULT 0,
        total_requests INTEGER NOT NULL DEFAULT 0,
        last_used_at INTEGER,
        created_at INTEGER NOT NULL DEFAULT (unixepoch())
      , profile_json TEXT, granted_at INTEGER, refresh_expires_at INTEGER, reauth_required INTEGER NOT NULL DEFAULT 0, last_refresh_attempt_at INTEGER);
CREATE INDEX idx_accounts_status ON accounts(status);
CREATE INDEX idx_limit_snapshots_account ON claude_limit_snapshots(account_id);
CREATE TABLE mcp_servers (
        name TEXT PRIMARY KEY,
        transport TEXT NOT NULL DEFAULT 'stdio',
        config TEXT NOT NULL,
        created_at TEXT DEFAULT (datetime('now')),
        updated_at TEXT DEFAULT (datetime('now'))
      );
CREATE TABLE session_titles (
        session_id TEXT PRIMARY KEY,
        title TEXT NOT NULL,
        updated_at TEXT DEFAULT (datetime('now'))
      );
CREATE TABLE session_pins (
        session_id TEXT PRIMARY KEY,
        pinned_at TEXT DEFAULT (datetime('now'))
      );
CREATE TABLE workspace_state (
        project_name TEXT PRIMARY KEY,
        layout_json  TEXT NOT NULL,
        updated_at   TEXT NOT NULL DEFAULT (datetime('now'))
      );
CREATE TABLE extensions (
        id TEXT PRIMARY KEY,
        version TEXT NOT NULL,
        display_name TEXT,
        description TEXT,
        icon TEXT,
        enabled INTEGER DEFAULT 1,
        manifest TEXT NOT NULL,
        installed_at TEXT DEFAULT (datetime('now')),
        updated_at TEXT DEFAULT (datetime('now'))
      );
CREATE TABLE extension_storage (
        ext_id TEXT NOT NULL,
        scope TEXT NOT NULL,
        key TEXT NOT NULL,
        value TEXT,
        PRIMARY KEY (ext_id, scope, key),
        FOREIGN KEY (ext_id) REFERENCES extensions(id) ON DELETE CASCADE
      );
CREATE TABLE clawbot_sessions (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        telegram_chat_id TEXT NOT NULL,
        session_id TEXT NOT NULL,
        provider_id TEXT NOT NULL DEFAULT 'claude',
        project_name TEXT NOT NULL,
        project_path TEXT NOT NULL,
        is_active INTEGER NOT NULL DEFAULT 1,
        created_at INTEGER NOT NULL DEFAULT (unixepoch()),
        last_message_at INTEGER NOT NULL DEFAULT (unixepoch())
      );
CREATE INDEX idx_clawbot_sessions_chat
        ON clawbot_sessions(telegram_chat_id, is_active);
CREATE INDEX idx_clawbot_sessions_session
        ON clawbot_sessions(session_id);
CREATE TABLE clawbot_memories (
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
CREATE INDEX idx_clawbot_memories_project
        ON clawbot_memories(project, superseded_by);
CREATE INDEX idx_clawbot_memories_importance
        ON clawbot_memories(importance DESC);
CREATE VIRTUAL TABLE clawbot_memories_fts USING fts5(
        content,
        content='clawbot_memories',
        content_rowid='id'
      );
CREATE TRIGGER clawbot_memories_ai AFTER INSERT ON clawbot_memories BEGIN
        INSERT INTO clawbot_memories_fts(rowid, content) VALUES (new.id, new.content);
      END;
CREATE TRIGGER clawbot_memories_ad AFTER DELETE ON clawbot_memories BEGIN
        INSERT INTO clawbot_memories_fts(clawbot_memories_fts, rowid, content) VALUES('delete', old.id, old.content);
      END;
CREATE TRIGGER clawbot_memories_au AFTER UPDATE ON clawbot_memories BEGIN
        INSERT INTO clawbot_memories_fts(clawbot_memories_fts, rowid, content) VALUES('delete', old.id, old.content);
        INSERT INTO clawbot_memories_fts(rowid, content) VALUES (new.id, new.content);
      END;
CREATE TABLE clawbot_paired_chats (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        telegram_chat_id TEXT NOT NULL UNIQUE,
        telegram_user_id TEXT,
        display_name TEXT,
        pairing_code TEXT,
        status TEXT NOT NULL DEFAULT 'pending',
        created_at INTEGER NOT NULL DEFAULT (unixepoch()),
        approved_at INTEGER
      );
CREATE INDEX idx_clawbot_paired_status
        ON clawbot_paired_chats(status);
CREATE TABLE bot_tasks (
        id TEXT PRIMARY KEY,
        chat_id TEXT NOT NULL,
        project_name TEXT NOT NULL,
        project_path TEXT NOT NULL,
        prompt TEXT NOT NULL,
        status TEXT NOT NULL DEFAULT 'pending',
        result_summary TEXT,
        result_full TEXT,
        session_id TEXT,
        error TEXT,
        reported INTEGER NOT NULL DEFAULT 0,
        timeout_ms INTEGER DEFAULT 900000,
        created_at INTEGER NOT NULL DEFAULT (unixepoch()),
        started_at INTEGER,
        completed_at INTEGER
      );
CREATE INDEX idx_bot_tasks_status ON bot_tasks(status);
CREATE INDEX idx_bot_tasks_chat ON bot_tasks(chat_id, created_at DESC);
CREATE TABLE session_metadata (
        session_id TEXT PRIMARY KEY,
        project_name TEXT,
        project_path TEXT,
        created_at TEXT DEFAULT (datetime('now'))
      , tag_id INTEGER REFERENCES project_tags(id) ON DELETE SET NULL, unread_count INTEGER NOT NULL DEFAULT 0, unread_type TEXT, last_known_title TEXT, model TEXT, provider_id TEXT, codex_account_id TEXT, effort TEXT, thinking_budget INTEGER, cleared_from TEXT, account_id TEXT, migrated_to TEXT, design_slug TEXT, permission_mode TEXT, spawned_by TEXT, spawn_depth INTEGER NOT NULL DEFAULT 0, assistant INTEGER NOT NULL DEFAULT 0, created_by_extension TEXT);
CREATE TABLE slash_recents (
        project_path TEXT NOT NULL,
        item_name    TEXT NOT NULL,
        item_type    TEXT NOT NULL,
        used_at      INTEGER NOT NULL,
        use_count    INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY (project_path, item_name, item_type)
      );
CREATE TABLE jira_config (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project_id INTEGER UNIQUE REFERENCES projects(id) ON DELETE CASCADE,
        base_url TEXT NOT NULL,
        email TEXT NOT NULL,
        api_token_encrypted TEXT NOT NULL,
        created_at TEXT DEFAULT (datetime('now'))
      );
CREATE TABLE jira_watchers (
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
CREATE INDEX idx_jira_watchers_config
        ON jira_watchers(jira_config_id);
CREATE INDEX idx_jira_watchers_enabled
        ON jira_watchers(enabled);
CREATE TABLE jira_watch_results (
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
        created_at TEXT DEFAULT (datetime('now')), read_at TEXT, triggered_by TEXT DEFAULT 'auto',
        UNIQUE(watcher_id, issue_key, issue_updated)
      );
CREATE INDEX idx_jira_results_watcher
        ON jira_watch_results(watcher_id, deleted);
CREATE INDEX idx_jira_results_status
        ON jira_watch_results(status);
CREATE INDEX idx_jira_results_unread
        ON jira_watch_results(status, read_at) WHERE deleted = 0;
CREATE TABLE project_tags (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project_path TEXT NOT NULL,
        name TEXT NOT NULL,
        color TEXT NOT NULL,
        sort_order INTEGER NOT NULL DEFAULT 0,
        created_at TEXT DEFAULT (datetime('now')),
        UNIQUE(project_path, name)
      );
CREATE INDEX idx_project_tags_path ON project_tags(project_path);
CREATE TABLE chat_drafts (
        project_path TEXT NOT NULL,
        session_id TEXT NOT NULL DEFAULT '__new__',
        content TEXT NOT NULL DEFAULT '',
        attachments TEXT DEFAULT '[]',
        updated_at TEXT NOT NULL DEFAULT (datetime('now')), voice TEXT,
        PRIMARY KEY (project_path, session_id)
      );
CREATE TABLE proxy_requests (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        endpoint TEXT NOT NULL,
        model TEXT,
        account_id TEXT,
        account_label TEXT,
        caller_ip TEXT,
        caller_ua TEXT,
        status TEXT NOT NULL,
        duration_ms INTEGER,
        created_at TEXT DEFAULT (datetime('now'))
      );
CREATE INDEX idx_proxy_req_created ON proxy_requests(created_at);
CREATE INDEX idx_proxy_req_caller ON proxy_requests(caller_ip);
CREATE TABLE session_branches (
        child_id    TEXT PRIMARY KEY,
        parent_id   TEXT NOT NULL,
        fork_msg_id TEXT NOT NULL,
        root_id     TEXT NOT NULL,
        created_at  TEXT NOT NULL DEFAULT (datetime('now'))
      , fork_ordinal INTEGER, kind TEXT);
CREATE INDEX idx_session_branches_root   ON session_branches(root_id);
CREATE INDEX idx_session_branches_parent ON session_branches(parent_id, fork_msg_id);
CREATE INDEX idx_session_branches_parent_ord ON session_branches(parent_id, fork_ordinal);
CREATE TABLE schedule_runs (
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
        ended_at              TEXT
      , turn_id TEXT);
CREATE INDEX idx_schedule_runs_sched ON schedule_runs(schedule_id, started_at DESC);
CREATE INDEX idx_schedule_runs_status ON schedule_runs(status);
CREATE TABLE codex_accounts (
        id         TEXT PRIMARY KEY,
        label      TEXT,
        type       TEXT NOT NULL,
        home       TEXT NOT NULL,
        plan_type  TEXT,
        creds_enc  TEXT,
        added_at   TEXT DEFAULT (datetime('now'))
      , status TEXT NOT NULL DEFAULT 'active', daily_guard_enabled INTEGER NOT NULL DEFAULT 0);
CREATE TABLE themes (
        id         TEXT PRIMARY KEY,
        name       TEXT NOT NULL,
        mode       TEXT NOT NULL,
        source     TEXT,
        data_json  TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
      );
CREATE TABLE chat_groups (
        id                TEXT PRIMARY KEY,
        project_name      TEXT NOT NULL,
        project_path      TEXT NOT NULL,
        name              TEXT NOT NULL,
        leader_session_id TEXT,
        status            TEXT NOT NULL DEFAULT 'idle' CHECK(status IN ('active','paused','idle')),
        max_turns         INTEGER NOT NULL DEFAULT 40,
        max_cost_usd      REAL NOT NULL DEFAULT 5.0,
        created_at        INTEGER NOT NULL DEFAULT (unixepoch())
      );
CREATE INDEX idx_chat_groups_project ON chat_groups(project_path);
CREATE TABLE chat_group_members (
        id         TEXT PRIMARY KEY,
        group_id   TEXT NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
        role       TEXT NOT NULL CHECK(role IN ('leader','member')),
        persona    TEXT,
        agent_type TEXT,
        model      TEXT,
        session_id TEXT,
        name       TEXT NOT NULL,
        color      TEXT,
        status     TEXT NOT NULL DEFAULT 'idle' CHECK(status IN ('idle','working','done','error')),
        joined_at  INTEGER NOT NULL DEFAULT (unixepoch())
      );
CREATE INDEX idx_members_group ON chat_group_members(group_id);
CREATE TABLE chat_group_messages (
        seq              INTEGER PRIMARY KEY AUTOINCREMENT,
        id               TEXT NOT NULL UNIQUE,
        group_id         TEXT NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
        from_member      TEXT NOT NULL,
        to_member        TEXT,
        kind             TEXT NOT NULL CHECK(kind IN ('task','chat','status','completion','final')),
        summary          TEXT,
        full_session_ref TEXT,
        data             TEXT,
        turn_index       INTEGER NOT NULL DEFAULT 0,
        created_at       INTEGER NOT NULL DEFAULT (unixepoch())
      );
CREATE INDEX idx_gm_group_time ON chat_group_messages(group_id, seq);
CREATE TABLE turn_usage (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id TEXT NOT NULL,
        model TEXT,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        cache_read_tokens INTEGER NOT NULL DEFAULT 0,
        cache_write_tokens INTEGER NOT NULL DEFAULT 0,
        context_window INTEGER,
        cost_usd REAL,
        cold_start INTEGER NOT NULL DEFAULT 0,
        cold_reason TEXT,
        recorded_at TEXT DEFAULT (datetime('now'))
      , account_id TEXT, account_label TEXT, context_tokens INTEGER, cache_ttl_ms INTEGER, compacted_at INTEGER);
CREATE INDEX idx_turn_usage_session ON turn_usage(session_id, id);
CREATE INDEX idx_limit_snapshots_provider_account
        ON claude_limit_snapshots(provider, account_id);
CREATE INDEX idx_session_metadata_migrated_to
        ON session_metadata(migrated_to);
CREATE TABLE "connections" (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        type TEXT NOT NULL CHECK(type IN ('sqlite', 'postgres', 'mysql', 'mariadb')),
        name TEXT NOT NULL UNIQUE,
        connection_config TEXT NOT NULL,
        group_name TEXT,
        color TEXT,
        sort_order INTEGER NOT NULL DEFAULT 0,
        created_at TEXT DEFAULT (datetime('now')),
        updated_at TEXT DEFAULT (datetime('now'))
      , readonly INTEGER NOT NULL DEFAULT 1, ai_access INTEGER NOT NULL DEFAULT 1);
CREATE INDEX idx_connections_type ON connections(type);
CREATE INDEX idx_connections_group ON connections(group_name);
CREATE TABLE design_share_links (
      id TEXT PRIMARY KEY,
      code_hash TEXT NOT NULL UNIQUE,
      code_version INTEGER NOT NULL DEFAULT 1,
      project_path TEXT NOT NULL,
      project_key TEXT NOT NULL,
      slug TEXT NOT NULL,
      snapshot_id TEXT NOT NULL,
      label TEXT NOT NULL DEFAULT '',
      created_at INTEGER NOT NULL,
      updated_at INTEGER NOT NULL,
      expires_at INTEGER,
      revoked_at INTEGER
    );
CREATE INDEX idx_design_share_links_design ON design_share_links(project_key, slug);
CREATE TABLE schedule_chats (
      schedule_id  INTEGER NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
      key          TEXT NOT NULL,
      session_id   TEXT NOT NULL,
      title        TEXT,
      created_at   TEXT NOT NULL DEFAULT (datetime('now')),
      last_used_at TEXT,
      PRIMARY KEY (schedule_id, key)
    );
CREATE TABLE schedule_ai_turns (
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
CREATE INDEX idx_schedule_ai_turns_sched ON schedule_ai_turns(schedule_id, collected, status);
CREATE TABLE schedule_runtime (
      schedule_id  INTEGER PRIMARY KEY REFERENCES schedules(id) ON DELETE CASCADE,
      pid          INTEGER,
      token        TEXT,
      started_at   TEXT,
      restarts     INTEGER NOT NULL DEFAULT 0,
      last_exit_at TEXT,
      last_error   TEXT
    );
CREATE INDEX idx_session_metadata_spawned_by ON session_metadata(spawned_by);
CREATE TABLE assistant_telegram_bindings (
        telegram_chat_id TEXT PRIMARY KEY,
        session_id TEXT NOT NULL,
        provider_id TEXT NOT NULL,
        updated_at INTEGER NOT NULL
      );
CREATE TABLE assistant_watches (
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
CREATE INDEX idx_assistant_watches_status ON assistant_watches(status);
CREATE INDEX idx_assistant_watches_target ON assistant_watches(target_session_id);
CREATE TABLE manager_chats (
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
CREATE TABLE assistant_cards (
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
      , outbound_error TEXT);
CREATE INDEX idx_assistant_cards_created ON assistant_cards(created_at);
CREATE INDEX idx_assistant_cards_open ON assistant_cards(status, kind);
CREATE TABLE assistant_notes (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        text TEXT NOT NULL,
        source TEXT NOT NULL CHECK (source IN ('user','assistant')),
        unverified INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
      );
CREATE TABLE manager_project_settings (
        project_key TEXT PRIMARY KEY,
        digest INTEGER NOT NULL DEFAULT 1,
        telegram_detail TEXT NOT NULL DEFAULT 'full' CHECK (telegram_detail IN ('full','title')),
        rules_approved TEXT,
        rules_accepted TEXT,
        rules_proposed TEXT,
        rules_pending_hash TEXT,
        rules_approved_at INTEGER
      );
CREATE TABLE extension_session_bindings (
        session_id TEXT PRIMARY KEY,
        extension_id TEXT NOT NULL,
        instructions TEXT,
        toolsets_json TEXT NOT NULL DEFAULT '[]',
        tool_policy_json TEXT,
        updated_at TEXT NOT NULL
      , extension_removed_at TEXT);
CREATE INDEX idx_extension_session_bindings_ext ON extension_session_bindings(extension_id);
CREATE TABLE extension_mcp_toolsets (
        extension_id TEXT NOT NULL,
        toolset_id TEXT NOT NULL,
        tools_json TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (extension_id, toolset_id)
      );
CREATE TABLE "schedules" (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        name            TEXT NOT NULL,
        cron_expr       TEXT NOT NULL,
        provider_id     TEXT NOT NULL,
        project_path    TEXT NOT NULL,
        prompt          TEXT NOT NULL,
        permission_mode TEXT NOT NULL DEFAULT 'bypassPermissions',
        max_turns       INTEGER,
        timeout_ms      INTEGER NOT NULL DEFAULT 1800000,
        enabled         INTEGER NOT NULL DEFAULT 1,
        session_id      TEXT,
        last_run_at     TEXT,
        next_fire_at    TEXT,
        created_at      TEXT NOT NULL DEFAULT (datetime('now')),
        updated_at      TEXT NOT NULL DEFAULT (datetime('now'))
      , kind TEXT NOT NULL DEFAULT 'prompt' CHECK(kind IN ('prompt', 'script', 'session')), mode TEXT NOT NULL DEFAULT 'tick' CHECK (mode IN ('tick', 'always-on')), description TEXT NOT NULL DEFAULT '', script TEXT, inputs_json TEXT NOT NULL DEFAULT '[]', input_values_json TEXT NOT NULL DEFAULT '{}', secrets_enc TEXT, state_json TEXT, target_session_id TEXT, timezone TEXT, recurring INTEGER NOT NULL DEFAULT 1, pending_since TEXT, paused_reason TEXT, task_id TEXT, attention_dismissed TEXT, created_by_session_id TEXT);
CREATE INDEX idx_schedules_enabled_next ON schedules(enabled, next_fire_at);
CREATE INDEX idx_schedules_target_session ON schedules(target_session_id);
CREATE TABLE vault_keys (
        tier TEXT PRIMARY KEY CHECK (tier IN ('secure', 'sealed')),
        kdf TEXT NOT NULL,
        kdf_params TEXT NOT NULL,
        salt BLOB NOT NULL,
        dek_nonce BLOB NOT NULL,
        wrapped_dek BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        failed_attempts INTEGER NOT NULL DEFAULT 0,
        locked_until INTEGER NOT NULL DEFAULT 0
      );
CREATE TABLE vault_items (
        id TEXT PRIMARY KEY,
        tier TEXT NOT NULL CHECK (tier IN ('public', 'secure', 'sealed')),
        name TEXT NOT NULL,
        kind TEXT NOT NULL,
        value_plain TEXT,
        ciphertext BLOB,
        nonce BLOB,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        CHECK (
          (tier = 'public' AND value_plain IS NOT NULL AND ciphertext IS NULL AND nonce IS NULL)
          OR (tier <> 'public' AND value_plain IS NULL AND ciphertext IS NOT NULL AND nonce IS NOT NULL)
        )
      );
CREATE INDEX idx_vault_items_tier ON vault_items(tier);
CREATE TABLE task_projects (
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
CREATE TABLE task_statuses (
    id TEXT PRIMARY KEY,
    project_key TEXT NOT NULL,
    name TEXT NOT NULL,
    base_group TEXT NOT NULL CHECK (base_group IN ('not_started','active','waiting','closed')),
    closed_as TEXT CHECK (closed_as IN ('done','dropped') OR closed_as IS NULL),
    position INTEGER NOT NULL DEFAULT 0,
    UNIQUE (project_key, name COLLATE NOCASE)
  );
CREATE TABLE task_members (
    id TEXT PRIMARY KEY,
    project_key TEXT NOT NULL,
    name TEXT NOT NULL,
    jira_account_id TEXT,
    github_login TEXT,
    slack_user_id TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    archived_at INTEGER
  );
CREATE TABLE task_field_defs (
    project_key TEXT NOT NULL,
    key TEXT NOT NULL,
    label TEXT NOT NULL,
    type TEXT NOT NULL CHECK (type IN ('text','number','select','date','link')),
    options_json TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (project_key, key)
  );
CREATE TABLE tasks (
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
    deleted_at INTEGER, snoozed_until TEXT, snooze_until_change INTEGER NOT NULL DEFAULT 0, snoozed_at INTEGER, resurfaced_at INTEGER,
    UNIQUE (project_key, number)
  );
CREATE INDEX idx_tasks_project_open ON tasks(project_key, deleted_at, closed_at);
CREATE INDEX idx_tasks_parent ON tasks(parent_id);
CREATE INDEX idx_tasks_working_session ON tasks(working_session_id);
CREATE TABLE task_links (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('jira','pr','session','url')),
    ref TEXT NOT NULL,
    label TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    added_at INTEGER NOT NULL,
    UNIQUE (task_id, kind, ref)
  );
CREATE TABLE task_link_state (
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    project_key TEXT NOT NULL,
    state_json TEXT,
    error TEXT,
    checked_at INTEGER,
    changed_at INTEGER, snooze_changed_at INTEGER,
    PRIMARY KEY (kind, ref, project_key)
  );
CREATE TABLE task_child_checks (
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
CREATE TABLE task_history (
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
CREATE INDEX idx_task_history_task ON task_history(task_id, at);
CREATE INDEX idx_task_history_project ON task_history(project_key, id);
CREATE INDEX idx_task_history_at ON task_history(at);
CREATE INDEX idx_tasks_snoozed ON tasks(project_key) WHERE snoozed_until IS NOT NULL OR snooze_until_change = 1;
CREATE INDEX idx_schedules_task ON schedules(task_id);
CREATE TABLE vault_attachments (
        id TEXT PRIMARY KEY,
        item_id TEXT NOT NULL,
        tier TEXT NOT NULL CHECK (tier IN ('secure', 'sealed')),
        label TEXT NOT NULL,
        mime TEXT NOT NULL,
        size INTEGER NOT NULL,
        file_id TEXT NOT NULL UNIQUE,
        meta_nonce BLOB NOT NULL,
        meta_ciphertext BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
      );
CREATE INDEX idx_vault_attachments_item ON vault_attachments(item_id);
CREATE TABLE assistant_setting_changes (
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
CREATE INDEX idx_assistant_setting_changes_at ON assistant_setting_changes(at);
CREATE INDEX idx_schedules_created_by ON schedules(created_by_session_id);
CREATE TABLE approval_rules (
        id TEXT PRIMARY KEY,
        project_key TEXT NOT NULL,
        project_name TEXT NOT NULL,
        kind TEXT NOT NULL,
        pattern TEXT NOT NULL,
        label TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        created_via TEXT NOT NULL,
        last_used_at INTEGER,
        use_count INTEGER NOT NULL DEFAULT 0,
        UNIQUE (project_key, kind, pattern)
      );
CREATE TABLE approval_pattern_tallies (
        project_key TEXT NOT NULL,
        kind TEXT NOT NULL,
        pattern TEXT NOT NULL,
        approvals INTEGER NOT NULL DEFAULT 0,
        last_at INTEGER NOT NULL,
        PRIMARY KEY (project_key, kind, pattern)
      );
CREATE TABLE peer_relay_mailboxes (
    id TEXT PRIMARY KEY,
    relay_url TEXT NOT NULL UNIQUE,
    mailbox_id TEXT NOT NULL,
    read_key_enc TEXT NOT NULL,
    cursor TEXT,
    created_at INTEGER NOT NULL
  );
CREATE TABLE peer_connections (
    id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    peer_claimed_name TEXT NOT NULL DEFAULT '',
    peer_fingerprint TEXT NOT NULL,
    peer_identity_pub TEXT NOT NULL,
    my_role TEXT NOT NULL CHECK (my_role IN ('inviter','acceptor')),
    status TEXT NOT NULL DEFAULT 'pending_confirm' CHECK (status IN ('pending_confirm','active','paused','closed')),
    my_confirmed_at INTEGER,
    peer_confirmed_at INTEGER,
    invite_accepted_by TEXT CHECK (invite_accepted_by IN ('user','assistant')),
    root_key_enc TEXT NOT NULL,
    conn_tag TEXT NOT NULL UNIQUE,
    transport TEXT NOT NULL CHECK (transport IN ('relay','tailscale')),
    relay_mailbox_id TEXT REFERENCES peer_relay_mailboxes(id) ON DELETE SET NULL,
    peer_relay_url TEXT,
    peer_mailbox_id TEXT,
    peer_send_cap_enc TEXT,
    my_send_cap_hash TEXT,
    tailscale_host TEXT,
    inbound_token_hash TEXT,
    outbound_token_enc TEXT,
    session_id TEXT UNIQUE,
    provider_id TEXT NOT NULL DEFAULT 'claude',
    project_key TEXT,
    preset TEXT NOT NULL CHECK (preset IN ('mine','other')),
    scope TEXT NOT NULL DEFAULT 'project' CHECK (scope IN ('project','machine')),
    permission TEXT NOT NULL CHECK (permission IN ('read','ask','auto')),
    outgoing TEXT NOT NULL CHECK (outgoing IN ('ask','filtered','free')),
    allow_child_sessions INTEGER NOT NULL DEFAULT 0,
    daily_msg_limit INTEGER NOT NULL,
    daily_token_limit INTEGER NOT NULL,
    max_auto_exchanges INTEGER NOT NULL,
    auto_exchanges INTEGER NOT NULL DEFAULT 0,
    quiet_start INTEGER,
    quiet_end INTEGER,
    model TEXT,
    account_id TEXT,
    instructions TEXT NOT NULL DEFAULT '',
    send_seq INTEGER NOT NULL DEFAULT 0,
    recv_seq INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    closed_at INTEGER,
    closed_reason TEXT,
    CHECK (scope = 'project' OR preset = 'mine')
  );
CREATE INDEX idx_peer_connections_status ON peer_connections(status);
CREATE TABLE peer_invites (
    id TEXT PRIMARY KEY,
    code_hash TEXT NOT NULL UNIQUE,
    eph_priv_enc TEXT NOT NULL,
    nonce_enc TEXT NOT NULL,
    commitment TEXT NOT NULL,
    pair_secret_hash TEXT NOT NULL,
    pair_mailbox_id TEXT,
    label TEXT NOT NULL DEFAULT '',
    transport TEXT NOT NULL CHECK (transport IN ('relay','tailscale')),
    preset TEXT NOT NULL CHECK (preset IN ('mine','other')),
    expires_at INTEGER NOT NULL,
    used_at INTEGER,
    created_by TEXT NOT NULL CHECK (created_by IN ('user','assistant')),
    connection_id TEXT REFERENCES peer_connections(id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL
  );
CREATE INDEX idx_peer_invites_expires ON peer_invites(expires_at);
CREATE TABLE peer_messages (
    id TEXT PRIMARY KEY,
    connection_id TEXT NOT NULL REFERENCES peer_connections(id) ON DELETE CASCADE,
    direction TEXT NOT NULL CHECK (direction IN ('in','out')),
    seq INTEGER,
    kind TEXT NOT NULL CHECK (kind IN ('msg','confirm','grant','close')),
    status TEXT NOT NULL,
    envelope_enc TEXT,
    body_enc TEXT,
    bytes INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER,
    approval_id TEXT,
    wait_id TEXT,
    reply_to INTEGER,
    expects_reply INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    delivered_at INTEGER,
    UNIQUE (connection_id, direction, seq),
    CHECK ((direction = 'out' AND status IN ('queued','awaiting_approval','in_flight','delivered','failed','dropped')) OR (direction = 'in' AND status IN ('received','held_quiet','held_limit','delivering','delivered_to_chat','dropped'))),
    CHECK (direction = 'out' OR seq IS NOT NULL)
  );
CREATE INDEX idx_peer_messages_queue ON peer_messages(connection_id, direction, status);
CREATE INDEX idx_peer_messages_retry ON peer_messages(status, next_attempt_at);
CREATE INDEX idx_peer_messages_created ON peer_messages(created_at);
CREATE TABLE peer_usage (
    connection_id TEXT NOT NULL REFERENCES peer_connections(id) ON DELETE CASCADE,
    day TEXT NOT NULL,
    msgs_in INTEGER NOT NULL DEFAULT 0,
    msgs_out INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    child_tokens INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (connection_id, day)
  );
CREATE TABLE org_departments (
    id TEXT PRIMARY KEY,
    project_key TEXT NOT NULL,
    name TEXT NOT NULL,
    head_session_id TEXT,
    created_at INTEGER NOT NULL,
    archived_at INTEGER
  );
CREATE INDEX idx_org_departments_project ON org_departments(project_key);
CREATE UNIQUE INDEX idx_org_departments_name
    ON org_departments(project_key, name COLLATE NOCASE) WHERE archived_at IS NULL;
CREATE TABLE org_members (
    session_id TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL,
    project_key TEXT NOT NULL,
    title TEXT NOT NULL,
    icon TEXT NOT NULL,
    superior_session_id TEXT,
    department_id TEXT,
    created_by_kind TEXT NOT NULL CHECK (created_by_kind IN ('user','assistant','session')),
    created_by_session TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    archived_at INTEGER
  );
CREATE INDEX idx_org_members_project ON org_members(project_key);
CREATE INDEX idx_org_members_superior ON org_members(superior_session_id);
CREATE INDEX idx_org_members_department ON org_members(department_id);
CREATE TABLE org_rules (
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global','project','dept','reports','self')),
    scope_id TEXT NOT NULL,
    approved TEXT,
    accepted TEXT,
    proposed TEXT,
    pending_hash TEXT,
    approved_at INTEGER,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (scope_kind, scope_id)
  );
CREATE TABLE org_rules_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global','project','dept','reports','self')),
    scope_id TEXT NOT NULL,
    text TEXT NOT NULL,
    change TEXT NOT NULL CHECK (change IN ('user_edit','ai_added','ai_proposed','approved','declined','reverted','imported')),
    actor TEXT NOT NULL,
    at INTEGER NOT NULL
  );
CREATE INDEX idx_org_rules_history_scope ON org_rules_history(scope_kind, scope_id, at);
CREATE TABLE install_milestones (
    name TEXT PRIMARY KEY,
    at TEXT NOT NULL
  );
CREATE TRIGGER install_milestone_first_chat
    AFTER INSERT ON session_metadata
    BEGIN
      INSERT OR IGNORE INTO install_milestones (name, at) VALUES ('first_chat', datetime('now'));
    END;
