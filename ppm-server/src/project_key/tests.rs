use super::*;
use crate::storage;
use serde_json::json;

/// A project as this PPM keeps it, and the key TypeScript PPM gave it on Windows.
const NEW: &str = r"D:\Work\MyApp";
const OLD: &str = r"d:\work\myapp";
const USER_RULES: &str = "- Ship on Fridays\n";
const TEMPLATE: &str = "- The template\n";

fn database(dir: &std::path::Path, path: &str) -> Connection {
    let db = storage::open(dir).unwrap().detach();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('MyApp',?,0)", [path]).unwrap();
    db
}

/// Runs `sql` with `:key` and `:json` (the key as JSON text holds it) filled in.
fn run(db: &Connection, key: &str, sql: &str) {
    let json_key = json!(key).to_string();
    db.execute_batch(&sql.replace(":json", json_key.trim_matches('"')).replace(":key", key)).unwrap_or_else(|e| panic!("{e}: {sql}"));
}

/// What an install used before the upgrade holds for one project, in every table that has its key.
fn used(db: &Connection, key: &str) {
    let hash = crate::org::rules::propose::proposal_hash("project", key, USER_RULES, "- Ship on Mondays\n");
    run(db, key, &format!(
        "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,digest,telegram_detail,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at,assigned_by,assigned_at,approves)
           VALUES(':key',':key','mgr-old','claude',0,'title','{USER_RULES}','{USER_RULES}','- Ship on Mondays\n','{hash}',5,'user',10,1);
         INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,proposed,pending_hash,approved_at,updated_at)
           VALUES('project',':key','{USER_RULES}','{USER_RULES}','- Ship on Mondays\n','{hash}',5,5);
         INSERT INTO org_rules_history(scope_kind,scope_id,text,change,actor,at) VALUES('project',':key','{USER_RULES}','user_edit','user',5);
         INSERT INTO manager_approvals(project_key,manager_session_id,spec_slug,action,reason,at) VALUES(':key','mgr-old','spec','approve','ok',6);
         INSERT INTO org_departments(id,project_key,name,created_at) VALUES('dept-old',':key','Backend',5);
         INSERT INTO org_members(session_id,provider_id,project_key,title,icon,department_id,created_by_kind,created_at,updated_at) VALUES('agent','claude',':key','Agent','bot','dept-old','user',5,5);
         INSERT INTO task_projects(project_key,project_path,enabled,enabled_changed_at,enabled_by,next_number,manager_news_history_id,manager_news_at,check_interval_min) VALUES(':key',':key',1,5,'user',5,40,50,45);
         INSERT INTO task_statuses(id,project_key,name,base_group,closed_as,position) VALUES('todo-old',':key','To do','not_started',NULL,0),('done-old',':key','Done','closed','done',1),('review-old',':key','Review','waiting',NULL,2);
         INSERT INTO task_members(id,project_key,name,jira_account_id) VALUES('an-old',':key','An','jira-an'),('binh-old',':key','Binh','jira-1');
         INSERT INTO task_field_defs(project_key,key,label,type) VALUES(':key','cost','Cost','number');
         INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,assignee_member_id,created_at,updated_at) VALUES('t1',':key',1,'Old one','todo-old','now','must','an-old',5,5),('t2',':key',2,'Old two','review-old','now','must','binh-old',5,5);
         INSERT INTO task_link_state(kind,ref,project_key,state_json,checked_at) VALUES('pr','x/1',':key','\"open\"',5);
         INSERT INTO task_history(id,task_id,project_key,at,actor_kind,actor_label,via,kind,changes_json) VALUES(40,'t1',':key',5,'user','You','app','updated','[{{\"field\":\"statusId\",\"before\":null,\"after\":\"todo-old\"}}]'),
           (41,NULL,':key',5,'user','You','app','status','[{{\"projectKey\":\":json\",\"name\":\"Review\"}}]');
         INSERT INTO journal_pages(project,day,body,revision,updated,actor) VALUES(':key','2026-12-01','## Log\n- 09:00 old\n',3,5,'{{}}');
         INSERT INTO journal_history(project,day,previous,revision,at,actor,kind) VALUES(':key','2026-12-01','',3,5,'{{}}','append');
         INSERT INTO assistant_cards(id,kind,project_key,title,payload_json,status,created_at,updated_at) VALUES('held','rules_change',':key','Rules',json_object('rulesHash','{hash}','rulesScope',json_object('kind','project','id',':key')),'open',5,5),
           ('tasks','done',NULL,'Tasks',json_object('taskChanges',json_array(json_object('projectKey',':key','text','moved'))),'info',5,5);
         INSERT INTO approval_rules(id,project_key,project_name,kind,pattern,label,created_at,created_via,last_used_at,use_count) VALUES('rule-old',':key','MyApp','shell','git log','git log',5,'ws',6,3),('taken-back',':key','MyApp','shell','rm','rm',5,'ws',6,1);
         INSERT INTO approval_pattern_tallies(project_key,kind,pattern,approvals,last_at) VALUES(':key','shell','git log',2,6);
         INSERT OR REPLACE INTO settings(key,value) VALUES('agent_org','{{\"enabled\":true,\"managerOnlyAnnounced\":[\":json\"]}}'),('ppm_tasks_wake_budget_state','{{\"ppm-tasks::json\":[1],\"ppm-tasks::json mgr-old\":[2]}}');"
    ));
}

