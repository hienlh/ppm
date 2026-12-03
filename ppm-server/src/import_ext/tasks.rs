//! Family 2: PPM Tasks (`task_projects`, `task_statuses`, `task_members`, `task_field_defs`,
//! `tasks`, `task_links`, `task_link_state`, `task_child_checks`, `task_history`) plus settings
//! key `ppm_tasks_wake_budget_state`.

use super::{copy_config_keys, copy_table};
use crate::storage::Result;
use rusqlite::Connection;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub projects: usize,
    pub statuses: usize,
    pub members: usize,
    pub field_defs: usize,
    pub tasks: usize,
    pub links: usize,
    pub link_state: usize,
    pub child_checks: usize,
    pub history: usize,
    pub settings: usize,
}

const TASK_PROJECTS_COLS: &[&str] = &[
    "project_key",
    "project_path",
    "enabled",
    "enabled_changed_at",
    "enabled_by",
    "next_number",
    "manager_news_history_id",
    "manager_news_at",
    "check_interval_min",
];

const TASK_STATUSES_COLS: &[&str] = &[
    "id",
    "project_key",
    "name",
    "base_group",
    "closed_as",
    "position",
];

const TASK_MEMBERS_COLS: &[&str] = &[
    "id",
    "project_key",
    "name",
    "jira_account_id",
    "github_login",
    "slack_user_id",
    "position",
    "archived_at",
];

const TASK_FIELD_DEFS_COLS: &[&str] = &[
    "project_key",
    "key",
    "label",
    "type",
    "options_json",
    "position",
];

const TASKS_COLS: &[&str] = &[
    "id",
    "project_key",
    "number",
    "title",
    "type",
    "status_id",
    "urgency",
    "importance",
    "rank",
    "why",
    "next_step",
    "notes",
    "due_date",
    "tags_json",
    "assignee_member_id",
    "waiting_on_member_id",
    "waiting_since",
    "parent_id",
    "working_session_id",
    "decision_json",
    "fields_json",
    "result_text",
    "result_at",
    "result_by",
    "handed_off_at",
    "revision",
    "created_at",
    "updated_at",
    "closed_at",
    "deleted_at",
    "snoozed_until",
    "snooze_until_change",
    "snoozed_at",
    "resurfaced_at",
];

const TASK_LINKS_COLS: &[&str] = &[
    "id",
    "task_id",
    "kind",
    "ref",
    "label",
    "position",
    "added_at",
];

const TASK_LINK_STATE_COLS: &[&str] = &[
    "kind",
    "ref",
    "project_key",
    "state_json",
    "error",
    "checked_at",
    "changed_at",
    "snooze_changed_at",
];

const TASK_CHILD_CHECKS_COLS: &[&str] = &[
    "task_id",
    "session_id",
    "state",
    "checked_at",
    "last_progress_at",
    "transcript_offset",
    "recent_forms_json",
    "alerts",
    "last_alert_at",
    "last_alert_state",
];

const TASK_HISTORY_COLS: &[&str] = &[
    "id",
    "task_id",
    "project_key",
    "at",
    "actor_kind",
    "actor_session_id",
    "actor_label",
    "via",
    "unattended",
    "kind",
    "changes_json",
    "reason",
    "undo_of",
    "undone_by",
];

const TASK_CONFIG_KEYS: &[&str] = &["ppm_tasks_wake_budget_state"];

pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    let projects = copy_table(src, tx, "task_projects", TASK_PROJECTS_COLS)?;
    let statuses = copy_table(src, tx, "task_statuses", TASK_STATUSES_COLS)?;
    let members = copy_table(src, tx, "task_members", TASK_MEMBERS_COLS)?;
    let field_defs = copy_table(src, tx, "task_field_defs", TASK_FIELD_DEFS_COLS)?;
    // Insert `tasks` before FK children (`task_links`, `task_child_checks`).
    let tasks = copy_table(src, tx, "tasks", TASKS_COLS)?;
    let links = copy_table(src, tx, "task_links", TASK_LINKS_COLS)?;
    let link_state = copy_table(src, tx, "task_link_state", TASK_LINK_STATE_COLS)?;
    let child_checks = copy_table(src, tx, "task_child_checks", TASK_CHILD_CHECKS_COLS)?;
    let history = copy_table(src, tx, "task_history", TASK_HISTORY_COLS)?;
    let settings = copy_config_keys(src, tx, TASK_CONFIG_KEYS)?;
    Ok(Counts {
        projects,
        statuses,
        members,
        field_defs,
        tasks,
        links,
        link_state,
        child_checks,
        history,
        settings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    #[test]
    fn imports_all_nine_task_tables_and_wake_budget_setting() {
        let src = Connection::open_in_memory().unwrap();
        src.execute_batch(include_str!("../tasks/schema.sql")).unwrap();
        src.execute_batch("CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);")
            .unwrap();

        src.execute(
            "INSERT INTO task_projects(project_key,project_path,enabled,enabled_by,next_number,manager_news_history_id,manager_news_at,check_interval_min)
             VALUES('/proj','/proj',1,'user',12,50,1000,15)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO task_statuses(id,project_key,name,base_group,position)
             VALUES('st-1','/proj','Todo','not_started',0)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO task_members(id,project_key,name,github_login,position)
             VALUES('m-1','/proj','Alice','alice',0)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO task_field_defs(project_key,key,label,type,options_json,position)
             VALUES('/proj','priority','Priority','select','[\"P0\",\"P1\"]',0)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,rank,assignee_member_id,created_at,updated_at,snoozed_until,snooze_until_change)
             VALUES('t-1','/proj',1,'Ship cutover','st-1','now','must',1.0,'m-1',1000,1001,'2026-12-04',1)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO task_links(id,task_id,kind,ref,label,position,added_at)
             VALUES('l-1','t-1','pr','org/repo#1','PR 1',0,1002)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO task_link_state(kind,ref,project_key,state_json,checked_at,snooze_changed_at)
             VALUES('pr','org/repo#1','/proj','{\"state\":\"open\"}',1003,1004)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO task_child_checks(task_id,session_id,state,checked_at,alerts)
             VALUES('t-1','s-1','running',1005,1)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO task_history(id,task_id,project_key,at,actor_kind,actor_label,via,kind,changes_json)
             VALUES(50,'t-1','/proj',1006,'user','You','ui','create','[]')",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO config(key,value) VALUES('ppm_tasks_wake_budget_state','{\"version\":1,\"wakes\":{}}')",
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
                projects: 1,
                statuses: 1,
                members: 1,
                field_defs: 1,
                tasks: 1,
                links: 1,
                link_state: 1,
                child_checks: 1,
                history: 1,
                settings: 1,
            }
        );

        let snoozed: (Option<String>, i64) = dst
            .query_row(
                "SELECT snoozed_until, snooze_until_change FROM tasks WHERE id='t-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(snoozed, (Some("2026-12-04".into()), 1));

        let budget: String = dst
            .query_row(
                "SELECT value FROM settings WHERE key='ppm_tasks_wake_budget_state'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(budget, r#"{"version":1,"wakes":{}}"#);
    }
}
