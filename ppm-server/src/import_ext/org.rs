//! Family 4: Org (`org_departments`, `org_members`, `org_rules`, `org_rules_history`). The switch
//! (`agent_org`) is a config row, copied with the core settings (`import/settings_config.rs`).

use super::copy_table;
use crate::storage::Result;
use rusqlite::Connection;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub departments: usize,
    pub members: usize,
    pub rules: usize,
    pub rules_history: usize,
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

/// The tables come across byte for byte.
pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    let departments = copy_table(src, tx, "org_departments", DEPARTMENTS_COLS)?;
    let members = copy_table(src, tx, "org_members", MEMBERS_COLS)?;
    let rules = copy_table(src, tx, "org_rules", RULES_COLS)?;
    let rules_history = copy_table(src, tx, "org_rules_history", RULES_HISTORY_COLS)?;
    Ok(Counts {
        departments,
        members,
        rules,
        rules_history,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    fn seeded_source(agent_org: Option<&str>) -> Connection {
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
            "INSERT INTO org_rules VALUES('project','/proj','Rule P ','Rule P ','next','hold-1',1000,1003)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO org_rules_history VALUES(9,'global','','Rule A','user_edit','user',1002)",
            [],
        )
        .unwrap();
        if let Some(v) = agent_org {
            src.execute("INSERT INTO config VALUES('agent_org', ?1)", [v]).unwrap();
        }
        src
    }

    /// The tables cross byte for byte, a held proposal included. The switch row is the settings
    /// importer's (`import/settings_config.rs`), so this family leaves it alone.
    #[test]
    fn imports_org_tables_byte_for_byte() {
        let src = seeded_source(Some(r#"{"enabled":true,"rulesAnnounced":["/proj","/other"]}"#));
        let dst_dir = tempfile::tempdir().unwrap();
        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        let counts = import_db(&src, &tx).unwrap();
        tx.commit().unwrap();

        assert_eq!(counts, Counts { departments: 1, members: 1, rules: 2, rules_history: 1 });

        // A held proposal and the untrimmed approved text arrive unchanged.
        let (approved, proposed, hash): (String, String, String) = dst
            .query_row(
                "SELECT approved, proposed, pending_hash FROM org_rules WHERE scope_kind='project'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((approved.as_str(), proposed.as_str(), hash.as_str()), ("Rule P ", "next", "hold-1"));
    }
}
