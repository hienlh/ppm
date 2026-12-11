//! ppm/83: what a Stop leaves behind, against the reference. A held message is paused one by one (TS `pauseQueue`), a
//! stream that ends with no `done` notifies no one (TS `ws/chat.ts` speaks from a `done`), and the stopped first turn's
//! `done` names the turn's last assistant message (`lastMessageUuid`). ppm/82: a name given to a Codex chat that no
//! running turn can take is kept for its next turn.

use super::*;
use std::time::Duration;

fn turn_of(server: &Server, dir: &std::path::Path, sid: &str) -> (Turn, broadcast::Receiver<Value>) {
    let (events, rx) = broadcast::channel(256);
    let turn = Turn {
        provider: Provider::Claude,
        acp: None,
        claude_warm: None,
        cancel_origin: None,
        last_error: None,
        cards: Default::default(),
        acks: Default::default(),
        preview: Default::default(),
        project: "demo".into(),
        server: server.clone(),
        id: sid.into(),
        cwd: dir.to_path_buf(),
        events,
        state: Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"thinking","pendingApproval":null}))),
        deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        delete_scope: server.chats.begin_scope(),
        started: true,
        queue: Default::default(),
        held_cards: Vec::new(),
        trace: Arc::new(Mutex::new(crate::session_trace::Recorder::new(
            (*server.home).clone(),
            sid.into(),
            "claude",
            server.vault.scrubber.clone(),
            Box::new(Vec::new),
        ))),
        bash_spy_tasks: Default::default(),
        mode_continue: None,
    };
    (turn, rx)
}

fn drain(rx: &mut broadcast::Receiver<Value>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

fn queued(content: &str, id: &str) -> Value {
    json!({"type":"message","content":content,"clientMessageId":id,"_fromUserSocket":true})
}

fn unread_rows(server: &Server, sid: &str) -> i64 {
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.query_row("SELECT count(*) FROM session_unread WHERE session_id=?1", [sid], |r| r.get(0)).unwrap()
}

/// ppm/83 NIT: TS's `done` after a Stop in the first turn carries `lastMessageUuid: lastAssistantUuid`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stopped_first_turns_done_names_the_last_assistant_message() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (turn, mut rx) = turn_of(&server, tmp.path(), "stop-uuid");
    turn.stopped_done(Some("assistant-uuid-7".into()));
    let done = drain(&mut rx).into_iter().find(|e| e["type"] == "done").expect("a done");
    assert_eq!(done["lastMessageUuid"], "assistant-uuid-7", "{done}");
    // No assistant message yet: TS's field is undefined, which JSON leaves out.
    let (turn, mut rx) = turn_of(&server, tmp.path(), "stop-no-uuid");
    turn.stopped_done(None);
    let done = drain(&mut rx).into_iter().find(|e| e["type"] == "done").expect("a done");
    assert!(done.get("lastMessageUuid").is_none(), "{done}");
}

/// ppm/83 (b): a stream that ends with no `done` (Codex, Antigravity, a CLI that already yielded its `done`) leaves no
/// unread mark and no "Chat completed"; the `done` that does exist (the stopped first Claude turn's) still does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_with_no_done_notifies_no_one_but_a_done_does() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (idle, done) = {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)", [tmp.path().to_str().unwrap()]).unwrap();
        (
            crate::chat::sessions::insert_session(&db, "demo", "idle", false).unwrap().0,
            crate::chat::sessions::insert_session(&db, "demo", "done", false).unwrap().0,
        )
    };
    let (turn, mut rx) = turn_of(&server, tmp.path(), &idle);
    turn.stopped_idle();
    let (control, _control_rx) = turn_of(&server, tmp.path(), &done);
    control.stopped_done(None);
    // The control proves the probe can see an unread mark; give the idle one the same time to show up.
    for _ in 0..50 {
        if unread_rows(&server, &done) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(unread_rows(&server, &done) > 0, "a `done` marks the chat unread");
    assert_eq!(unread_rows(&server, &idle), 0, "a stream that ended with no `done` marks nothing");
    let events = drain(&mut rx);
    assert!(events.iter().all(|e| e["type"] != "done"), "stopped_idle sends no done: {events:?}");
    assert!(events.iter().any(|e| e["type"] == "phase_changed" && e["phase"] == "idle"), "{events:?}");
}

/// ppm/83 (a): a Stop pauses each held message, not the chat's queue. A message held in a later turn goes out at that
/// turn's end; what the Stop paused waits for Send now.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_pauses_the_messages_held_then_and_a_later_one_still_goes_out() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "stop-queue");
    turn.enqueue(queued("held before the stop", "a"));
    turn.pause_queue();
    let queue_state = drain(&mut rx).into_iter().filter(|e| e["type"] == "queue_state").last().expect("a queue_state");
    assert_eq!(queue_state["queue"][0]["paused"], true, "{queue_state}");
    assert!(!turn.queue_ready(), "nothing a Stop paused is ready to go out by itself");
    assert!(turn.take_queued_batch().is_none());

    // The next turn: a message queued behind it is not held back by the earlier Stop.
    turn.enqueue(queued("held in the next turn", "b"));
    let queue_state = drain(&mut rx).into_iter().filter(|e| e["type"] == "queue_state").last().expect("a queue_state");
    assert_eq!(queue_state["queue"][0]["paused"], true, "{queue_state}");
    assert!(queue_state["queue"][1].get("paused").is_none(), "{queue_state}");
    assert!(turn.queue_ready());
    let next = turn.take_queued_batch().expect("the later message goes out");
    assert_eq!(next["content"], "held in the next turn");
    assert!(!turn.queue_ready(), "the paused one still waits");
    assert_eq!(turn.queue.len(), 1);

    // Send now takes what the Stop paused. The queue is announced once, as it empties (TS announces on the drain only).
    drain(&mut rx);
    turn.resume_queue();
    assert!(drain(&mut rx).iter().all(|e| e["type"] != "queue_state"), "unpausing announces nothing by itself");
    let sent = turn.take_queued_batch().expect("Send now sends it");
    assert_eq!(sent["content"], "held before the stop");
    let states: Vec<Value> = drain(&mut rx).into_iter().filter(|e| e["type"] == "queue_state").collect();
    assert_eq!(states.len(), 1, "{states:?}");
    assert_eq!(states[0]["queue"], json!([]), "{states:?}");
}