/// What the same install gets once this PPM runs and a manager is set again: rows under the project's own key.
fn used_since(db: &Connection, key: &str, manager: &str) {
    run(db, key, &format!(
        "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,rules_approved,rules_accepted,assigned_by,assigned_at) VALUES(':key',':key','{manager}','claude','{TEMPLATE}','{TEMPLATE}','user',20);
         INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,approved_at,updated_at) VALUES('project',':key','{TEMPLATE}','{TEMPLATE}',20,20);
         INSERT INTO org_rules_history(scope_kind,scope_id,text,change,actor,at) VALUES('project',':key','{TEMPLATE}','imported','ppm',20);
         INSERT INTO org_departments(id,project_key,name,created_at) VALUES('dept-new',':key','backend',20);
         INSERT INTO task_projects(project_key,project_path,enabled,enabled_changed_at,enabled_by,next_number,manager_news_history_id,manager_news_at) VALUES(':key',':key',1,20,'manager_assign',3,30,60);
         INSERT INTO task_statuses(id,project_key,name,base_group,closed_as,position) VALUES('todo-new',':key','To do','not_started',NULL,0),('done-new',':key','Done','closed','done',1),('review-new',':key','review','active',NULL,2);
         INSERT INTO task_members(id,project_key,name,github_login,jira_account_id) VALUES('an-new',':key','an','an-git',NULL),('binh-new',':key','Binh',NULL,'jira-2');
         INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,assignee_member_id,created_at,updated_at) VALUES('n1',':key',1,'New one','todo-new','now','must','an-new',20,20),('n2',':key',9,'New nine','review-new','now','must','binh-new',20,20);
         INSERT INTO task_link_state(kind,ref,project_key,state_json,checked_at) VALUES('pr','x/1',':key','\"merged\"',20);
         INSERT INTO task_history(task_id,project_key,at,actor_kind,actor_label,via,kind,changes_json) VALUES('n1',':key',20,'user','You','app','updated','[{{\"field\":\"statusId\",\"before\":\"done-new\",\"after\":\"todo-new\"}}]');
         INSERT INTO journal_pages(project,day,body,revision,updated,actor) VALUES(':key','2026-12-01','## Summary\nToday\n\n## Log\n- 15:00 new\n',1,20,'{{}}');
         INSERT INTO approval_rules(id,project_key,project_name,kind,pattern,label,created_at,created_via,last_used_at,use_count) VALUES('rule-new',':key','MyApp','shell','git log','git log',20,'ws',21,4);
         INSERT INTO approval_rules_removed(id,project_key,project_name,kind,pattern,label,created_at,created_via,removed_at) VALUES('gone',':key','MyApp','shell','rm','rm',20,'ws',21);"
    ));
}

