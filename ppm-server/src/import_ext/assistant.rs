//! Family 6: Assistant (`assistant_cards`, `assistant_notes`, `assistant_watches`,
//! `assistant_telegram_bindings`, `assistant_setting_changes`, synthesized `assistant_sessions` +
//! `assistant_main` from TS `session_metadata` + `config['assistant'].main_session`), assistant
//! settings rows, plus `<home>/card-files` and `<home>/design-shots`.

use super::{copy_config_keys, copy_dir_files, copy_table, table_columns, table_exists};
use crate::storage::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::{collections::HashMap, path::Path};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub cards: usize,
    pub notes: usize,
    pub watches: usize,
    pub telegram_bindings: usize,
    pub setting_changes: usize,
    pub sessions: usize,
    pub main_session: bool,
    pub settings: usize,
}

/// Rust `assistant_cards` has 15 columns (including `outbound_error`; `copy_table` omits it
/// cleanly on older source DBs without the column).
const CARDS_COLS: &[&str] = &[
    "id",
    "kind",
    "project_key",
    "session_id",
    "title",
    "body",
    "payload_json",
    "status",
    "answer_json",
    "outbound",
    "outbound_error",
    "wake",
    "telegram_refs_json",
    "created_at",
    "updated_at",
];

const NOTES_COLS: &[&str] = &[
    "id",
    "text",
    "source",
    "unverified",
    "created_at",
    "updated_at",
];

const WATCHES_COLS: &[&str] = &[
    "id",
    "assistant_session_id",
    "target_session_id",
    "target_project",
    "target_provider",
    "created_at",
    "expires_at",
    "armed_running",
    "status",
    "last_event",
    "fired_at",
    "delivered_at",
    "event_json",
];

const BINDINGS_COLS: &[&str] = &[
    "telegram_chat_id",
    "session_id",
    "provider_id",
    "updated_at",
];

const SETTING_CHANGES_COLS: &[&str] = &[
    "id",
    "at",
    "session_id",
    "origin",
    "approval",
    "kind",
    "key",
    "label",
    "before_json",
    "after_json",
    "before_text",
    "after_text",
    "note",
    "undoes",
    "undone_at",
    "undone_by",
];

const ASSISTANT_CONFIG_KEYS: &[&str] = &[
    "assistant",
    "assistant_budget_state",
    "assistant_digest_state",
    "assistant_restart_news",
    "assistant_telegram_card_desk",
    "assistant_telegram_state",
    "assistant_wake_turns",
];

fn normalize_timestamp(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "1970-01-01T00:00:00.000Z".into();
    };
    let b = s.as_bytes();
    // Convert SQLite `YYYY-MM-DD HH:MM:SS` to ISO-8601 `YYYY-MM-DDTHH:MM:SS.000Z`.
    if s.is_ascii()
        && b.len() == 19
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b' '
        && b[13] == b':'
        && b[16] == b':'
    {
        return format!("{}T{}.000Z", &s[..10], &s[11..]);
    }
    s.to_owned()
}

fn resolve_migrated(migrations: &HashMap<String, String>, start: &str) -> String {
    let mut cur = start;
    for _ in 0..16 {
        match migrations.get(cur) {
            Some(next) if !next.is_empty() && next != cur => cur = next.as_str(),
            _ => break,
        }
    }
    cur.to_owned()
}

