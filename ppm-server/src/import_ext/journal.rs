//! Family 3: Journal (`journal_pages`, `journal_history`, `journal_runs`) plus `ai.journal`
//! settings (`daily_summary`, `summary_time`).
//!
//! Schema mapping from TS -> Rust:
//! - `journal_pages`:
//!   `(project_key, day, body, revision, updated_at, updated_by_kind, updated_by_session, updated_by_label)`
//!   -> `(project, day, body, revision, updated, actor)`
//! - `journal_history`:
//!   `(id, project_key, day, previous_body, revision, at, actor_kind, actor_session_id, actor_label, kind, undo_of, undone_by)`
//!   -> `(id, project, day, previous, revision, at, actor, kind, undo_of, undone_by)`
//! - `actor` JSON matches TS `journal-store.ts`: `{"kind": ..., "label": ...}` with `"sessionId"`
//!   included only when `session` is present and non-empty.

use super::{copy_table, table_exists};
use crate::storage::Result;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub pages: usize,
    pub history: usize,
    pub runs: usize,
    pub settings_patched: bool,
}

const RUNS_COLS: &[&str] = &["day", "ran_at", "projects", "error"];

fn encode_actor(kind: &str, label: &str, session_id: Option<&str>) -> String {
    match session_id.filter(|s| !s.is_empty()) {
        Some(sid) => json!({"kind": kind, "label": label, "sessionId": sid}).to_string(),
        None => json!({"kind": kind, "label": label}).to_string(),
    }
}

fn valid_hhmm(value: &str) -> bool {
    matches!(
        value.as_bytes(),
        [h1, h2, b':', b'0'..=b'5', b'0'..=b'9']
            if matches!((h1, h2), (b'0'..=b'1', b'0'..=b'9') | (b'2', b'0'..=b'3'))
    )
}

fn import_pages(src: &Connection, tx: &Connection) -> Result<usize> {
    if !table_exists(src, "journal_pages")? {
        return Ok(0);
    }
    let mut select = src.prepare(
        "SELECT project_key, day, body, revision, updated_at, updated_by_kind, updated_by_session, updated_by_label
         FROM journal_pages",
    )?;
    let mut insert = tx.prepare(
        "INSERT INTO journal_pages(project, day, body, revision, updated, actor)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    let mut rows = select.query([])?;
    let mut count = 0usize;
    while let Some(r) = rows.next()? {
        let project: String = r.get(0)?;
        let day: String = r.get(1)?;
        let body: String = r.get(2)?;
        let revision: i64 = r.get(3)?;
        let updated: i64 = r.get(4)?;
        let kind: String = r.get(5)?;
        let session: Option<String> = r.get(6)?;
        let label: String = r.get(7)?;
        let actor = encode_actor(&kind, &label, session.as_deref());
        insert.execute(params![project, day, body, revision, updated, actor])?;
        count += 1;
    }
    Ok(count)
}

fn import_history(src: &Connection, tx: &Connection) -> Result<usize> {
    if !table_exists(src, "journal_history")? {
        return Ok(0);
    }
    let mut select = src.prepare(
        "SELECT id, project_key, day, previous_body, revision, at, actor_kind, actor_session_id, actor_label, kind, undo_of, undone_by
         FROM journal_history
         ORDER BY id",
    )?;
    let mut insert = tx.prepare(
        "INSERT INTO journal_history(id, project, day, previous, revision, at, actor, kind, undo_of, undone_by)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;
    let mut rows = select.query([])?;
    let mut count = 0usize;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let project: String = r.get(1)?;
        let day: String = r.get(2)?;
        let previous: String = r.get(3)?;
        let revision: i64 = r.get(4)?;
        let at: i64 = r.get(5)?;
        let actor_kind: String = r.get(6)?;
        let actor_session: Option<String> = r.get(7)?;
        let actor_label: String = r.get(8)?;
        let kind: String = r.get(9)?;
        let undo_of: Option<i64> = r.get(10)?;
        let undone_by: Option<i64> = r.get(11)?;
        let actor = encode_actor(&actor_kind, &actor_label, actor_session.as_deref());
        insert.execute(params![
            id, project, day, previous, revision, at, actor, kind, undo_of, undone_by
        ])?;
        count += 1;
    }
    Ok(count)
}

fn import_journal_settings(src: &Connection, tx: &Connection) -> Result<bool> {
    if !table_exists(src, "config")? {
        return Ok(false);
    }
    let raw: Option<String> = src
        .query_row("SELECT value FROM config WHERE key='ai'", [], |r| r.get(0))
        .ok();
    let Some(raw) = raw else {
        return Ok(false);
    };
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return Ok(false),
    };
    let Some(journal) = parsed.get("journal").and_then(Value::as_object) else {
        return Ok(false);
    };
    let mut patch = serde_json::Map::new();
    if let Some(daily) = journal.get("daily_summary").and_then(Value::as_bool) {
        patch.insert("daily_summary".into(), json!(daily));
    }
    if let Some(time) = journal
        .get("summary_time")
        .and_then(Value::as_str)
        .filter(|t| valid_hhmm(t))
    {
        patch.insert("summary_time".into(), json!(time));
    }
    if patch.is_empty() {
        return Ok(false);
    }
    let wrapped = json!({"journal": Value::Object(patch)}).to_string();
    tx.execute(
        "INSERT INTO settings(key, value) VALUES('ai', ?1)
         ON CONFLICT(key) DO UPDATE SET value=json_patch(value, ?1)",
        [wrapped],
    )?;
    Ok(true)
}

pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    let runs = copy_table(src, tx, "journal_runs", RUNS_COLS)?;
    let pages = import_pages(src, tx)?;
    let history = import_history(src, tx)?;
    let settings_patched = import_journal_settings(src, tx)?;
    Ok(Counts {
        pages,
        history,
        runs,
        settings_patched,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    #[test]
    fn maps_ts_journal_pages_history_runs_and_preserves_ai_journal_settings() {
        let src = Connection::open_in_memory().unwrap();
        src.execute_batch(
            "CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE journal_runs(day TEXT PRIMARY KEY, ran_at INTEGER NOT NULL, projects INTEGER NOT NULL, error TEXT);
             CREATE TABLE journal_pages(
               project_key TEXT NOT NULL, project_path TEXT, day TEXT NOT NULL, body TEXT NOT NULL,
               revision INTEGER NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
               updated_by_kind TEXT NOT NULL, updated_by_session TEXT, updated_by_label TEXT NOT NULL,
               PRIMARY KEY(project_key, day)
             );
             CREATE TABLE journal_history(
               id INTEGER PRIMARY KEY AUTOINCREMENT, project_key TEXT NOT NULL, day TEXT NOT NULL,
               at INTEGER NOT NULL, actor_kind TEXT NOT NULL, actor_session_id TEXT, actor_label TEXT NOT NULL,
               kind TEXT NOT NULL, previous_body TEXT NOT NULL, revision INTEGER NOT NULL,
               undo_of INTEGER, undone_by INTEGER
             );",
        )
        .unwrap();

        src.execute(
            "INSERT INTO journal_runs VALUES('2026-12-02', 1796200000000, 4, NULL)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO journal_pages VALUES('/proj', '/proj', '2026-12-02', '# Notes\n- hi', 3, 1000, 2000, 'chat', 'sess-1', 'Dev chat')",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO journal_pages VALUES('__all__', NULL, '2026-12-02', '## Summary', 1, 1000, 2100, 'daily_job', NULL, 'Daily summary')",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO journal_history VALUES(15, '/proj', '2026-12-02', 1900, 'chat', 'sess-1', 'Dev chat', 'append', '', 1, NULL, 16)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO journal_history VALUES(16, '/proj', '2026-12-02', 2000, 'user', '', 'You', 'undo', 'old', 2, 15, NULL)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO config VALUES('ai', '{\"default_provider\":\"claude\",\"journal\":{\"daily_summary\":false,\"summary_time\":\"22:30\"}}')",
            [],
        )
        .unwrap();

        let dst_dir = tempfile::tempdir().unwrap();
        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        // Pre-populate settings['ai'] as import.rs does, to verify json_patch merges cleanly.
        tx.execute(
            "INSERT INTO settings(key, value) VALUES('ai', '{\"default_provider\":\"claude\"}')",
            [],
        )
        .unwrap();
        let counts = import_db(&src, &tx).unwrap();
        tx.commit().unwrap();

        assert_eq!(
            counts,
            Counts {
                pages: 2,
                history: 2,
                runs: 1,
                settings_patched: true,
            }
        );

        let actor_chat: String = dst
            .query_row(
                "SELECT actor FROM journal_pages WHERE project='/proj' AND day='2026-12-02'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&actor_chat).unwrap(),
            json!({"kind": "chat", "label": "Dev chat", "sessionId": "sess-1"})
        );

        let actor_job: String = dst
            .query_row(
                "SELECT actor FROM journal_pages WHERE project='__all__' AND day='2026-12-02'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&actor_job).unwrap(),
            json!({"kind": "daily_job", "label": "Daily summary"})
        );

        // Empty session string in history omits sessionId, matching JS truthiness.
        let hist_actor: String = dst
            .query_row("SELECT actor FROM journal_history WHERE id=16", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&hist_actor).unwrap(),
            json!({"kind": "user", "label": "You"})
        );

        let ai: Value = serde_json::from_str(
            &dst.query_row::<String, _, _>("SELECT value FROM settings WHERE key='ai'", [], |r| {
                r.get(0)
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(ai["default_provider"], "claude");
        assert_eq!(ai["journal"]["daily_summary"], false);
        assert_eq!(ai["journal"]["summary_time"], "22:30");
    }
}