/// The three ways an upgraded install is found: both managers there, the old one deleted by hand, the same chat set again.
fn upgraded(state: char) -> (tempfile::TempDir, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path(), NEW);
    used(&db, OLD);
    match state {
        'b' => run(&db, OLD, "DELETE FROM manager_chats"),
        // Setting a chat that manages another key first keeps that key's settings (`retire_row`).
        'c' => run(&db, OLD, "INSERT INTO manager_project_settings SELECT project_key,digest,telegram_detail,approves,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at FROM manager_chats; DELETE FROM manager_chats"),
        _ => {}
    }
    used_since(&db, NEW, if state == 'c' { "mgr-old" } else { "mgr-new" });
    (dir, db)
}

fn no_copy() -> Result<PathBuf, String> {
    Ok("copy.db".into())
}

fn start(db: &Connection) -> Vec<String> {
    repair_at_start(db, true, no_copy)
}

fn one<T: rusqlite::types::FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{e}: {sql}"))
}

fn text(db: &Connection, sql: &str) -> String {
    one(db, sql)
}

/// Every cell of the database, as `table.column: value`, that satisfies `keep`.
fn cells(db: &Connection, keep: impl Fn(&str) -> bool) -> Vec<String> {
    let tables: Vec<String> = db.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let mut out = Vec::new();
    for table in tables {
        let mut q = db.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let columns: Vec<String> = q.column_names().into_iter().map(str::to_owned).collect();
        let mut rows = q.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for (i, column) in columns.iter().enumerate() {
                let value = match row.get::<_, rusqlite::types::Value>(i).unwrap() {
                    rusqlite::types::Value::Text(s) => s,
                    other => format!("{other:?}"),
                };
                if keep(&value) {
                    out.push(format!("{table}.{column}: {value}"));
                }
            }
        }
    }
    out
}

fn everything(db: &Connection) -> Vec<String> {
    cells(db, |_| true)
}