fn import_sessions_and_main(src: &Connection, tx: &Connection) -> Result<(usize, bool)> {
    let mut sessions = 0usize;
    let mut migrations: HashMap<String, String> = HashMap::new();

    if table_exists(src, "session_metadata")? {
        let cols = table_columns(src, "session_metadata")?;
        let has_assistant = cols.contains("assistant");
        let has_migrated = cols.contains("migrated_to");
        let provider_expr = if cols.contains("provider_id") {
            "provider_id"
        } else {
            "'claude'"
        };
        let title_expr = if cols.contains("last_known_title") {
            "last_known_title"
        } else {
            "NULL"
        };
        let created_expr = if cols.contains("created_at") {
            "created_at"
        } else {
            "NULL"
        };

        if has_migrated {
            let mut mstmt = src.prepare(
                "SELECT session_id, migrated_to FROM session_metadata WHERE migrated_to IS NOT NULL AND migrated_to <> ''",
            )?;
            let mut mrows = mstmt.query([])?;
            while let Some(r) = mrows.next()? {
                migrations.insert(r.get::<_, String>(0)?, r.get::<_, String>(1)?);
            }
        }

        let where_clause = if has_assistant {
            "assistant = 1 OR project_name = '__assistant__'"
        } else {
            "project_name = '__assistant__'"
        };
        let sql = format!(
            "SELECT session_id, {provider_expr}, {title_expr}, {created_expr}
             FROM session_metadata
             WHERE {where_clause}"
        );
        struct AsstSrcRow {
            session_id: String,
            provider_id: Option<String>,
            last_known_title: Option<String>,
            created_at: String,
        }
        let mut src_rows: Vec<AsstSrcRow> = Vec::new();
        {
            let mut stmt = src.prepare(&sql)?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                src_rows.push(AsstSrcRow {
                    session_id: r.get(0)?,
                    provider_id: r
                        .get::<_, Option<String>>(1)?
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty()),
                    last_known_title: r
                        .get::<_, Option<String>>(2)?
                        .filter(|s| !s.is_empty()),
                    created_at: normalize_timestamp(r.get::<_, Option<String>>(3)?.as_deref()),
                });
            }
        }

        let mut find_folded = tx.prepare(
            "SELECT id FROM codex_sessions WHERE thread_id=?1
             UNION SELECT id FROM antigravity_sessions WHERE acp_id=?1
             UNION SELECT id FROM cursor_sessions WHERE cli_id=?1
             LIMIT 1",
        )?;
        let mut core_provider_stmt = tx.prepare(
            "SELECT coalesce(
                (SELECT provider FROM other_chat_providers WHERE id=?1),
                CASE WHEN EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1) THEN 'codex'
                     WHEN EXISTS(SELECT 1 FROM antigravity_sessions WHERE id=?1) THEN 'antigravity'
                     WHEN EXISTS(SELECT 1 FROM cursor_sessions WHERE id=?1) THEN 'cursor'
                     ELSE NULL END
            )",
        )?;
        let mut existing_chat_stmt =
            tx.prepare("SELECT title, created FROM chat_sessions WHERE id=?1")?;

        let migration_targets: std::collections::HashSet<&str> =
            migrations.values().map(String::as_str).collect();

        // Group source rows by resolved live ID (`orig -> live` chains share one `resolved_live`)
        // so iteration order never alters `assistant_sessions.id`, `provider`, `title`, or `created`.
        struct GroupedAsst {
            first_orig: Option<String>,
            first_orig_is_root: bool,
            live_provider: Option<String>,
            alias_provider: Option<String>,
            live_title: Option<String>,
            alias_title: Option<String>,
            orig_created: Option<String>,
            live_created: Option<String>,
        }
        let mut order: Vec<String> = Vec::new();
        let mut grouped: HashMap<String, GroupedAsst> = HashMap::new();
        for row in src_rows {
            let resolved_live = resolve_migrated(&migrations, &row.session_id);
            let is_live_row = resolved_live == row.session_id;
            let entry = grouped.entry(resolved_live.clone()).or_insert_with(|| {
                order.push(resolved_live.clone());
                GroupedAsst {
                    first_orig: None,
                    first_orig_is_root: false,
                    live_provider: None,
                    alias_provider: None,
                    live_title: None,
                    alias_title: None,
                    orig_created: None,
                    live_created: None,
                }
            });
            if is_live_row {
                if entry.live_provider.is_none() {
                    entry.live_provider = row.provider_id;
                }
                if entry.live_title.is_none() {
                    entry.live_title = row.last_known_title;
                }
                if entry.live_created.is_none() {
                    entry.live_created = Some(row.created_at);
                }
            } else {
                let is_root = !migration_targets.contains(row.session_id.as_str());
                if entry.first_orig.is_none() || (is_root && !entry.first_orig_is_root) {
                    entry.first_orig = Some(row.session_id);
                    entry.first_orig_is_root = is_root;
                }
                if entry.alias_provider.is_none() {
                    entry.alias_provider = row.provider_id;
                }
                if entry.alias_title.is_none() {
                    entry.alias_title = row.last_known_title;
                }
                if entry.orig_created.is_none() && row.created_at != "1970-01-01T00:00:00.000Z" {
                    entry.orig_created = Some(row.created_at);
                }
            }
        }

        let mut ins_asst = tx.prepare(
            "INSERT OR IGNORE INTO assistant_sessions(id, provider, title, created)
             VALUES(?1, ?2, ?3, ?4)",
        )?;
        let mut ins_chat = tx.prepare(
            "INSERT OR IGNORE INTO chat_sessions(id, project, title, created)
             VALUES(?1, NULL, ?2, ?3)",
        )?;
        for resolved_live in order {
            let g = &grouped[&resolved_live];
            let folded_from_core: Option<String> = find_folded
                .query_row([&resolved_live], |r| r.get(0))
                .optional()?;
            let core_lookup_id = folded_from_core.as_deref().unwrap_or(&resolved_live);
            let core_provider: Option<String> = core_provider_stmt
                .query_row([core_lookup_id], |r| r.get::<_, Option<String>>(0))
                .optional()?
                .flatten()
                .filter(|s| !s.is_empty());
            let provider = core_provider
                .or_else(|| g.live_provider.clone())
                .or_else(|| g.alias_provider.clone())
                .unwrap_or_else(|| "claude".into());
            // Only providers with a mapping table (`codex`, `antigravity`, `cursor`) fold onto
            // `orig`; unmapped providers like `claude` must keep `resolved_live` so import, list,
            // `assistant_main`, and runtime lookup all resolve the public live ID.
            let canonical_id = if let Some(orig_id) = folded_from_core {
                orig_id
            } else if matches!(provider.as_str(), "codex" | "antigravity" | "cursor") {
                g.first_orig.clone().unwrap_or_else(|| resolved_live.clone())
            } else {
                resolved_live.clone()
            };
            let existing_chat: Option<(String, String)> = existing_chat_stmt
                .query_row([&canonical_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let (title, created) = match existing_chat {
                Some((t, c)) => (t, c),
                None => (
                    g.live_title
                        .clone()
                        .or_else(|| g.alias_title.clone())
                        .unwrap_or_else(|| "New Chat".into()),
                    g.orig_created
                        .clone()
                        .or_else(|| g.live_created.clone())
                        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".into()),
                ),
            };
            if ins_asst.execute(params![canonical_id, provider, title, created])? > 0 {
                sessions += 1;
            }
            ins_chat.execute(params![canonical_id, title, created])?;
        }
    }

    // Wire `assistant_main` from `config['assistant'].main_session.session_id` when it points to an
    // imported Claude Assistant session (respecting the FK on `assistant_sessions(id)`).
    let mut main_session = false;
    if table_exists(src, "config")? {
        let raw: Option<String> = src
            .query_row("SELECT value FROM config WHERE key='assistant'", [], |r| r.get(0))
            .optional()?;
        if let Some(sid) = raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v["main_session"]["session_id"].as_str().map(str::to_owned))
            .filter(|s| !s.is_empty())
        {
            let resolved = resolve_migrated(&migrations, &sid);
            let folded_resolved: Option<String> = tx
                .query_row(
                    "SELECT id FROM codex_sessions WHERE thread_id=?1
                     UNION SELECT id FROM antigravity_sessions WHERE acp_id=?1
                     UNION SELECT id FROM cursor_sessions WHERE cli_id=?1
                     LIMIT 1",
                    [&resolved],
                    |r| r.get(0),
                )
                .optional()?;
            let mut candidates: Vec<&str> = Vec::new();
            if let Some(ref f) = folded_resolved {
                candidates.push(f.as_str());
            }
            candidates.push(resolved.as_str());
            candidates.push(sid.as_str());
            for candidate in candidates {
                let is_claude: Option<bool> = tx
                    .query_row(
                        "SELECT provider = 'claude' FROM assistant_sessions WHERE id=?1",
                        [candidate],
                        |r| r.get(0),
                    )
                    .optional()?;
                if is_claude == Some(true) {
                    tx.execute(
                        "INSERT INTO assistant_main(singleton, session_id) VALUES(1, ?1)
                         ON CONFLICT(singleton) DO UPDATE SET session_id=excluded.session_id",
                        [candidate],
                    )?;
                    main_session = true;
                    break;
                }
            }
        }
    }

    Ok((sessions, main_session))
}

pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    let cards = copy_table(src, tx, "assistant_cards", CARDS_COLS)?;
    let notes = copy_table(src, tx, "assistant_notes", NOTES_COLS)?;
    let watches = copy_table(src, tx, "assistant_watches", WATCHES_COLS)?;
    let telegram_bindings = copy_table(src, tx, "assistant_telegram_bindings", BINDINGS_COLS)?;
    let setting_changes = copy_table(src, tx, "assistant_setting_changes", SETTING_CHANGES_COLS)?;
    let settings = copy_config_keys(src, tx, ASSISTANT_CONFIG_KEYS)?;
    let (sessions, main_session) = import_sessions_and_main(src, tx)?;
    Ok(Counts {
        cards,
        notes,
        watches,
        telegram_bindings,
        setting_changes,
        sessions,
        main_session,
        settings,
    })
}

pub(crate) fn stage_files(src_home: &Path, stage_root: &Path) -> Result<Vec<String>> {
    let mut staged = Vec::new();
    for dir_name in ["assistant", "card-files"] {
        let src = src_home.join(dir_name);
        if let Ok(meta) = std::fs::symlink_metadata(&src) {
            if !crate::storage::platform_win::is_symlink_or_reparse(&meta) && meta.is_dir() {
                let dst = stage_root.join(dir_name);
                let _ = copy_dir_files(&src, &dst, false)?;
                staged.push(dir_name.to_owned());
            }
        }
    }
    Ok(staged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    #[test]
    fn imports_assistant_cards_outbound_error_and_accepts_older_source_without_column() {
        // 1. Source with `outbound_error` column: non-null failure reason survives import verbatim.
        {
            let dst_dir = tempfile::tempdir().unwrap();
            let src = Connection::open_in_memory().unwrap();
            src.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
            src.execute(
                "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,outbound,outbound_error,wake,created_at,updated_at)
                 VALUES('c-err','needs_decision','/proj','mgr-1','Failed card','details','open','pending','400 Bad Request: message thread not found','none',1000,1001)",
                [],
            )
            .unwrap();
            src.execute(
                "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,outbound,outbound_error,wake,created_at,updated_at)
                 VALUES('c-ok','done','/proj','mgr-1','Sent card','details','open','sent',NULL,'none',1002,1003)",
                [],
            )
            .unwrap();

            let mut dst = storage::open(dst_dir.path()).unwrap();
            let tx = dst.transaction().unwrap();
            let counts = import_db(&src, &tx).unwrap();
            tx.commit().unwrap();
            assert_eq!(counts.cards, 2);

            let err_val: Option<String> = dst
                .query_row("SELECT outbound_error FROM assistant_cards WHERE id='c-err'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(err_val.as_deref(), Some("400 Bad Request: message thread not found"));

            let ok_val: Option<String> = dst
                .query_row("SELECT outbound_error FROM assistant_cards WHERE id='c-ok'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ok_val, None);
        }

        // 2. Older source DB lacking `outbound_error` column imports cleanly with NULL.
        {
            let dst_dir = tempfile::tempdir().unwrap();
            let src = Connection::open_in_memory().unwrap();
            src.execute_batch(
                "CREATE TABLE assistant_cards (
                    id TEXT PRIMARY KEY,
                    kind TEXT NOT NULL,
                    project_key TEXT,
                    session_id TEXT,
                    title TEXT NOT NULL,
                    body TEXT NOT NULL DEFAULT '',
                    payload_json TEXT,
                    status TEXT NOT NULL,
                    answer_json TEXT,
                    outbound TEXT NOT NULL DEFAULT 'pending',
                    wake TEXT NOT NULL DEFAULT 'none',
                    telegram_refs_json TEXT,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                 );
                 INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,outbound,wake,created_at,updated_at)
                 VALUES('c-legacy','needs_decision','/proj','mgr-1','Legacy card','details','open','sent','none',2000,2001);",
            )
            .unwrap();

            let mut dst = storage::open(dst_dir.path()).unwrap();
            let tx = dst.transaction().unwrap();
            let counts = import_db(&src, &tx).unwrap();
            tx.commit().unwrap();
            assert_eq!(counts.cards, 1);

            let legacy_err: Option<String> = dst
                .query_row("SELECT outbound_error FROM assistant_cards WHERE id='c-legacy'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(legacy_err, None);
        }
    }

    #[test]
    fn imports_assistant_tables_sessions_main_settings_and_files() {
        let src_dir = tempfile::tempdir().unwrap();
        let dst_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src_dir.path().join("assistant/ppm")).unwrap();
        std::fs::write(src_dir.path().join("assistant/ppm/notes.txt"), b"note").unwrap();
        std::fs::create_dir_all(src_dir.path().join("card-files")).unwrap();
        std::fs::write(src_dir.path().join("card-files/abc.bin"), b"payload").unwrap();

        let src = Connection::open_in_memory().unwrap();
        src.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
        // Add `outbound_error` conditionally in case an older schema template omitted it.
        if !table_columns(&src, "assistant_cards").unwrap().contains("outbound_error") {
            src.execute("ALTER TABLE assistant_cards ADD COLUMN outbound_error TEXT", [])
                .unwrap();
        }
        src.execute_batch(
            "CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE session_metadata(
               session_id TEXT PRIMARY KEY, project_name TEXT, project_path TEXT,
               created_at TEXT, last_known_title TEXT, provider_id TEXT,
               migrated_to TEXT, assistant INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();

        src.execute(
            "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,outbound,wake,created_at,updated_at,outbound_error)
             VALUES('c-1','needs_decision','/proj','mgr-1','Approve?','details','open','sent','none',1000,1001,'old err')",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO assistant_notes(id,text,source,unverified,created_at,updated_at)
             VALUES(3,'Remember X','user',0,1000,1001)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO assistant_watches(id,assistant_session_id,target_session_id,target_project,target_provider,created_at,expires_at,status)
             VALUES('w-1','asst-1','child-1','ppm','claude',1000,9000,'active')",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO assistant_telegram_bindings VALUES('5014775809','asst-1','claude',1000)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO assistant_setting_changes(id,at,origin,approval,kind,key,label)
             VALUES(1,1000,'ppm','user','setting','theme','Theme')",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO session_metadata(session_id,project_name,project_path,created_at,last_known_title,provider_id,assistant)
             VALUES('asst-1','__assistant__','/home/.ppm/assistant/ppm','2026-11-27 06:47:38','Main Desk','claude',1)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO session_metadata(session_id,project_name,project_path,created_at,last_known_title,provider_id,assistant)
             VALUES('normal-1','ppm','/proj','2026-11-27 06:47:38','Dev','claude',0)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO config VALUES('assistant','{\"main_session\":{\"provider_id\":\"claude\",\"session_id\":\"asst-1\"},\"digest\":{\"enabled\":true,\"time\":\"08:00\"}}')",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO config VALUES('assistant_telegram_state','{\"offset\":42}')",
            [],
        )
        .unwrap();

        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        let counts = import_db(&src, &tx).unwrap();
        tx.commit().unwrap();
        let staged = stage_files(src_dir.path(), dst_dir.path()).unwrap();

        assert_eq!(
            counts,
            Counts {
                cards: 1,
                notes: 1,
                watches: 1,
                telegram_bindings: 1,
                setting_changes: 1,
                sessions: 1,
                main_session: true,
                settings: 2,
            }
        );
        assert_eq!(staged, vec!["assistant".to_string(), "card-files".to_string()]);

        let main: String = dst
            .query_row("SELECT session_id FROM assistant_main WHERE singleton=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(main, "asst-1");

        let created: String = dst
            .query_row("SELECT created FROM assistant_sessions WHERE id='asst-1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(created, "2026-11-27T06:47:38.000Z");

        // Ensure chat_sessions row has project=NULL so GET /api/project/__assistant__/chat/sessions lists it.
        let proj: Option<String> = dst
            .query_row("SELECT project FROM chat_sessions WHERE id='asst-1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(proj, None);

        let card_err: Option<String> = dst
            .query_row("SELECT outbound_error FROM assistant_cards WHERE id='c-1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(card_err.as_deref(), Some("old err"));

        assert_eq!(std::fs::read(dst_dir.path().join("card-files/abc.bin")).unwrap(), b"payload");
        assert_eq!(std::fs::read(dst_dir.path().join("assistant/ppm/notes.txt")).unwrap(), b"note");
    }

    #[test]
    fn import_db_does_not_duplicate_migrated_codex_assistant_rows() {
        let dst_dir = tempfile::tempdir().unwrap();
        let src = Connection::open_in_memory().unwrap();
        src.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
        src.execute_batch(
            "CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE session_metadata(
               session_id TEXT PRIMARY KEY, project_name TEXT, project_path TEXT,
               created_at TEXT, last_known_title TEXT, provider_id TEXT,
               migrated_to TEXT, assistant INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();
        src.execute(
            "INSERT INTO session_metadata VALUES('cx-orig','__assistant__','/old/assistant/ppm','2026-12-01 00:02:00','Old','codex','cx-live',1)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO session_metadata VALUES('cx-live','__assistant__','/old/assistant/ppm','2026-12-01 00:02:05','Live','codex',NULL,1)",
            [],
        )
        .unwrap();

        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        // Simulate core `import::chat_sessions::run` having already folded `cx-orig -> cx-live`.
        tx.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES('cx-orig',NULL,'Rollout Title','2026-12-01T00:02:00.000Z')",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO codex_sessions(id,thread_id) VALUES('cx-orig','cx-live')",
            [],
        )
        .unwrap();

        let counts = import_db(&src, &tx).unwrap();
        tx.commit().unwrap();

        assert_eq!(counts.sessions, 1);
        let chat_count: i64 = dst
            .query_row("SELECT count(*) FROM chat_sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(chat_count, 1, "must not insert duplicate chat_sessions row for cx-live");
        let (asst_id, asst_title): (String, String) = dst
            .query_row("SELECT id, title FROM assistant_sessions", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(asst_id, "cx-orig");
        assert_eq!(asst_title, "Rollout Title");
    }

    #[test]
    fn folded_provider_derives_from_core_and_live_in_both_iteration_orders_and_blocks_codex_main() {
        use crate::import::{run_import, ImportOptions};

        for orig_first in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let src_db = tmp.path().join("src.db");
            let src_home = tmp.path().join("src-home");
            let dest_home = tmp.path().join("dest-home");
            std::fs::create_dir_all(&src_home).unwrap();

            let conn = Connection::open(&src_db).unwrap();
            conn.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
            conn.execute_batch(
                "CREATE TABLE projects(id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, path TEXT NOT NULL, sort_order INTEGER DEFAULT 0);
                 CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE session_metadata(
                   session_id TEXT PRIMARY KEY, project_name TEXT, project_path TEXT,
                   created_at TEXT, tag_id INTEGER, unread_count INTEGER, unread_type TEXT,
                   last_known_title TEXT, provider_id TEXT, codex_account_id TEXT,
                   account_id TEXT, migrated_to TEXT, design_slug TEXT,
                   permission_mode TEXT, spawned_by TEXT, assistant INTEGER
                 );
                 CREATE TABLE session_titles(session_id TEXT PRIMARY KEY, title TEXT);",
            )
            .unwrap();

            let insert_orig = "INSERT INTO session_metadata VALUES('cx-orig','__assistant__','/src/assistant/ppm','2026-12-01 00:02:00',NULL,0,NULL,'Orig',NULL,NULL,NULL,'cx-live',NULL,NULL,NULL,1)";
            let insert_live = "INSERT INTO session_metadata VALUES('cx-live','__assistant__','/src/assistant/ppm','2026-12-01 00:02:05',NULL,0,NULL,'Live','codex',NULL,NULL,NULL,NULL,NULL,NULL,1)";
            if orig_first {
                conn.execute(insert_orig, []).unwrap();
                conn.execute(insert_live, []).unwrap();
            } else {
                conn.execute(insert_live, []).unwrap();
                conn.execute(insert_orig, []).unwrap();
            }
            // Point main_session at cx-live: because the folded session is Codex (NOT Claude),
            // assistant_main must NOT adopt it in either iteration order.
            conn.execute(
                "INSERT INTO config VALUES('assistant','{\"main_session\":{\"provider_id\":\"claude\",\"session_id\":\"cx-live\"}}')",
                [],
            )
            .unwrap();
            drop(conn);

            run_import(&ImportOptions {
                source_db: src_db,
                source_home: Some(src_home),
                dest_home: dest_home.clone(),
                json: false,
                include_large_dbs: false,
            })
            .unwrap();

            let db = storage::open(&dest_home).unwrap();
            let (asst_id, provider): (String, String) = db
                .query_row("SELECT id, provider FROM assistant_sessions", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(asst_id, "cx-orig", "orig_first={orig_first}");
            assert_eq!(provider, "codex", "orig_first={orig_first}");

            let main_count: i64 = db
                .query_row("SELECT count(*) FROM assistant_main", [], |r| r.get(0))
                .unwrap();
            assert_eq!(
                main_count, 0,
                "Codex Assistant session must not become assistant_main (orig_first={orig_first})"
            );
        }
    }

    #[test]
    fn migrated_claude_assistant_preserves_live_id_across_import_list_and_main_resolution() {
        use crate::import::{run_import, ImportOptions};

        let cl_orig = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1";
        let cl_live = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb2";
        let proj_orig = "cccccccc-cccc-4ccc-8ccc-ccccccccccc3";
        let proj_live = "dddddddd-dddd-4ddd-8ddd-ddddddddddd4";

        for orig_first in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let src_db = tmp.path().join("src.db");
            let src_home = tmp.path().join("source-alpha");
            let dest_home = tmp.path().join("dest-beta");
            let proj_dir = tmp.path().join("proj-demo");
            let claude_base = tmp.path().join("claude-base");
            let src_asst_dir = crate::api::assistant_work_dir(&src_home);
            std::fs::create_dir_all(&src_asst_dir).unwrap();
            std::fs::create_dir_all(&proj_dir).unwrap();

            // Write real Claude JSONL transcripts ONLY under the live IDs (no orig .jsonl).
            let asst_jsonl = crate::chat::history::project_transcript_dir_in(
                &claude_base,
                &src_asst_dir.to_string_lossy(),
            )
            .join(format!("{cl_live}.jsonl"));
            std::fs::create_dir_all(asst_jsonl.parent().unwrap()).unwrap();
            std::fs::write(
                &asst_jsonl,
                format!(
                    "{}\n",
                    serde_json::json!({"type":"user","message":{"role":"user","content":"Migrated Claude Main"}})
                ),
            )
            .unwrap();

            let proj_jsonl = crate::chat::history::project_transcript_dir_in(
                &claude_base,
                &proj_dir.to_string_lossy(),
            )
            .join(format!("{proj_live}.jsonl"));
            std::fs::create_dir_all(proj_jsonl.parent().unwrap()).unwrap();
            std::fs::write(
                &proj_jsonl,
                format!(
                    "{}\n",
                    serde_json::json!({"type":"user","message":{"role":"user","content":"Migrated Project Claude"}})
                ),
            )
            .unwrap();

            let conn = Connection::open(&src_db).unwrap();
            conn.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
            conn.execute_batch(
                "CREATE TABLE projects(id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, path TEXT NOT NULL, sort_order INTEGER DEFAULT 0);
                 CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE session_metadata(
                   session_id TEXT PRIMARY KEY, project_name TEXT, project_path TEXT,
                   created_at TEXT, tag_id INTEGER, unread_count INTEGER, unread_type TEXT,
                   last_known_title TEXT, provider_id TEXT, codex_account_id TEXT,
                   account_id TEXT, migrated_to TEXT, design_slug TEXT,
                   permission_mode TEXT, spawned_by TEXT, assistant INTEGER
                 );
                 CREATE TABLE session_titles(session_id TEXT PRIMARY KEY, title TEXT);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO projects(id, name, path, sort_order) VALUES(1, 'demo', ?1, 0)",
                [proj_dir.to_string_lossy().as_ref()],
            )
            .unwrap();

            let insert_asst_orig = |c: &Connection| {
                c.execute(
                    "INSERT INTO session_metadata VALUES(?1,'__assistant__',?2,'2026-12-01 00:01:00',NULL,0,NULL,'Old Orig',NULL,NULL,NULL,?3,NULL,NULL,NULL,1)",
                    params![cl_orig, src_asst_dir.to_string_lossy().as_ref(), cl_live],
                )
                .unwrap();
            };
            let insert_asst_live = |c: &Connection| {
                c.execute(
                    "INSERT INTO session_metadata VALUES(?1,'__assistant__',?2,'2026-12-01 00:01:05',NULL,0,NULL,'Live Meta','claude',NULL,NULL,NULL,NULL,NULL,NULL,1)",
                    params![cl_live, src_asst_dir.to_string_lossy().as_ref()],
                )
                .unwrap();
            };
            if orig_first {
                insert_asst_orig(&conn);
                insert_asst_live(&conn);
            } else {
                insert_asst_live(&conn);
                insert_asst_orig(&conn);
            }
            conn.execute(
                "INSERT INTO session_metadata VALUES(?1,'demo',?2,'2026-12-01 00:02:00',NULL,0,NULL,'Proj Orig','claude',NULL,NULL,?3,NULL,NULL,NULL,0)",
                params![proj_orig, proj_dir.to_string_lossy().as_ref(), proj_live],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session_metadata VALUES(?1,'demo',?2,'2026-12-01 00:02:05',NULL,0,NULL,'Proj Live','claude',NULL,NULL,NULL,NULL,NULL,NULL,0)",
                params![proj_live, proj_dir.to_string_lossy().as_ref()],
            )
            .unwrap();
            // Explicitly point assistant.main_session.session_id at cl_live.
            conn.execute(
                "INSERT INTO config VALUES('assistant', ?1)",
                [serde_json::json!({"main_session":{"provider_id":"claude","session_id":cl_live}}).to_string()],
            )
            .unwrap();
            drop(conn);

            run_import(&ImportOptions {
                source_db: src_db,
                source_home: Some(src_home),
                dest_home: dest_home.clone(),
                json: false,
                include_large_dbs: false,
            })
            .unwrap();

            let db = storage::open(&dest_home).unwrap();
            let asst_rows: Vec<(String, String)> = {
                let mut st = db.prepare("SELECT id, provider FROM assistant_sessions").unwrap();
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap()
                    .map(|r| r.unwrap())
                    .collect()
            };
            assert_eq!(
                asst_rows,
                vec![(cl_live.to_string(), "claude".to_string())],
                "Claude Assistant must preserve live ID (orig_first={orig_first})"
            );

            let chat_asst_ids: Vec<String> = {
                let mut st = db
                    .prepare("SELECT id FROM chat_sessions WHERE project IS NULL")
                    .unwrap();
                st.query_map([], |r| r.get(0))
                    .unwrap()
                    .map(|r| r.unwrap())
                    .collect()
            };
            assert_eq!(chat_asst_ids, vec![cl_live.to_string()], "orig_first={orig_first}");

            assert_eq!(
                crate::assistant::sessions::main_id(&db).unwrap().as_deref(),
                Some(cl_live),
                "assistant_main must import and return live ID (orig_first={orig_first})"
            );
            assert_eq!(
                crate::assistant::sessions::resolve_assistant(&db, cl_live).unwrap(),
                Some((cl_live.to_string(), cl_live.to_string(), "claude".to_string())),
                "runtime resolver must resolve live ID (orig_first={orig_first})"
            );

            let asst_list = crate::chat::sessions::list_sessions_inner(
                &db,
                &dest_home,
                crate::assistant::sessions::PROJECT,
                None,
                "",
                50,
                0,
                Some(&claude_base),
            )
            .unwrap();
            let asst_sessions = asst_list["sessions"].as_array().unwrap();
            assert_eq!(asst_sessions.len(), 1, "orig_first={orig_first}: {asst_sessions:?}");
            assert_eq!(asst_sessions[0]["id"], cl_live);
            assert_eq!(asst_sessions[0]["title"], "Migrated Claude Main");

            let proj_list = crate::chat::sessions::list_sessions_inner(
                &db,
                &dest_home,
                "demo",
                None,
                "",
                50,
                0,
                Some(&claude_base),
            )
            .unwrap();
            let proj_sessions = proj_list["sessions"].as_array().unwrap();
            assert_eq!(proj_sessions.len(), 1, "orig_first={orig_first}: {proj_sessions:?}");
            assert_eq!(proj_sessions[0]["id"], proj_live);
            assert_eq!(proj_sessions[0]["title"], "Migrated Project Claude");
        }
    }
}
