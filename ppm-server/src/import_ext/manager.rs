//! Family 5: Manager (`manager_chats`, `manager_approvals`, `manager_project_settings`).
//!
//! Uses explicit column lists because TS added `approves` at the end of `manager_project_settings`
//! via `ALTER TABLE`, whereas Rust defines `approves` as the 4th column.

use super::copy_table;
use crate::storage::Result;
use rusqlite::Connection;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub chats: usize,
    pub approvals: usize,
    pub project_settings: usize,
}

const MANAGER_CHATS_COLS: &[&str] = &[
    "project_key",
    "project_path",
    "session_id",
    "provider_id",
    "digest",
    "telegram_detail",
    "approves",
    "rules_approved",
    "rules_accepted",
    "rules_proposed",
    "rules_pending_hash",
    "rules_approved_at",
    "assigned_by",
    "assigned_at",
];

const MANAGER_APPROVALS_COLS: &[&str] = &[
    "id",
    "project_key",
    "manager_session_id",
    "spec_slug",
    "action",
    "phase",
    "task_id",
    "detail",
    "summary",
    "reason",
    "at",
    "undone_at",
];

const MANAGER_PROJECT_SETTINGS_COLS: &[&str] = &[
    "project_key",
    "digest",
    "telegram_detail",
    "approves",
    "rules_approved",
    "rules_accepted",
    "rules_proposed",
    "rules_pending_hash",
    "rules_approved_at",
];

pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    let chats = copy_table(src, tx, "manager_chats", MANAGER_CHATS_COLS)?;
    let approvals = copy_table(src, tx, "manager_approvals", MANAGER_APPROVALS_COLS)?;
    let project_settings = copy_table(
        src,
        tx,
        "manager_project_settings",
        MANAGER_PROJECT_SETTINGS_COLS,
    )?;
    Ok(Counts {
        chats,
        approvals,
        project_settings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    #[test]
    fn imports_manager_tables_preserving_approves_despite_ts_column_order() {
        // Replicate exact TS DDL where `approves` was appended via ALTER TABLE.
        let src = Connection::open_in_memory().unwrap();
        src.execute_batch(
            "CREATE TABLE manager_chats (
               project_key TEXT PRIMARY KEY, project_path TEXT NOT NULL,
               session_id TEXT NOT NULL UNIQUE, provider_id TEXT NOT NULL,
               digest INTEGER NOT NULL DEFAULT 1, telegram_detail TEXT NOT NULL DEFAULT 'full',
               rules_approved TEXT, rules_accepted TEXT, rules_proposed TEXT,
               rules_pending_hash TEXT, rules_approved_at INTEGER,
               assigned_by TEXT NOT NULL, assigned_at INTEGER NOT NULL,
               approves INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE manager_approvals (
               id INTEGER PRIMARY KEY AUTOINCREMENT, project_key TEXT NOT NULL,
               manager_session_id TEXT NOT NULL, spec_slug TEXT NOT NULL,
               action TEXT NOT NULL, phase TEXT, task_id TEXT, detail TEXT,
               summary TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL,
               at INTEGER NOT NULL, undone_at INTEGER
             );
             CREATE TABLE manager_project_settings (
               project_key TEXT PRIMARY KEY, digest INTEGER NOT NULL DEFAULT 1,
               telegram_detail TEXT NOT NULL DEFAULT 'full',
               rules_approved TEXT, rules_accepted TEXT, rules_proposed TEXT,
               rules_pending_hash TEXT, rules_approved_at INTEGER,
               approves INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();

        src.execute(
            "INSERT INTO manager_chats VALUES('/proj','/proj','mgr-1','claude',1,'title','rules-a','rules-a',NULL,NULL,1000,'assistant',2000,1)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO manager_approvals VALUES(69,'/proj','mgr-1','spec-a','approve_phase','design',NULL,NULL,'ok','looks good',3000,NULL)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO manager_project_settings VALUES('/old',0,'full','rules-old','rules-old',NULL,NULL,1500,1)",
            [],
        )
        .unwrap();

        let dst_dir = tempfile::tempdir().unwrap();
        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        let counts = import_db(&src, &tx).unwrap();
        tx.commit().unwrap();

        assert_eq!(
            counts,
            Counts {
                chats: 1,
                approvals: 1,
                project_settings: 1,
            }
        );

        let (approves, rules): (i64, Option<String>) = dst
            .query_row(
                "SELECT approves, rules_approved FROM manager_project_settings WHERE project_key='/old'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((approves, rules.as_deref()), (1, Some("rules-old")));

        let chat_approves: i64 = dst
            .query_row(
                "SELECT approves FROM manager_chats WHERE project_key='/proj'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(chat_approves, 1);
    }
}