#[test]
fn spellings_of_one_windows_folder_fold_together() {
    for same in [r"D:\Work\MyApp\", "D:/Work/MyApp", r"d:\work\.\x\..\MYAPP", r"D:\\Work\MyApp"] {
        assert_eq!(fold(same, true), OLD, "{same}");
    }
    assert_eq!(resolve("d:/Work/MyApp/", true), r"d:\Work\MyApp");
    assert_eq!(fold(r"D:\Dự Án\Đồ Án", true), r"d:\dự án\đồ án");
    assert_eq!(resolve(r"D:\", true), r"D:\");
    assert_eq!(resolve(r"D:\..\..\a", true), r"D:\a");
    assert_eq!(fold(r"\\NAS\Share\App\..\Other\", true), r"\\nas\share\other");
    assert_eq!(resolve(r"\\nas\share", true), r"\\nas\share\");
    assert_ne!(fold(r"D:\Work\MyApp2", true), OLD);
    // Two spellings are two folders anywhere else.
    assert_eq!(fold("/Work/App/", false), "/Work/App/");
}

/// The report: after the upgrade the manager looks gone, setting one again lists two, and only the new one can be removed.
#[test]
fn an_upgraded_install_has_one_manager_that_ppm_can_find_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    let db = database(dir.path(), NEW);
    used(&db, OLD);
    start(&db);
    let managers = crate::assistant::managers::summaries(&db, &server).unwrap();
    assert_eq!(managers.len(), 1);
    assert_eq!((managers[0]["projectName"].as_str(), managers[0]["projectPath"].as_str()), (Some("MyApp"), Some(NEW)));
    let key = crate::assistant::managers::current_or_retired_project(&db, "MyApp").unwrap();
    assert_eq!(db.execute("DELETE FROM manager_chats WHERE project_key=?", [key]).unwrap(), 1);
    assert_eq!(one::<i64>(&db, "SELECT count(*) FROM manager_chats"), 0);
}

#[test]
fn an_upgraded_install_keeps_its_tasks_rules_and_journal_on_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path(), NEW);
    used(&db, OLD);
    assert!(start(&db).is_empty(), "nothing was joined, so .ppm/manager.md is still right");
    let projects = crate::tasks::store::enabled_projects(&db);
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "MyApp");
    for (table, column, only) in rows::PROJECT_ROWS {
        assert_eq!(one::<i64>(&db, &format!("SELECT count(*) FROM {table} t LEFT JOIN projects p ON p.path=t.{column} WHERE p.path IS NULL AND t.{column} IS NOT NULL AND {only}")), 0, "{table}");
    }
    assert_eq!(text(&db, "SELECT rules_approved FROM manager_chats"), USER_RULES);
    assert_eq!(one::<i64>(&db, "SELECT approves FROM manager_chats"), 1, "one manager keeps what it was given");
}

#[test]
fn no_trace_of_the_old_key_is_left_and_a_second_start_changes_nothing() {
    for state in ['a', 'b', 'c'] {
        let (_dir, db) = upgraded(state);
        start(&db);
        let json_key = json!(OLD).to_string();
        let left: Vec<String> = cells(&db, |v| v.contains(OLD) || v.contains(json_key.trim_matches('"')))
            .into_iter()
            .filter(|cell| !LOWER_CASED_KEY_TABLES.iter().any(|t| cell.starts_with(&format!("{t}."))))
            .collect();
        assert_eq!(left, Vec::<String>::new(), "state {state}");
        let before = everything(&db);
        assert!(repair_at_start(&db, true, || panic!("nothing to copy")).is_empty());
        assert_eq!(everything(&db), before, "state {state}");
    }
}

#[test]
fn of_two_managers_the_last_one_set_stays_with_the_quieter_choices() {
    for (state, manager) in [('a', "mgr-new"), ('b', "mgr-new"), ('c', "mgr-old")] {
        let (_dir, db) = upgraded(state);
        assert_eq!(start(&db), [NEW], "state {state}: .ppm/manager.md holds the template");
        assert_eq!(text(&db, "SELECT group_concat(session_id) FROM manager_chats"), manager);
        // In state b the old choices went with the row somebody deleted.
        let choices = text(&db, "SELECT digest||telegram_detail||approves FROM manager_chats");
        assert_eq!(choices, if state == 'b' { "1full0" } else { "0title0" }, "state {state}");
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM manager_project_settings"), 0);
    }
    // The old manager was set again after the new one.
    let (_dir, db) = upgraded('a');
    run(&db, OLD, "UPDATE manager_chats SET assigned_at=30 WHERE project_key=':key'");
    start(&db);
    assert_eq!(text(&db, "SELECT session_id||approves FROM manager_chats"), "mgr-old1");
}

#[test]
fn losing_the_right_to_manage_specs_is_said() {
    for (state, said) in [('a', true), ('b', false), ('c', true)] {
        let (_dir, mut db) = upgraded(state);
        let tx = db.transaction().unwrap();
        let notes = rekey(&tx, true, true).unwrap().notes.join("\n");
        assert_eq!(notes.contains("right to manage specs is off"), said, "state {state}: {notes}");
    }
}

#[test]
fn the_users_rules_win_over_the_template_and_nothing_is_lost() {
    for state in ['a', 'b', 'c'] {
        let (_dir, db) = upgraded(state);
        start(&db);
        for rules in ["SELECT rules_approved||rules_accepted||rules_proposed FROM manager_chats", "SELECT approved||accepted||proposed FROM org_rules"] {
            assert_eq!(text(&db, rules), format!("{USER_RULES}{USER_RULES}- Ship on Mondays\n"), "state {state}");
        }
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM org_rules"), 1);
        assert_eq!(text(&db, "SELECT text FROM org_rules_history ORDER BY id DESC LIMIT 1"), USER_RULES);
        assert!(one::<i64>(&db, &format!("SELECT count(*) FROM org_rules_history WHERE text='{TEMPLATE}'")) >= 1);
    }
}

#[test]
fn rules_somebody_wrote_since_the_upgrade_stay() {
    let (_dir, db) = upgraded('a');
    run(&db, NEW, "UPDATE org_rules SET approved='- Mine',accepted='- Mine' WHERE scope_id=':key'; UPDATE manager_chats SET rules_approved='- Mine',rules_accepted='- Mine' WHERE project_key=':key';
        INSERT INTO org_rules_history(scope_kind,scope_id,text,change,actor,at) VALUES('project',':key','- Mine','user_edit','user',22)");
    assert!(start(&db).is_empty(), "the file has them already");
    assert_eq!(text(&db, "SELECT rules_approved||'|'||(SELECT approved FROM org_rules) FROM manager_chats"), "- Mine|- Mine");
    for lost in [USER_RULES, "- Ship on Mondays\n"] {
        assert!(one::<i64>(&db, &format!("SELECT count(*) FROM org_rules_history WHERE text='{lost}'")) >= 1, "{lost}");
    }
}

/// The card must outlive the sweep every start runs right after, and still be the one that approves the change.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_rules_change_can_still_be_approved() {
    for joined in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Work/MyApp");
        std::fs::create_dir_all(&folder).unwrap();
        let new = folder.to_str().unwrap();
        let server = crate::test_server(dir.path());
        let mut db = database(dir.path(), new);
        used(&db, &new.to_lowercase());
        if joined {
            used_since(&db, new, "mgr-new");
        }
        start(&db);
        assert!(crate::org::sweep_stale_rules_cards_in_db(&mut db, 100).unwrap().is_empty());
        let hash = text(&db, "SELECT json_extract(payload_json,'$.rulesHash') FROM assistant_cards WHERE id='held' AND status='open'");
        assert_eq!(hash, crate::org::rules::propose::proposal_hash("project", new, USER_RULES, "- Ship on Mondays\n"));
        assert_eq!(text(&db, "SELECT json_extract(payload_json,'$.rulesScope.id') FROM assistant_cards WHERE id='held'"), new);
        assert_eq!(text(&db, "SELECT rules_pending_hash FROM manager_chats"), hash);
        crate::org::decide_layer_from_telegram(server.clone(), "project", new, "approve", &hash).await.unwrap();
        assert_eq!(text(&db, "SELECT rules_accepted FROM manager_chats"), "- Ship on Mondays\n", "joined: {joined}");
    }
}

