//! ppm/108: "Chat completed" only once a chat is done and waits for the user, through the chat actor and a scripted
//! Claude CLI, with a 1 s notification delay. A chain of turns the user started (background work, its follow-up) sends
//! one; turns only another chat opened send none; a chat that runs again during the delay sends nothing then, and one
//! at the end of the chain.

use super::*;

/// Answers `initialize` and every control request, then plays one script per user message, picked by a token in it.
const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, sys, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

n = 0
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": msg["request_id"], "response": {}}})
        continue
    if msg.get("type") != "user":
        continue
    sid, text = msg["session_id"], json.dumps(msg)
    def assistant(t):
        global n
        n += 1
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-%d" % n,
              "message": {"role": "assistant", "content": [{"type": "text", "text": t}]}})
    def result():
        send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "ok"})
    def task(subtype, status=None):
        ev = {"type": "system", "subtype": subtype, "task_id": "bg1", "tool_use_id": "toolu_bg", "session_id": sid}
        if status:
            ev.update({"status": status, "output_file": "", "summary": "done"})
        send(ev)
    if "@@chain@@" in text:
        task("task_started")
        assistant("started the build in the background")
        result()
        time.sleep(0.3)
        task("task_notification", "completed")
        assistant("the build passed")
        result()
    elif "@@slow@@" in text:
        time.sleep(2.0)
        assistant("report read")
        result()
    else:
        assistant("noted")
        result()
"#;

pub(super) struct Rig {
    pub(super) _tmp: tempfile::TempDir,
    pub(super) server: Server,
    pub(super) sid: String,
    pub(super) events: broadcast::Receiver<Value>,
    pub(super) commands: mpsc::Sender<Value>,
    pub(super) task: tokio::task::JoinHandle<()>,
}

pub(super) fn message(token: &str, user: bool) -> Value {
    let mut msg = json!({"type":"message","content":format!("please {token}"),"permissionMode":"bypassPermissions",
        "clientMessageId":uuid::Uuid::new_v4().to_string()});
    if user {
        msg["_fromUserSocket"] = json!(true);
    } else {
        // What `send_to_session` delivers: another chat's message.
        msg["_origin"] = json!("session");
    }
    msg
}

/// Runs `first` as the chat's first turn, then every message sent on `commands` as a turn of its own, as the actor does.
async fn rig(first: Value) -> Rig {
    rig_with(FAKE_CLI, first, |_| {}).await
}

/// [`rig`] with a CLI script of the caller's (at `cli/fake-claude.py` in the rig's folder) and a server `seed`ed first.
pub(super) async fn rig_with(script: &str, first: Value, seed: impl FnOnce(&Server)) -> Rig {
    rig_in("demo", script, first, seed).await
}

