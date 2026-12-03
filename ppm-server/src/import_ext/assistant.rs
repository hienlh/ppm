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
        let mut stmt = src.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut ins_asst = tx.prepare(
            "INSERT OR IGNORE INTO assistant_sessions(id, provider, title, created)
             VALUES(?1, ?2, ?3, ?4)",
        )?;
        let mut ins_chat = tx.prepare(
            "INSERT OR IGNORE INTO chat_sessions(id, project, title, created)
             VALUES(?1, NULL, ?2, ?3)",
        )?;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let provider = r
                .get::<_, Option<String>>(1)?
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "claude".into());
            let title = r
                .get::<_, Option<String>>(2)?
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "New Chat".into());
            let created = normalize_timestamp(r.get::<_, Option<String>>(3)?.as_deref());
            if ins_asst.execute(params![id, provider, title, created])? > 0 {
                sessions += 1;
            }
            ins_chat.execute(params![id, title, created])?;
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
            for candidate in [resolved.as_str(), sid.as_str()] {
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
}