/// A proposal whose base changed before the upgrade said so; it must not turn into one that can be approved.
#[test]
fn a_stale_proposal_stays_stale() {
    let (_dir, db) = upgraded('a');
    run(&db, OLD, "UPDATE org_rules SET pending_hash='b:other' WHERE scope_id=':key'; UPDATE manager_chats SET rules_pending_hash='b:other' WHERE project_key=':key'");
    start(&db);
    assert_eq!(text(&db, "SELECT rules_pending_hash||(SELECT pending_hash FROM org_rules) FROM manager_chats"), "b:otherb:other");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rules_file_follows_the_rules_that_stayed() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Work/MyApp");
    std::fs::create_dir_all(folder.join(".ppm")).unwrap();
    std::fs::write(folder.join(".ppm/manager.md"), TEMPLATE).unwrap();
    let new = folder.to_str().unwrap();
    let server = crate::test_server(dir.path());
    let db = database(dir.path(), new);
    used(&db, &new.to_lowercase());
    used_since(&db, new, "mgr-new");
    for project in start(&db) {
        crate::org::write_joined_rules(&server, project).await;
    }
    assert_eq!(std::fs::read_to_string(folder.join(".ppm/manager.md")).unwrap(), USER_RULES);
    assert_eq!(text(&db, "SELECT rules_accepted||rules_proposed FROM manager_chats"), format!("{USER_RULES}- Ship on Mondays\n"), "the change that waited still waits");
}

