//! Whose a chat is, read from a real database: the manager it was handed work by and the open task it works on. The
//! fixture is shared with the delegated chat entry's tests, which read the same database.
use super::target::{live_chat_target, works_for_another_chat};
use crate::chat::remembered_approvals::project_key;
use rusqlite::{params, Connection};

pub(crate) const MANAGER: &str = "manager-chat-1";
pub(crate) const CHILD: &str = "child-chat-1";

pub(crate) struct Rig {
    _dir: tempfile::TempDir,
    pub(crate) server: crate::Server,
    pub(crate) path: String,
    pub(crate) key: String,
}

fn chat(db: &Connection, id: &str) {
    db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo',?1,'2026-12-09T17:00:00Z')", [id]).unwrap();
}

pub(crate) fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path().join("home"));
    let path = dir.path().join("demo").to_string_lossy().into_owned();
    std::fs::create_dir_all(&path).unwrap();
    let key = project_key(&path);
    let db = crate::tasks::store::open_db(&server).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&path]).unwrap();
    // The user's own instructions and memories stay out of these turns.
    db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai','{\"share_provider_context\":false}')", []).unwrap();
    for id in [MANAGER, "middle-chat-1", CHILD, "user-chat-1"] {
        chat(&db, id);
    }
    db.execute(
        "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?2,?3,'claude','user',1)",
        params![key, path, MANAGER],
    )
    .unwrap();
    db.execute("INSERT INTO chat_spawns(child,parent) VALUES('middle-chat-1',?1),(?2,'middle-chat-1')", params![MANAGER, CHILD]).unwrap();
    db.execute("INSERT INTO task_statuses(id,project_key,name,base_group) VALUES('st-open',?1,'Open','active'),('st-done',?1,'Done','closed')", [&key]).unwrap();
    drop(db);
    Rig { _dir: dir, server, path, key }
}

fn task(db: &Connection, key: &str, id: &str, number: i64, title: &str, status: &str, worker: &str) {
    db.execute(
        "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,working_session_id,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,'later','should',?6,0,0)",
        params![id, key, number, title, status, worker],
    )
    .unwrap();
}

#[test]
fn a_chat_is_the_managers_when_it_opened_it_through_another_or_the_chat_works_an_open_task() {
    let r = rig();
    let db = crate::tasks::store::open_db(&r.server).unwrap();
    let child = live_chat_target(&db, CHILD).unwrap();
    assert_eq!((child.project_key.as_str(), child.project_name.as_str(), child.managed, child.task.is_none()), (r.key.as_str(), "demo", true, true));
    assert_eq!(child.chat_title.as_deref(), Some(CHILD));
    assert!(!live_chat_target(&db, "user-chat-1").unwrap().managed);
    assert!(!live_chat_target(&db, MANAGER).unwrap().managed);
    // A closed task does not make the chat the manager's; an open one does.
    task(&db, &r.key, "t-closed", 1, "Old", "st-done", "user-chat-1");
    assert!(!live_chat_target(&db, "user-chat-1").unwrap().managed);
    task(&db, &r.key, "t-open", 2, "Fix it", "st-open", "user-chat-1");
    let worker = live_chat_target(&db, "user-chat-1").unwrap();
    assert!(worker.managed);
    let t = worker.task.unwrap();
    assert_eq!((t.id.as_str(), t.number, t.title.as_str()), ("t-open", 2, "Fix it"));
    assert!(live_chat_target(&db, "unknown-chat-9").is_none());
}

#[test]
fn a_chat_renamed_after_the_task_named_it_still_finds_its_task() {
    let r = rig();
    let db = crate::tasks::store::open_db(&r.server).unwrap();
    chat(&db, "draft-chat-01");
    db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('draft-chat-01','thread-chat-01')", []).unwrap();
    task(&db, &r.key, "t-port", 1, "Port it", "st-open", "draft-chat-01");
    let target = live_chat_target(&db, "thread-chat-01").unwrap();
    assert!(target.managed);
    assert_eq!(target.task.unwrap().id, "t-port");
    // Asked under the id it had before, it is the same chat.
    assert_eq!(live_chat_target(&db, "draft-chat-01").unwrap().task.unwrap().id, "t-port");
}

#[test]
fn a_design_chat_or_an_assistant_session_is_nobodys_to_nudge() {
    let r = rig();
    let db = crate::tasks::store::open_db(&r.server).unwrap();
    db.execute("INSERT INTO session_designs(session_id,design_slug) VALUES(?1,'a-design')", [CHILD]).unwrap();
    assert!(!live_chat_target(&db, CHILD).unwrap().managed);
    assert!(!works_for_another_chat(&db, CHILD));
    db.execute("INSERT INTO assistant_sessions(id,provider,title,created) VALUES('assistant-1','claude','A','x')", []).unwrap();
    assert!(live_chat_target(&db, "assistant-1").is_none());
}

