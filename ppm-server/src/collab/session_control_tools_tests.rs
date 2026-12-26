//! `session_stop` and `session_delete` reach only the chats the caller opened and the chats those opened, stop a turn the
//! way the Stop button does, and delete through the session list's route (which revokes the chat's token).
use super::*;
use crate::collab::cli_tools::{call, SESSION_DELETE, SESSION_STOP};
use serde_json::{json, Value};

const CALLER: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const CHILD: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const GRANDCHILD: &str = "cccccccc-0000-4000-8000-000000000003";
const SIBLING: &str = "dddddddd-0000-4000-8000-000000000004";
const PARENT: &str = "eeeeeeee-0000-4000-8000-000000000005";

struct Fx {
    _tmp: tempfile::TempDir,
    server: Server,
    proj: std::path::PathBuf,
}

/// PARENT opened CALLER, CALLER opened CHILD, CHILD opened GRANDCHILD; SIBLING is a chat of the project nobody here opened.
fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    for id in [CALLER, CHILD, GRANDCHILD, SIBLING, PARENT] {
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Helper','2026-12-27T00:00:00.000Z')", [id]).unwrap();
    }
    for (child, parent) in [(CALLER, PARENT), (CHILD, CALLER), (GRANDCHILD, CHILD)] {
        db.execute("INSERT INTO chat_spawns(child,parent) VALUES(?1,?2)", [child, parent]).unwrap();
    }
    Fx { _tmp: tmp, server, proj }
}

async fn run(f: &Fx, tool: &str, args: Value) -> Value {
    call(f.server.clone(), "demo".into(), CALLER.into(), tool, args).await.unwrap()
}

fn text(v: &Value) -> &str {
    v["content"][0]["text"].as_str().unwrap_or_default()
}

fn exists(f: &Fx, id: &str) -> bool {
    let db = crate::storage::open_known(&f.server.home, Some(f.server.db_id)).unwrap();
    db.query_row("SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1)", [id], |r| r.get(0)).unwrap()
}

#[tokio::test]
async fn session_stop_refuses_a_chat_it_did_not_create() {
    let f = fx();
    for target in [SIBLING, PARENT] {
        let (mut commands, _state) = f.server.chats.insert_test_handle(&f.server, "demo", f.proj.clone(), target, "thinking");
        let out = run(&f, SESSION_STOP, json!({"session_id": target})).await;
        assert_eq!(out["isError"], true, "{target}");
        assert_eq!(text(&out), NOT_YOURS);
        assert!(commands.try_recv().is_err(), "no stop reached {target}");
    }
    let me = run(&f, SESSION_STOP, json!({"session_id": CALLER})).await;
    assert!(me["isError"] == true && text(&me).contains("this chat itself"), "{me}");
}

#[tokio::test]
async fn session_stop_stops_a_child_as_the_stop_button_does() {
    let f = fx();
    let (mut commands, state) = f.server.chats.insert_test_handle(&f.server, "demo", f.proj.clone(), CHILD, "thinking");
    let (s, project) = (f.server.clone(), "demo".to_owned());
    let task = tokio::spawn(async move { call(s, project, CALLER.into(), SESSION_STOP, json!({"session_id": CHILD})).await.unwrap() });
    let sent = tokio::time::timeout(std::time::Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
    assert_eq!(sent, json!({"type": "cancel", "_cancelBy": "session"}));
    state.lock().unwrap()["phase"] = json!("idle");
    let out: Value = serde_json::from_str(text(&task.await.unwrap())).unwrap();
    assert_eq!(out["outcome"], "stopped");
    assert_eq!(out["chat"]["sessionId"], CHILD);

    let idle = run(&f, SESSION_STOP, json!({"session_id": CHILD})).await;
    let idle: Value = serde_json::from_str(text(&idle)).unwrap();
    assert_eq!(idle["outcome"], "not_running");
}

#[tokio::test]
async fn session_delete_reaches_a_grandchild() {
    let f = fx();
    let held = f.server.chat_cli_tokens.open(GRANDCHILD, "demo");
    let token = held.env().1;
    let out = run(&f, SESSION_DELETE, json!({"session_id": GRANDCHILD})).await;
    assert_ne!(out["isError"], true, "{out}");
    let out: Value = serde_json::from_str(text(&out)).unwrap();
    assert_eq!(out["outcome"], "deleted");
    assert!(!exists(&f, GRANDCHILD), "the grandchild is gone");
    assert!(exists(&f, CHILD) && exists(&f, CALLER), "nothing else went");
    assert_eq!(f.server.chat_cli_tokens.resolve(&token), None, "the deleted chat's token stops working");
}

#[tokio::test]
async fn session_delete_refuses_other_chats_and_odd_ids() {
    let f = fx();
    for (args, says) in [
        (json!({"session_id": SIBLING}), NOT_YOURS),
        (json!({"session_id": PARENT}), NOT_YOURS),
        (json!({"session_id": CALLER}), "this chat itself"),
        (json!({"session_id": "ffffffff-0000-4000-8000-00000000000f"}), "No PPM chat with that id"),
        (json!({"session_id": "not an id!"}), "`session_id` must be"),
        (json!({"session_id": 42}), "`session_id` must be"),
        (json!({}), "`session_id` must be"),
    ] {
        let out = run(&f, SESSION_DELETE, args.clone()).await;
        assert!(out["isError"] == true && text(&out).contains(says), "{args}: {out}");
    }
    for id in [SIBLING, PARENT, CALLER] {
        assert!(exists(&f, id), "{id} was left alone");
    }
}

#[tokio::test]
async fn the_assistant_is_sent_to_its_own_chat_tools() {
    let f = fx();
    let out = call(f.server.clone(), crate::assistant::sessions::PROJECT.into(), "asst-1".into(), SESSION_DELETE, json!({"session_id": CHILD}))
        .await
        .unwrap();
    assert!(out["isError"] == true && text(&out).contains("chat_delete"), "{out}");
    assert!(exists(&f, CHILD));
}
