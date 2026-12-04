//! Family 4: Org (`org_departments`, `org_members`, `org_rules`, `org_rules_history`). The switch
//! (`agent_org`) is deliberately NOT copied: see [`import_db`].

use super::{copy_table, table_exists};
use crate::storage::Result;
use rusqlite::Connection;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub departments: usize,
    pub members: usize,
    pub rules: usize,
    pub rules_history: usize,
    /// The stored `agent_org` row that was read and left out, as a one-line description for the report.
    pub unapplied_switch: Option<String>,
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

/// The stored `agent_org` row, described without its project paths: `enabled` as stored and how many
/// projects its `rulesAnnounced` names.
fn stored_switch(src: &Connection) -> Result<Option<String>> {
    if !table_exists(src, "config")? {
        return Ok(None);
    }
    let raw: Option<String> =
        src.query_row("SELECT value FROM config WHERE key='agent_org'", [], |r| r.get(0)).ok();
    let Some(raw) = raw else { return Ok(None) };
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
    let enabled = match parsed.get("enabled").and_then(|v| v.as_bool()) {
        Some(true) => "enabled=true",
        Some(false) => "enabled=false",
        None => "enabled absent",
    };
    let announced = parsed.get("rulesAnnounced").and_then(|v| v.as_array()).map_or(0, Vec::len);
    Ok(Some(format!("{enabled}, rulesAnnounced for {announced} project(s)")))
}

/// The tables come across byte for byte; the switch does not. `76b70b9d1` reads it with
/// `configService.get("agent_org")`, but `assembleConfig` loads a stored row only for a key in `DEFAULT_CONFIG`,
/// which has no `agent_org`: after every restart the running TS answers the chart as off whatever the row says,
/// so an install whose row says on has been running with it off. Copying the row would switch the chart, its
/// tools, `/team` and the rules layers on for every chat at cutover, which the user never saw or chose. The
/// import therefore leaves the switch absent (off, "never asked", as TS reads it), reports the row it left
/// out, and Settings turns the chart on.
pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    let departments = copy_table(src, tx, "org_departments", DEPARTMENTS_COLS)?;
    let members = copy_table(src, tx, "org_members", MEMBERS_COLS)?;
    let rules = copy_table(src, tx, "org_rules", RULES_COLS)?;
    let rules_history = copy_table(src, tx, "org_rules_history", RULES_HISTORY_COLS)?;
    let unapplied_switch = stored_switch(src)?;
    Ok(Counts {
        departments,
        members,
        rules,
        rules_history,
        unapplied_switch,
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

    /// The tables cross byte for byte, a held proposal included, and the stored switch does not: the chart
    /// stays off, as TS has been running it, and the report names the row.
    #[test]
    fn imports_org_tables_and_leaves_the_stored_switch_off() {
        let src = seeded_source(Some(
            r#"{"enabled":true,"rulesAnnounced":["/proj","/other"]}"#,
        ));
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
                rules: 2,
                rules_history: 1,
                unapplied_switch: Some("enabled=true, rulesAnnounced for 2 project(s)".to_owned()),
            }
        );
        let stored: i64 = dst
            .query_row("SELECT count(*) FROM settings WHERE key='agent_org'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, 0, "the switch must not be copied");
        assert!(!crate::org::enabled(&dst).unwrap(), "the chart reads off after the import");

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

    #[test]
    fn a_source_without_the_switch_reports_nothing_unapplied() {
        let dst_dir = tempfile::tempdir().unwrap();
        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        let counts = import_db(&seeded_source(None), &tx).unwrap();
        assert_eq!(counts.unapplied_switch, None);
        assert_eq!(
            stored_switch(&seeded_source(Some(r#"{"enabled":false}"#))).unwrap(),
            Some("enabled=false, rulesAnnounced for 0 project(s)".to_owned())
        );
        assert_eq!(
            stored_switch(&seeded_source(Some("not json"))).unwrap(),
            Some("enabled absent, rulesAnnounced for 0 project(s)".to_owned())
        );
    }
}