/// Somebody edits the file after the upgrade and starts the fixed PPM before the manager's next turn reads it.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_of_the_rules_file_ppm_never_read_is_kept_in_the_history() {
    for (edit, rows) in [("- The template\n- Typed by hand\n", 1), (TEMPLATE, 0)] {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Work/MyApp");
        std::fs::create_dir_all(folder.join(".ppm")).unwrap();
        std::fs::write(folder.join(".ppm/manager.md"), edit).unwrap();
        let new = folder.to_str().unwrap();
        let server = crate::test_server(dir.path());
        let db = database(dir.path(), new);
        used(&db, &new.to_lowercase());
        used_since(&db, new, "mgr-new");
        let projects = start(&db);
        let before = one::<i64>(&db, "SELECT count(*) FROM org_rules_history");
        for project in projects {
            crate::org::write_joined_rules(&server, project).await;
        }
        assert_eq!(std::fs::read_to_string(folder.join(".ppm/manager.md")).unwrap(), USER_RULES);
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM org_rules_history") - before, rows, "{edit}");
        assert!(one::<i64>(&db, &format!("SELECT count(*) FROM org_rules_history WHERE text='{edit}'")) >= 1, "{edit}");
        assert_eq!(text(&db, "SELECT rules_accepted||rules_proposed FROM manager_chats"), format!("{USER_RULES}- Ship on Mondays\n"));
    }
}

