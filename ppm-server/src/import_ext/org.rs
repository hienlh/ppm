//! Family 4: Org (`org_departments`, `org_members`, `org_rules`, `org_rules_history`) plus
//! settings key `agent_org`.

use super::{copy_config_keys, copy_table};
use crate::storage::Result;
use rusqlite::Connection;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub departments: usize,
    pub members: usize,
    pub rules: usize,
    pub rules_history: usize,
    pub settings: usize,
}

const DEPARTMENTS_COLS: &[&str] = &[
    "id",
    "project_key",
    "name",
    "head_session_id",
    "created_at",
    "archived_at",
];

const MEMBERS_COLS: &[&str] = &[
    "session_id",
    "provider_id",
    "project_key",
    "title",
    "icon",
    "superior_session_id",
    "department_id",
    "created_by_kind",
    "created_by_session",
    "created_at",
    "updated_at",
    "archived_at",
];

const RULES_COLS: &[&str] = &[
    "scope_kind",
    "scope_id",
    "approved",
    "accepted",
    "proposed",
    "pending_hash",
    "approved_at",
    "updated_at",
];

const RULES_HISTORY_COLS: &[&str] = &[
    "id",
    "scope_kind",
    "scope_id",
    "text",
    "change",
    "actor",
    "at",
];

const ORG_CONFIG_KEYS: &[&str] = &["agent_org"];

pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    let departments = copy_table(src, tx, "org_departments", DEPARTMENTS_COLS)?;
    let members = copy_table(src, tx, "org_members", MEMBERS_COLS)?;
    let rules = copy_table(src, tx, "org_rules", RULES_COLS)?;
    let rules_history = copy_table(src, tx, "org_rules_history", RULES_HISTORY_COLS)?;
    let settings = copy_config_keys(src, tx, ORG_CONFIG_KEYS)?;
    Ok(Counts {
        departments,
        members,
        rules,
        rules_history,
        settings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    #[test]
    fn imports_all_org_tables_and_agent_org_setting() {
        let src = Connection::open_in_memory().unwrap();
        src.execute_batch(include_str!("../org/schema.sql")).unwrap();
        src.execute_batch("CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);")
            .unwrap();

        src.execute(
            "INSERT INTO org_departments VALUES('d-1','/proj','Engineering','s-head',1000,NULL)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO org_members VALUES('s-head','claude','/proj','Lead','bot',NULL,'d-1','user',NULL,1000,1001,NULL)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO org_rules VALUES('global','','Rule A','Rule A',NULL,NULL,1000,1002)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO org_rules_history VALUES(9,'global','','Rule A','user_edit','user',1002)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO config VALUES('agent_org','{\"enabled\":true}')",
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
                departments: 1,
                members: 1,
                rules: 1,
                rules_history: 1,
                settings: 1,
            }
        );

        let enabled: String = dst
            .query_row("SELECT value FROM settings WHERE key='agent_org'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(enabled, r#"{"enabled":true}"#);
    }
}
