use super::*;
use crate::assistant::telegram::ports::Outcome;
use crate::tasks::child_alerts::target_tests::{rig, Rig, CHILD, MANAGER};
use rusqlite::params;
use serde_json::Value;

const LINKED: &str = "user-chat-1";

fn started(id: &str) -> Lifecycle {
    Lifecycle::UserMessage { session_id: id.into(), project_name: "demo".into(), text: "go".into(), origin: "user".into(), trace_origin: None, image_count: 0 }
}

fn block(id: &str, parent: Value) -> Lifecycle {
    Lifecycle::Stream { session_id: id.into(), event: json!({"type": "text", "content": "x", "parentToolUseId": parent}) }
}

fn ended(id: &str, turn_still_running: bool) -> Lifecycle {
    Lifecycle::TurnEnded {
        session_id: id.into(),
        outcome: Outcome::Done,
        final_text: None,
        error: None,
        cancelled_by: None,
        turn_still_running,
        origin: None,
        stop: None,
    }
}

fn chat(id: &str) -> Option<Changed> {
    Some(Changed::Chat(id.into()))
}

fn task(r: &Rig, id: &str, number: i64, status: &str, worker: Option<&str>) {
    let db = crate::tasks::store::open_db(&r.server).unwrap();
    db.execute(
        "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,working_session_id,created_at,updated_at)
         VALUES(?1,?2,?3,?1,?4,'later','should',?5,0,0)",
        params![id, r.key, number, status, worker],
    )
    .unwrap();
}

/// The rig's project with Tasks on and one open task its child chat works on.
fn tasks_rig() -> Rig {
    let r = rig();
    let db = crate::tasks::store::open_db(&r.server).unwrap();
    db.execute("INSERT INTO task_projects(project_key,project_path,enabled) VALUES(?1,?2,1)", params![r.key, r.path]).unwrap();
    task(&r, "worked", 1, "st-open", Some(CHILD));
    r
}

fn told_about(r: &Rig, id: &str) -> Vec<String> {
    let db = crate::tasks::store::open_db(&r.server).unwrap();
    projects_to_tell(&db, &[Changed::Chat(id.into())]).unwrap().into_iter().collect()
}

#[test]
fn a_turn_is_heard_when_it_starts_and_ends_and_not_at_every_block() {
    let mut h = Heard::default();
    assert_eq!(h.hear(&started("c")), chat("c"));
    assert_eq!(h.hear(&block("c", Value::Null)), None);
    assert_eq!(h.hear(&ended("c", false)), chat("c"));
    // A turn the CLI opens by itself has no message: its first block tells.
    assert_eq!(h.hear(&block("c", json!("toolu_1"))), None, "a subagent's block is not the chat's turn");
    assert_eq!(h.hear(&block("c", Value::Null)), chat("c"));
    assert_eq!(h.hear(&block("c", Value::Null)), None);
}

#[test]
fn a_turn_that_ends_with_another_behind_it_leaves_the_chat_running() {
    let mut h = Heard::default();
    h.hear(&started("c"));
    assert_eq!(h.hear(&ended("c", true)), None);
    assert_eq!(h.hear(&block("c", Value::Null)), None);
    assert_eq!(h.hear(&ended("c", false)), chat("c"));
}

#[test]
fn a_card_shown_and_answered_and_a_new_id_are_heard() {
    let mut h = Heard::default();
    h.hear(&started("c"));
    assert_eq!(h.hear(&Lifecycle::ApprovalShown { session_id: "c".into(), request_id: "r".into(), card: json!({}) }), chat("c"));
    let answered = Lifecycle::ApprovalResolved { session_id: "c".into(), request_id: "r".into(), approved: true, reason: String::new(), by: None, answers: None };
    assert_eq!(h.hear(&answered), chat("c"));
    assert_eq!(h.hear(&Lifecycle::PpmOnlyCardShown { session_id: "c".into(), request_id: "r".into(), kind: "db", title: None }), chat("c"));
    assert_eq!(h.hear(&Lifecycle::ApprovalQueued { session_id: "c".into(), card: json!({}) }), None, "the card in front still stands");
    assert_eq!(h.hear(&Lifecycle::Migrated { old_session_id: "c".into(), new_session_id: "n".into() }), chat("n"));
    assert_eq!(h.hear(&block("n", Value::Null)), None, "it runs on under its new id");
}