#[test]
fn older_tasks_keep_their_numbers_and_the_newer_get_free_ones() {
    let (_dir, db) = upgraded('a');
    start(&db);
    assert_eq!(text(&db, "SELECT group_concat(id||'#'||number,' ') FROM (SELECT id,number FROM tasks ORDER BY number)"), "t1#1 t2#2 n2#9 n1#10");
    assert_eq!(text(&db, "SELECT enabled||' '||next_number||' '||manager_news_history_id||' '||manager_news_at||' '||check_interval_min||' '||project_path FROM task_projects"), format!("1 11 40 60 45 {NEW}"));
    let (kind, changes): (String, String) = db.query_row("SELECT actor_kind,changes_json FROM task_history WHERE task_id='n1' ORDER BY id DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((kind.as_str(), serde_json::from_str::<Value>(&changes).unwrap()), ("ppm", json!([{"field":"number","before":1,"after":10}])));
    assert_eq!(one::<i64>(&db, "SELECT revision FROM tasks WHERE id='n1'"), 2);
}

#[test]
fn statuses_and_members_become_one_only_when_they_mean_the_same() {
    let (_dir, db) = upgraded('a');
    start(&db);
    assert_eq!(text(&db, "SELECT group_concat(id||':'||name,' ') FROM (SELECT * FROM task_statuses ORDER BY id)"), "done-old:Done review-new:review review-old:Review (old) todo-old:To do");
    assert_eq!(text(&db, "SELECT group_concat(id||':'||status_id,' ') FROM (SELECT * FROM tasks ORDER BY id)"), "n1:todo-old n2:review-new t1:todo-old t2:review-old");
    assert_eq!(text(&db, "SELECT changes_json FROM task_history WHERE task_id='n1' ORDER BY id LIMIT 1"), r#"[{"field":"statusId","before":"done-old","after":"todo-old"}]"#);
    // An has one Jira id and one GitHub login between the two; the two Binhs have different Jira ids.
    assert_eq!(text(&db, "SELECT group_concat(id||':'||coalesce(jira_account_id,'')||':'||coalesce(github_login,''),' ') FROM (SELECT * FROM task_members ORDER BY id)"), "an-old:jira-an:an-git binh-new:jira-2: binh-old:jira-1:");
    assert_eq!(text(&db, "SELECT group_concat(id||':'||assignee_member_id,' ') FROM (SELECT * FROM tasks ORDER BY id)"), "n1:an-old n2:binh-new t1:an-old t2:binh-old");
    assert_eq!(text(&db, "SELECT state_json FROM task_link_state"), "\"merged\"");
    assert_eq!(text(&db, "SELECT group_concat(id||':'||name,' ') FROM (SELECT * FROM org_departments ORDER BY id)"), "dept-new:backend dept-old:Backend (old)");
}

#[test]
fn two_pages_of_one_day_become_one_and_each_can_be_brought_back() {
    let (_dir, db) = upgraded('a');
    start(&db);
    let page = text(&db, "SELECT body FROM journal_pages");
    assert_eq!((page.matches("## Log").count(), page.matches("## Summary").count()), (1, 1), "{page}");
    assert!(page.contains("- 09:00 old\n- 15:00 new"), "{page}");
    assert!(page.contains("Today"));
    assert_eq!(one::<i64>(&db, "SELECT revision FROM journal_pages"), 5);
    assert_eq!(text(&db, "SELECT group_concat(revision||kind,' ') FROM (SELECT * FROM journal_history ORDER BY revision)"), "3append 4edit 5edit");
    assert_eq!(text(&db, "SELECT previous FROM journal_history WHERE revision=5"), "## Log\n- 09:00 old\n");
    assert!(text(&db, "SELECT previous FROM journal_history WHERE revision=4").contains("- 15:00 new"));
}

/// Remembered approvals and their tallies keep TypeScript's lower-cased key (`LOWER_CASED_KEY_TABLES`): the project's
/// other rows move, these stay exactly as they were, on every state of an upgraded install.
#[test]
fn remembered_approvals_and_their_tallies_keep_the_lower_cased_key() {
    for state in ['a', 'b', 'c'] {
        let (_dir, db) = upgraded(state);
        let kept = |db: &Connection| {
            LOWER_CASED_KEY_TABLES
                .iter()
                .map(|t| text(db, &format!("SELECT coalesce(group_concat(project_key,' '),'') FROM (SELECT project_key FROM {t} ORDER BY rowid)")))
                .collect::<Vec<_>>()
        };
        let before = kept(&db);
        start(&db);
        assert_eq!(kept(&db), before, "state {state}");
        assert_eq!(one::<i64>(&db, &format!("SELECT count(*) FROM approval_rules WHERE project_key='{OLD}'")), 2, "state {state}");
        assert_eq!(one::<i64>(&db, &format!("SELECT count(*) FROM approval_pattern_tallies WHERE project_key='{OLD}'")), 1, "state {state}");
        // The project's own rows did move.
        assert_eq!(text(&db, "SELECT group_concat(DISTINCT project_key) FROM manager_chats"), NEW, "state {state}");
    }
}

/// Told, asked and woken marks move too, so the first start after the move does not repeat any of them.
#[test]
fn the_first_start_does_not_tell_ask_or_wake_again() {
    let (_dir, db) = upgraded('a');
    let waiting = "SELECT count(*) FROM assistant_cards WHERE outbound='pending' OR wake='pending'";
    let before = one::<i64>(&db, waiting);
    start(&db);
    assert_eq!(one::<i64>(&db, waiting), before);
    let read = |key: &str| serde_json::from_str::<Value>(&text(&db, &format!("SELECT value FROM settings WHERE key='{key}'"))).unwrap();
    assert_eq!(read("agent_org")["managerOnlyAnnounced"], json!([NEW]));
    assert_eq!(read("ppm_tasks_wake_budget_state"), json!({(format!("ppm-tasks:{NEW}")): [1], (format!("ppm-tasks:{NEW} mgr-old")): [2]}));
    // The manager is told what happened after this row; the renumbering is the one new thing.
    assert_eq!(one::<i64>(&db, "SELECT count(*) FROM task_history h JOIN task_projects p USING(project_key) WHERE h.id>p.manager_news_history_id AND h.actor_kind='ppm'"), 1);
}

#[test]
fn folders_ppm_does_not_list_and_other_systems_are_left_alone() {
    let (_dir, db) = upgraded('a');
    let before = everything(&db);
    assert!(repair_at_start(&db, false, || panic!("nothing to copy")).is_empty());
    assert_eq!(everything(&db), before);
    run(&db, r"e:\removed", "INSERT INTO task_projects(project_key,project_path) VALUES(':key',':key'),('__all__','__all__')");
    start(&db);
    assert_eq!(text(&db, "SELECT group_concat(project_key,' ') FROM (SELECT * FROM task_projects ORDER BY project_key)"), format!(r"{NEW} __all__ e:\removed"));
}

#[test]
fn two_projects_that_differ_only_by_case_keep_their_own_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path(), NEW);
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('lower',?,1)", [OLD]).unwrap();
    used(&db, OLD);
    let before = everything(&db);
    start(&db);
    assert_eq!(everything(&db), before);
}