/// ppm/83 (a): paused entries are skipped, not merged, when several unpaused ones go out together.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_leaves_the_paused_entries_between_its_messages_in_the_queue() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, _rx) = turn_of(&server, tmp.path(), "stop-batch");
    turn.enqueue(queued("paused one", "p"));
    turn.pause_queue();
    turn.enqueue(queued("first", "x"));
    turn.enqueue(queued("second", "y"));
    let merged = turn.take_queued_batch().expect("both unpaused messages go together");
    let content = merged["content"].as_str().unwrap();
    assert!(content.contains("first") && content.contains("second") && !content.contains("paused one"), "{content}");
    assert_eq!(turn.queue.len(), 1);
    assert_eq!(turn.queue[0].0["content"], "paused one");
}

fn codex_handle(server: &Server, dir: &std::path::Path, provider: Provider, id: &str) -> Arc<Mutex<Preview>> {
    let (events, _) = broadcast::channel(8);
    let (cmd_tx, _cmd_rx) = mpsc::channel(4);
    let (wakes_tx, _wakes_rx) = mpsc::channel(4);
    let (deleted_tx, _deleted_rx) = tokio::sync::watch::channel(false);
    let preview: Arc<Mutex<Preview>> = Default::default();
    server.chats.0.lock().unwrap().insert(
        format!("demo/{id}"),
        Handle {
            server: server.weak.clone(),
            project_path: dir.to_path_buf(),
            project: "demo".into(),
            provider,
            wakes: wakes_tx,
            deleted_signal: deleted_tx,
            acks: Default::default(),
            ack_timeout: Duration::from_secs(10),
            cards: Default::default(),
            tab_results: broadcast::channel(1).0,
            preview: preview.clone(),
            commands: cmd_tx,
            events,
            state: Arc::new(Mutex::new(json!({"sessionId":id,"phase":"idle","pendingApproval":null}))),
            deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            delete_scope: server.chats.begin_scope(),
        },
    );
    preview
}

/// ppm/82: no turn holds the thread (the turn ended before the name was sent): the name is kept, not lost with a WARN.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_given_between_turns_is_held_for_the_next_one() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let preview = codex_handle(&server, tmp.path(), Provider::Codex, "codex-between");
    assert_eq!(server.chats.name_codex_thread("demo", "codex-between", "Worker"), Named::Held);
    assert_eq!(preview.lock().unwrap().codex_name_held.as_deref(), Some("Worker"));
    // The newest name wins: one thread has one name.
    assert_eq!(server.chats.name_codex_thread("demo", "codex-between", "Renamed"), Named::Held);
    assert_eq!(preview.lock().unwrap().codex_name_held.as_deref(), Some("Renamed"));
    // A chat that is not Codex has nothing to carry a name.
    codex_handle(&server, tmp.path(), Provider::Claude, "claude-chat");
    assert_eq!(server.chats.name_codex_thread("demo", "claude-chat", "Worker"), Named::No);
    assert_eq!(server.chats.name_codex_thread("demo", "no-such-chat", "Worker"), Named::No);
}

/// ppm/82: the narrow slot. A turn that is ending took no more from its channel (its receiver is gone, or it will not read
/// again): the name told to it must still be there for the next turn, not dropped with the channel and no WARN.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_a_ending_turn_never_read_is_still_held_for_the_next_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let preview = codex_handle(&server, tmp.path(), Provider::Codex, "codex-slot");
    // The turn's loop is alive but ends before it reads: the wake is sent, and nothing takes the name.
    let (tx, rx) = mpsc::unbounded_channel::<()>();
    preview.lock().unwrap().codex_name = Some(tx);
    assert_eq!(server.chats.name_codex_thread("demo", "codex-slot", "Worker"), Named::Sent);
    drop(rx);
    assert_eq!(preview.lock().unwrap().codex_name_held.as_deref(), Some("Worker"), "the name outlives the channel");
    // Its receiver already gone: the wake cannot be sent, so the name is held for the next turn.
    assert_eq!(server.chats.name_codex_thread("demo", "codex-slot", "Worker 2"), Named::Held);
    assert_eq!(preview.lock().unwrap().codex_name_held.as_deref(), Some("Worker 2"));
}

/// ppm/83 (a): Send now takes the longest prefix that can go as one message (TS `dispatchQueued` with `paused`); what
/// cannot join it stays paused, as TS leaves it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_now_unpauses_only_what_goes_out_together() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, _rx) = turn_of(&server, tmp.path(), "stop-prefix");
    turn.enqueue(queued("one", "p1"));
    // A slash command never joins another message (`queue_merge::joinable`).
    turn.enqueue(queued("/compact", "p2"));
    turn.pause_queue();
    turn.resume_queue();
    assert!(turn.queue[0].1.get("paused").is_none());
    assert_eq!(turn.queue[1].1["paused"], true, "what cannot go with it stays paused");
    assert_eq!(turn.take_queued_batch().expect("the first goes")["content"], "one");
    assert!(turn.take_queued_batch().is_none(), "the slash command waits for the next Send now");
}
