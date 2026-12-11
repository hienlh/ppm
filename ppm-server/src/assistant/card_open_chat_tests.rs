//! `card-open-chat.test.ts` and `pickCardOpenChat` (a5728d4ff).
use super::*;

fn chat(id: &str) -> ChatRef {
    ChatRef { session_id: id.into(), provider_id: "claude".into(), title: id.to_uppercase(), task_ref: None }
}

#[test]
fn the_named_chat_wins_over_the_task_s_and_the_manager_is_never_offered() {
    let task = ChatRef { task_ref: Some("ppm/7".into()), ..chat("w") };
    assert_eq!(pick("needs_decision", Some("m"), Some(chat("n")), Some(task.clone())).unwrap()["via"], "chat");
    let by_task = pick("done", Some("m"), None, Some(task.clone())).unwrap();
    assert_eq!(by_task, json!({"sessionId":"w","providerId":"claude","title":"W","via":"task","taskRef":"ppm/7"}));
    // The manager itself is what the card already opens: the task's chat stands in, then nothing.
    assert_eq!(pick("urgent", Some("m"), Some(chat("m")), Some(task.clone())).unwrap()["sessionId"], "w");
    assert_eq!(pick("failed", Some("w"), None, Some(task.clone())), None);
    for kind in ["approval", "question", "digest", "rules_change", "budget"] {
        assert_eq!(pick(kind, Some("m"), Some(chat("n")), Some(task.clone())), None, "{kind}");
    }
}

struct Db {
    _tmp: tempfile::TempDir,
    db: Connection,
    manager: String,
    worker: String,
    foreign: String,
}

fn db() -> Db {
    let tmp = tempfile::tempdir().unwrap();
    let db = crate::storage::open(tmp.path()).unwrap().detach();
    db.execute_batch(
        "INSERT INTO projects(name,path,sort_order) VALUES('ppm','/work/ppm',0),('other','/work/other',1);
         INSERT INTO task_statuses(id,project_key,name,base_group,position) VALUES('st','/work/ppm','Doing','active',0);",
    )
    .unwrap();
    let manager = crate::chat::sessions::insert_session(&db, "ppm", "Manager", false).unwrap().0;
    let worker = crate::chat::sessions::insert_session(&db, "ppm", "Fix the build", false).unwrap().0;
    let foreign = crate::chat::sessions::insert_session(&db, "other", "Elsewhere", false).unwrap().0;
    Db { _tmp: tmp, db, manager, worker, foreign }
}

fn task(db: &Connection, id: &str, project: &str, working: Option<&str>) {
    db.execute(
        "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,working_session_id,created_at,updated_at)
         VALUES(?1,?2,(SELECT coalesce(max(number),0)+1 FROM tasks),'T','st','now','must',?3,1,1)",
        rusqlite::params![id, project, working],
    )
    .unwrap();
}

fn card(d: &Db, kind: &str, payload: Value) -> Value {
    json!({"kind":kind,"projectKey":"/work/ppm","sessionId":d.manager,"payload":payload})
}

#[test]
fn a_report_opens_the_chat_it_named_with_the_title_the_user_sees() {
    let d = db();
    d.db.execute("INSERT INTO session_titles(session_id,title) VALUES(?1,'Renamed')", [&d.worker]).unwrap();
    let open = resolve(&d.db, &card(&d, "needs_decision", json!({"aboutChat":{"sessionId":d.worker}}))).unwrap();
    assert_eq!(open, json!({"sessionId":d.worker,"providerId":"claude","title":"Renamed","via":"chat"}));
}

#[test]
fn else_the_chat_working_on_its_task_read_live() {
    let d = db();
    task(&d.db, "t1", "/work/ppm", Some(&d.worker));
    let c = card(&d, "done", json!({"aboutTask":{"taskId":"t1","ref":"ppm/1"}}));
    assert_eq!(resolve(&d.db, &c).unwrap()["taskRef"], "ppm/1");
    // Handed back to the manager since: the card opens nothing more than itself.
    d.db.execute("UPDATE tasks SET working_session_id=?1 WHERE id='t1'", [&d.manager]).unwrap();
    assert_eq!(resolve(&d.db, &c), None);
    // A deleted task names no chat.
    d.db.execute("UPDATE tasks SET working_session_id=?1, deleted_at=5 WHERE id='t1'", [&d.worker]).unwrap();
    assert_eq!(resolve(&d.db, &c), None);
}

#[test]
fn no_chat_of_another_project_an_unknown_id_or_the_manager_itself() {
    let d = db();
    for named in [d.foreign.as_str(), "no-such-chat", d.manager.as_str()] {
        assert_eq!(resolve(&d.db, &card(&d, "urgent", json!({"aboutChat":{"sessionId":named}}))), None, "{named}");
    }
    // A task of another project, even one whose working chat is of this project, names nothing.
    task(&d.db, "t2", "/work/other", Some(&d.worker));
    assert_eq!(resolve(&d.db, &card(&d, "failed", json!({"aboutTask":{"taskId":"t2","ref":"other/1"}}))), None);
    // A card with no project names nothing.
    let mut c = card(&d, "urgent", json!({"aboutChat":{"sessionId":d.worker}}));
    c["projectKey"] = Value::Null;
    assert_eq!(resolve(&d.db, &c), None);
}

#[test]
fn what_a_report_keeps_as_about_chat() {
    let d = db();
    assert_eq!(project_chat(&d.db, "/work/ppm", &d.worker), Some(d.worker.clone()));
    assert_eq!(project_chat(&d.db, "/work/ppm", &d.foreign), None);
    assert_eq!(project_chat(&d.db, "/work/ppm", "nope"), None);
}