/// [`rig_with`] for a chat of `project` (`__assistant__`: a PPM Assistant chat, working in the demo project's folder).
pub(super) async fn rig_in(project: &str, script: &str, first: Value, seed: impl FnOnce(&Server)) -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let home = tmp.path().join("ppm-home");
    std::fs::create_dir_all(&home).unwrap();
    let server = crate::test_server(home);
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    crate::notifications::write(&db, "notifications", &json!({"delay_seconds": 1})).unwrap();
    seed(&server);
    let dir = tmp.path().join("cli");
    std::fs::create_dir_all(&dir).unwrap();
    let cli_path = dir.join("fake-claude.py");
    crate::test_fake_script::write_fake_script(&cli_path, script);

    let sid = uuid::Uuid::new_v4().to_string();
    let (events_tx, events_rx) = broadcast::channel(512);
    let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"idle","pendingApproval":null})));
    let cards: Arc<Mutex<Cards>> = Default::default();
    let preview: Arc<Mutex<Preview>> = Default::default();
    let (cmd_tx, cmd_rx) = mpsc::channel(16);
    let (wakes_tx, wakes_rx) = mpsc::channel(4);
    let (deleted_tx, deleted_rx) = tokio::sync::watch::channel(false);
    let delete_scope = server.chats.begin_scope();
    let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut turn = Turn {
        provider: Provider::Claude,
        acp: None,
        claude_warm: None,
        cancel_origin: None,
        last_error: None,
        cards: cards.clone(),
        acks: Default::default(),
        preview: preview.clone(),
        project: project.into(),
        server: server.clone(),
        id: sid.clone(),
        cwd: proj.clone(),
        events: events_tx.clone(),
        state: state.clone(),
        deleted: deleted.clone(),
        delete_scope: delete_scope.clone(),
        started: false,
        queue: Default::default(),
        held_cards: Vec::new(),
        trace: Arc::new(Mutex::new(crate::session_trace::Recorder::new(
            (*server.home).clone(),
            sid.clone(),
            "claude",
            server.vault.scrubber.clone(),
            Box::new(Vec::new),
        ))),
        bash_spy_tasks: Default::default(),
        mode_continue: None,
    };
    server.chats.0.lock().unwrap().insert(
        format!("{project}/{sid}"),
        Handle {
            server: server.weak.clone(),
            project_path: proj.clone(),
            project: project.into(),
            provider: Provider::Claude,
            wakes: wakes_tx,
            deleted_signal: deleted_tx,
            acks: turn.acks.clone(),
            ack_timeout: std::time::Duration::from_secs(10),
            cards,
            tab_results: broadcast::channel(1).0,
            preview,
            commands: cmd_tx.clone(),
            events: events_tx,
            state,
            deleted,
            delete_scope,
        },
    );
    let mut inbox = CommandInbox::new(cmd_rx, wakes_rx, deleted_rx, turn.acks.clone());
    let cli = cli_path.as_os_str().to_os_string();
    let task = tokio::spawn(async move {
        let begins = |turn: &mut Turn, msg: &Value| {
            let own = turn.claude_warm.as_ref().filter(|p| p.own_turn).map(own_turn_origin);
            turn.turn_begins(msg, msg["clientMessageId"].as_str().unwrap_or(""), own);
        };
        begins(&mut turn, &first);
        turn.execute_with_cli(first, false, &mut inbox, cli.clone()).await.expect("the turn runs");
        while let Some(cmd) = turn.next_idle_command(&mut inbox).await {
            if cmd["type"] == "message" {
                begins(&mut turn, &cmd);
                turn.execute_with_cli(cmd, false, &mut inbox, cli.clone()).await.expect("the turn runs");
            } else if cmd["type"] == "release_idle" {
                turn.drop_warm_claude("release_idle");
            }
        }
    });
    Rig { _tmp: tmp, server, sid, events: events_rx, commands: cmd_tx, task }
}

/// Waits for `n` more turn ends.
pub(super) async fn dones(rig: &mut Rig, n: usize) {
    let mut seen = 0;
    while seen < n {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(20), rig.events.recv())
            .await
            .expect("a turn ends")
            .expect("events");
        if ev["type"] == "done" {
            seen += 1;
        }
    }
}

/// "Chat completed" notifications recorded for the chat (every one goes into the feed before any channel).
pub(super) fn sent(rig: &Rig) -> usize {
    let db = crate::storage::open_known(&rig.server.home, Some(rig.server.db_id)).unwrap();
    let feed = crate::notifications::feed::list(&db, Some(50.0), None).unwrap();
    feed["rows"].as_array().unwrap().iter().filter(|r| r["sessionId"] == rig.sid.as_str()).count()
}

pub(super) async fn settle(ms: u64) {
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chain_of_turns_the_user_started_sends_one_and_a_later_report_none() {
    let mut rig = rig(message("@@chain@@", true)).await;
    // The first turn ends with the build still running in the background; the CLI's follow-up ends the chain.
    dones(&mut rig, 2).await;
    settle(2000).await;
    assert_eq!(sent(&rig), 1, "one for the chain, at its end");
    // Another chat reports afterwards: nothing owed any more.
    rig.commands.send(message("report", false)).await.unwrap();
    dones(&mut rig, 1).await;
    settle(1800).await;
    assert_eq!(sent(&rig), 1);
    rig.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_that_only_hears_from_other_chats_sends_none() {
    let mut rig = rig(message("report", false)).await;
    dones(&mut rig, 1).await;
    rig.commands.send(message("report", false)).await.unwrap();
    dones(&mut rig, 1).await;
    settle(1800).await;
    assert_eq!(sent(&rig), 0);
    let db = crate::storage::open_known(&rig.server.home, Some(rig.server.db_id)).unwrap();
    assert_eq!(crate::notifications::chat_notify::unread_count(&db, &rig.sid), 2, "still marked unread");
    rig.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_that_runs_again_during_the_delay_sends_none_until_it_is_done() {
    let mut rig = rig(message("quick", true)).await;
    dones(&mut rig, 1).await;
    // Another chat's report starts a 2 s turn while the 1 s delay runs.
    settle(200).await;
    rig.commands.send(message("@@slow@@", false)).await.unwrap();
    settle(1300).await;
    assert_eq!(sent(&rig), 0, "voided: the chat ran again during the delay");
    // The chain ends with the report's turn; the user is still owed one.
    dones(&mut rig, 1).await;
    settle(2000).await;
    assert_eq!(sent(&rig), 1);
    rig.task.abort();
}
