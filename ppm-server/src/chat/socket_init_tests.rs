//! The Claude handshake end to end through a scripted CLI: frames the CLI writes before it answers
//! `initialize` (CLI 2.1.332 resuming a renamed chat, or one whose background tasks the last exit orphaned)
//! never fail the turn, and reach the turn loop as the SDK streams them.

use super::*;
use std::os::unix::fs::PermissionsExt;

/// Writes a title change and an orphaned task's notice, then answers `initialize`, takes the prompt and finishes.
const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

init = json.loads(sys.stdin.readline())
send({"type": "system", "subtype": "session_title_changed", "title": "PPM web", "session_id": "x"})
send({"type": "system", "subtype": "task_notification", "task_id": "bq1", "tool_use_id": "toolu_orphan", "status": "stopped",
      "output_file": "", "summary": "Orphaned by a previous Claude Code process exit.", "session_id": "x"})
send({"type": "control_response", "response": {"subtype": "success", "request_id": init["request_id"], "response": {}}})
user = json.loads(sys.stdin.readline())
sid = user["session_id"]
send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-1",
      "message": {"role": "assistant", "content": [{"type": "text", "text": "carried on"}]}})
send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "carried on"})
"#;

#[tokio::test]
async fn frames_before_the_handshake_answer_neither_fail_the_turn_nor_get_lost() {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let home = tmp.path().join("ppm-home");
    std::fs::create_dir_all(&home).unwrap();
    let server = crate::test_server(home);
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let dir = tmp.path().join("cli");
    std::fs::create_dir_all(&dir).unwrap();
    let cli_path = dir.join("fake-claude.py");
    std::fs::write(&cli_path, FAKE_CLI).unwrap();
    std::fs::set_permissions(&cli_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let sid = "6f1f3a52-1d43-4b8e-9a59-2f8a3c1e0b11";
    let (events_tx, mut events_rx) = broadcast::channel(256);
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
        project: "demo".into(),
        server: server.clone(),
        id: sid.to_owned(),
        cwd: proj.clone(),
        events: events_tx.clone(),
        state: state.clone(),
        deleted: deleted.clone(),
        delete_scope: delete_scope.clone(),
        started: false,
        queue: Default::default(),
        queue_paused: false,
        send_now_batch: false,
        held_cards: Vec::new(),
        trace: Arc::new(Mutex::new(crate::session_trace::Recorder::new(
            (*server.home).clone(),
            sid.to_owned(),
            "claude",
            server.vault.scrubber.clone(),
            Box::new(Vec::new),
        ))),
        bash_spy_tasks: Default::default(),
    };
    server.chats.0.lock().unwrap().insert(
        format!("demo/{sid}"),
        Handle {
            server: server.weak.clone(),
            project_path: proj.clone(),
            project: "demo".into(),
            provider: Provider::Claude,
            wakes: wakes_tx,
            deleted_signal: deleted_tx,
            acks: turn.acks.clone(),
            ack_timeout: std::time::Duration::from_secs(10),
            cards,
            tab_results: broadcast::channel(1).0,
            preview,
            commands: cmd_tx,
            events: events_tx,
            state,
            deleted,
            delete_scope,
        },
    );
    let mut inbox = CommandInbox::new(cmd_rx, wakes_rx, deleted_rx, turn.acks.clone());
    let cli = cli_path.as_os_str().to_os_string();
    let exec = tokio::spawn(async move {
        let msg = json!({"type":"message","content":"go","permissionMode":"bypassPermissions","clientMessageId":uuid::Uuid::new_v4().to_string(),"_fromUserSocket":true});
        turn.execute_with_cli(msg, false, &mut inbox, cli).await
    });
    let mut seen = Vec::new();
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(20), events_rx.recv()).await.expect("event timeout").expect("event recv");
        let done = ev["type"] == "done";
        seen.push(ev);
        if done {
            break;
        }
    }
    exec.await.unwrap().expect("the turn runs: the handshake waited for its own answer");
    let errors: Vec<&Value> = seen.iter().filter(|e| e["type"] == "error").collect();
    assert!(errors.is_empty(), "no error event: {errors:?}");
    assert_ne!(seen.last().unwrap()["resultSubtype"], "error_during_execution");
    // The orphaned task's notice written before the answer still reaches the chat, as the SDK streams it.
    assert!(
        seen.iter().any(|e| e["type"] == "subagent_status" && e["toolUseId"] == "toolu_orphan" && e["status"] == "stopped"),
        "the early task_notification was handed to the turn loop: {seen:?}"
    );
    assert!(seen.iter().any(|e| e["type"] == "turn_started"), "{seen:?}");
}