#[test]
fn a_project_shows_the_chat_working_on_its_task_the_chat_linked_to_one_and_its_manager() {
    let r = tasks_rig();
    assert_eq!(told_about(&r, CHILD), ["demo"]);
    assert_eq!(told_about(&r, LINKED), [""; 0], "no task names it");
    assert_eq!(told_about(&r, MANAGER), [""; 0], "another chat works on the only open task");
    task(&r, "nobodys", 2, "st-open", None);
    assert_eq!(told_about(&r, MANAGER), ["demo"], "a task nobody was handed shows the manager's state");
    let db = crate::tasks::store::open_db(&r.server).unwrap();
    db.execute("INSERT INTO task_links(id,task_id,kind,ref,position,added_at) VALUES('l1','nobodys','session',?1,0,0)", [LINKED]).unwrap();
    assert_eq!(told_about(&r, LINKED), ["demo"], "it works on no task, and a task links to it");
    assert_eq!(projects_showing(&db, None).unwrap(), [r.key.as_str()]);
}

#[test]
fn a_task_names_a_chat_by_any_id_it_went_by() {
    let r = tasks_rig();
    let db = crate::tasks::store::open_db(&r.server).unwrap();
    db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES(?1,'thread-1')", [CHILD]).unwrap();
    assert_eq!(told_about(&r, "thread-1"), ["demo"], "the task still names the first id");
    db.execute("UPDATE tasks SET working_session_id='thread-1'", []).unwrap();
    assert_eq!(told_about(&r, CHILD), ["demo"], "and the other way round");
}

#[test]
fn a_closed_task_and_a_project_with_tasks_off_tell_nobody() {
    let r = tasks_rig();
    let db = crate::tasks::store::open_db(&r.server).unwrap();
    db.execute("UPDATE tasks SET status_id='st-done'", []).unwrap();
    assert_eq!(told_about(&r, CHILD), [""; 0]);
    db.execute("UPDATE tasks SET status_id='st-open'", []).unwrap();
    db.execute("UPDATE task_projects SET enabled=0", []).unwrap();
    assert_eq!(told_about(&r, CHILD), [""; 0]);
    assert!(projects_showing(&db, None).unwrap().is_empty());
}

const FAST: (Duration, Duration) = (Duration::from_millis(100), Duration::from_millis(600));

/// What pages get within `wait`, each with when it came after the call.
async fn frames(rx: &mut tokio::sync::broadcast::Receiver<String>, wait: Duration) -> Vec<(Value, Duration)> {
    let from = Instant::now();
    let mut out = vec![];
    while let Ok(Ok(frame)) = tokio::time::timeout_at(from + wait, rx.recv()).await {
        out.push((serde_json::from_str(&frame).unwrap(), from.elapsed()));
    }
    out
}

#[tokio::test]
async fn a_burst_is_one_event_and_the_last_change_is_told_after_the_gap() {
    let r = tasks_rig();
    let (tx, rx) = tokio::sync::broadcast::channel(64);
    let mut pages = r.server.events.subscribe();
    run(r.server.clone(), rx, FAST.0, FAST.1);
    let said = json!({"type": "tasks:link_states", "project": "demo"});
    for event in [started(CHILD), block(CHILD, Value::Null), block(CHILD, Value::Null), ended(CHILD, false), started(LINKED)] {
        tx.send(event).unwrap();
    }
    // It comes at once after the collection; then the chat ends right behind it.
    let first = tokio::time::timeout(Duration::from_secs(10), pages.recv()).await.expect("an event").unwrap();
    assert_eq!(serde_json::from_str::<Value>(&first).unwrap(), said);
    for event in [started(CHILD), ended(CHILD, false)] {
        tx.send(event).unwrap();
    }
    let later = frames(&mut pages, Duration::from_millis(1_500)).await;
    assert_eq!(later.iter().map(|(v, _)| v).collect::<Vec<_>>(), [&said], "one more, for the last change");
    assert!(later[0].1 >= FAST.1 - Duration::from_millis(100), "not before the gap: {:?}", later[0].1);
}

#[tokio::test]
async fn a_chat_no_task_shows_tells_nobody_and_missed_events_tell_every_project() {
    let r = tasks_rig();
    let mut pages = r.server.events.subscribe();
    let (tx, rx) = tokio::sync::broadcast::channel(2);
    tx.send(started(LINKED)).unwrap();
    run(r.server.clone(), rx, FAST.0, FAST.1);
    assert_eq!(frames(&mut pages, Duration::from_millis(500)).await, []);
    // Overrun before the listener reads: it cannot know which chats changed.
    let (tx, rx) = tokio::sync::broadcast::channel(2);
    for _ in 0..5 {
        tx.send(started(LINKED)).unwrap();
    }
    run(r.server.clone(), rx, FAST.0, FAST.1);
    let got = frames(&mut pages, Duration::from_millis(500)).await;
    assert_eq!(got.len(), 1, "{got:?}");
}
