//! ppm/186: an Antigravity chat's session-tools token names its ACP id (`socket.rs` re-keys it once agy opens the session),
//! while PPM's database keeps the chat under the id PPM gave it. Every lookup of the caller, and of a target named by
//! the ACP id, has to reach the same chat, and every key PPM keeps (spawns, pairs, unread replies, waits, cards) stays the
//! chat's own id.
use serde_json::{json, Value};

const AGY: &str = "aaaaaaaa-0000-4000-8000-000000000001"; // the chat's id in PPM
const ACP: &str = "acpacpac-0000-4000-8000-0000000000a1"; // the id agy gave it, which the token names
const CHILD: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const OTHER: &str = "cccccccc-0000-4000-8000-000000000003"; // a chat of another project

struct Fx {
    _tmp: tempfile::TempDir,
    server: crate::Server,
    proj: std::path::PathBuf,
}

fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    for (name, path) in [("demo", proj.clone()), ("other", tmp.path().join("other"))] {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES(?1,?2,0)", rusqlite::params![name, path.to_string_lossy()]).unwrap();
    }
    for (id, project) in [(AGY, "demo"), (CHILD, "demo"), (OTHER, "other")] {
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,?2,'Chat','2026-12-16T00:00:00.000Z')", [id, project]).unwrap();
    }
    db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES(?1,?2)", [AGY, ACP]).unwrap();
    Fx { _tmp: tmp, server, proj }
}

fn db(f: &Fx) -> crate::storage::Db {
    crate::storage::open_known(&f.server.home, Some(f.server.db_id)).unwrap()
}

async fn status(f: &Fx, caller: &str, args: Value, consume: bool) -> Value {
    let out = super::status(f.server.clone(), "demo".into(), caller.into(), args, consume).await.unwrap();
    serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap()
}

/// The words a refused send ends in, whether it is an error result or a refusal.
fn refusal<T: std::fmt::Debug>(res: Result<Value, crate::api::Failure>, what: &T) -> String {
    match res {
        Err(crate::api::Failure(_, message)) => message,
        Ok(out) if out["isError"] == true => out["content"][0]["text"].as_str().unwrap_or_default().to_owned(),
        Ok(out) => panic!("{what:?} was not refused: {out}"),
    }
}

#[test]
fn original_finds_the_chat_by_either_id_inside_its_project_only() {
    let f = fx();
    let db = db(&f);
    assert_eq!(super::original(&db, "demo", AGY).unwrap().as_deref(), Some(AGY));
    assert_eq!(super::original(&db, "demo", ACP).unwrap().as_deref(), Some(AGY));
    assert_eq!(super::original(&db, "other", ACP).unwrap(), None, "another project's caller is not this chat");
    assert_eq!(super::original(&db, "demo", "acpacpac-0000-4000-8000-0000000000ff").unwrap(), None);
}

#[test]
fn an_internal_chat_is_never_found_by_its_acp_id() {
    let f = fx();
    let db = db(&f);
    let internal = "dddddddd-0000-4000-8000-000000000004";
    db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,NULL,'Internal','2026-12-16T00:00:00.000Z')", [internal]).unwrap();
    db.execute("INSERT INTO internal_chats(id,folder) VALUES(?1,'/tmp/internal')", [internal]).unwrap();
    db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES(?1,'acpacpac-0000-4000-8000-0000000000d4')", [internal]).unwrap();
    assert_eq!(super::original(&db, "demo", "acpacpac-0000-4000-8000-0000000000d4").unwrap(), None);
    assert!(super::send::session(&db, "demo", "acpacpac-0000-4000-8000-0000000000d4", &json!({})).is_err());
}

#[tokio::test]
async fn status_with_no_ids_lists_the_relations_stored_under_the_chats_own_id() {
    let f = fx();
    db(&f).execute("INSERT INTO chat_spawns(child,parent) VALUES(?1,?2)", [CHILD, AGY]).unwrap();
    for caller in [AGY, ACP] {
        let out = status(&f, caller, json!({}), false).await;
        let ids: Vec<_> = out["sessions"].as_array().unwrap().iter().map(|s| s["sessionId"].as_str().unwrap().to_owned()).collect();
        assert_eq!(ids, [CHILD], "caller {caller}: {out}");
    }
}

#[tokio::test]
async fn unread_replies_are_counted_and_consumed_once_for_an_acp_caller() {
    let f = fx();
    f.server.collab_unread.add(CHILD, AGY, "m-1");
    let first = status(&f, ACP, json!({"session_ids": [CHILD]}), true).await;
    assert_eq!(first["sessions"][0]["unreadReplies"], 1, "{first}");
    let second = status(&f, ACP, json!({"session_ids": [CHILD]}), true).await;
    assert_eq!(second["sessions"][0]["unreadReplies"], 0, "read once: {second}");
}

#[tokio::test]
async fn a_chat_cannot_read_or_message_itself_by_either_id() {
    let f = fx();
    for named in [AGY, ACP] {
        let out = status(&f, ACP, json!({"session_ids": [named]}), false).await;
        assert!(out["errors"][0].as_str().unwrap().contains("your own session"), "{named}: {out}");
        let sent = crate::collab::send::call(f.server.clone(), "demo".into(), ACP.into(), json!({"session_id": named, "message": "hi"})).await;
        assert!(refusal(sent, &named).contains("own session"), "{named}");
    }
}

#[tokio::test]
async fn a_target_of_another_project_is_refused_for_an_acp_caller() {
    let f = fx();
    let out = status(&f, ACP, json!({"session_ids": [OTHER]}), false).await;
    assert!(out["errors"][0].as_str().unwrap().contains("another project"), "{out}");
    let sent = crate::collab::send::call(f.server.clone(), "demo".into(), ACP.into(), json!({"session_id": OTHER, "message": "hi"})).await;
    assert!(refusal(sent, &OTHER).contains("another project"));
}

#[tokio::test]
async fn an_acp_caller_sends_to_a_chat_of_its_project() {
    let f = fx();
    let (mut commands, _state) = f.server.chats.insert_test_handle(&f.server, "demo", f.proj.clone(), CHILD, "idle");
    let out = crate::collab::send::call(f.server.clone(), "demo".into(), ACP.into(), json!({"session_id": CHILD, "message": "hello"})).await.unwrap();
    assert_ne!(out["isError"], true, "{out}");
    let sent: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(sent["delivered"], "started", "{sent}");
    assert!(commands.try_recv().is_ok(), "the message reached the chat");
    // No pair is ever recorded under the ACP id: the UI shows cards and waits under the chat's own id.
    let under_acp: i64 = db(&f).query_row("SELECT count(*) FROM chat_pairs WHERE first=?1 OR second=?1", [ACP], |r| r.get(0)).unwrap();
    assert_eq!(under_acp, 0, "nothing is keyed by the ACP id");
}