/// Adding or moving a project happens without a snapshot, so it never joins two sets of rows.
#[test]
fn a_change_without_a_snapshot_moves_but_never_joins() {
    let (_dir, mut db) = upgraded('a');
    let before = everything(&db);
    let tx = db.transaction().unwrap();
    assert_eq!(rekey(&tx, true, false).unwrap().moved, 0);
    tx.commit().unwrap();
    assert_eq!(everything(&db), before);

    let dir = tempfile::tempdir().unwrap();
    let mut db = database(dir.path(), NEW);
    used(&db, OLD);
    let tx = db.transaction().unwrap();
    assert_eq!(rekey(&tx, true, false).unwrap().moved, 1, "the project's rows; its remembered approvals stay lower-cased");
    tx.commit().unwrap();
    assert_eq!(text(&db, "SELECT project_key FROM manager_chats"), NEW);
}

/// The case of a project's folder is changed by hand: its rows follow in the same transaction.
#[test]
fn a_project_moved_to_another_spelling_takes_its_rows_along() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = database(dir.path(), NEW);
    used(&db, NEW);
    let tx = db.transaction().unwrap();
    tx.execute("UPDATE projects SET path=?", [r"D:\WORK\MyApp"]).unwrap();
    rekey_after_change(&tx, true).unwrap();
    tx.commit().unwrap();
    assert_eq!(text(&db, "SELECT project_key||(SELECT project_key FROM task_projects) FROM manager_chats"), r"D:\WORK\MyAppD:\WORK\MyApp");
}

#[test]
fn rows_that_cannot_move_do_not_keep_a_project_from_being_saved() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = database(dir.path(), NEW);
    used(&db, OLD);
    db.execute_batch("CREATE TRIGGER refuse BEFORE DELETE ON approval_pattern_tallies BEGIN SELECT RAISE(ABORT,'no'); END").unwrap();
    let before = cells(&db, |v| v.contains(OLD));
    let tx = db.transaction().unwrap();
    tx.execute("INSERT INTO projects(name,path,sort_order) VALUES('Other','E:\\Other',1)", []).unwrap();
    rekey_after_change(&tx, true).unwrap();
    tx.commit().unwrap();
    assert_eq!(one::<i64>(&db, "SELECT count(*) FROM projects"), 2);
    assert_eq!(cells(&db, |v| v.contains(OLD)), before, "nothing half moved");
}

#[test]
fn the_snapshot_holds_the_database_as_it_was() {
    let (dir, db) = upgraded('a');
    let mut copy = PathBuf::new();
    repair_at_start(&db, true, || {
        use crate::database::backup::{backup_db_sync, BackupOptions, BackupReason};
        let path = storage::db_path(dir.path()).unwrap();
        let backups = dir.path().join("snapshots");
        let taken = backup_db_sync(BackupReason::Premigrate, BackupOptions { backups_dir: Some(&backups), ..BackupOptions::for_path(&path) })?;
        copy = taken.path.clone();
        Ok(taken.path)
    });
    assert_eq!(one::<i64>(&db, "SELECT count(*) FROM manager_chats"), 1);
    assert_eq!(one::<i64>(&Connection::open(copy).unwrap(), "SELECT count(*) FROM manager_chats"), 2);
}

#[test]
fn without_a_snapshot_or_after_an_error_nothing_changes() {
    let (_dir, db) = upgraded('a');
    let before = everything(&db);
    assert!(repair_at_start(&db, true, || Err("disk full".into())).is_empty());
    assert_eq!(everything(&db), before);
    // Fails at the last step of the move, as it would again at every start: no copy is asked for.
    db.execute_batch("CREATE TRIGGER refuse BEFORE UPDATE ON settings BEGIN SELECT RAISE(ABORT,'no'); END").unwrap();
    assert!(repair_at_start(&db, true, || panic!("no copy for a change that failed")).is_empty());
    assert_eq!(everything(&db), before);
}

#[test]
fn an_old_name_never_clashes() {
    assert_eq!(old_name("Review", &["review".into()]), "Review (old)");
    assert_eq!(old_name("Review", &["REVIEW (OLD)".into(), "Review (old 2)".into()]), "Review (old 3)");
}
