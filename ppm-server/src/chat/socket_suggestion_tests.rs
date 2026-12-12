//! Claude's guess at the next prompt (`promptSuggestions: true`) through a scripted CLI. The CLI writes it after the
//! turn's `result` (sdk.d.ts: "arrives after the `result` message; consumers must keep iterating the stream after
//! `result`"), so it reaches the chat either from the parked CLI between turns or from a turn loop still reading for a
//! background task. TS (`claude-agent-sdk.ts` "prompt_suggestion", `ws/chat.ts`) hands each non-blank one to the
//! next-message suggestion service (`nativeSuggestion`), which decides whether anyone sees it: it is never broadcast
//! as it came.

use super::*;
use std::os::unix::fs::PermissionsExt;

/// Answers `initialize`, takes the prompt, runs the frames `turn` lists, then stays alive on its input like a parked CLI.
fn fake_cli(turn: &str) -> String {
    format!(
        r#"#!/usr/bin/env python3
import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

init = json.loads(sys.stdin.readline())
send({{"type": "control_response", "response": {{"subtype": "success", "request_id": init["request_id"], "response": {{}}}}}})
while True:
    user = json.loads(sys.stdin.readline())
    if user.get("type") == "user":
        break
sid = user["session_id"]
def assistant(uuid, text):
    send({{"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": uuid,
          "message": {{"role": "assistant", "content": [{{"type": "text", "text": text}}]}}}})
def result():
    send({{"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "ok"}})
def suggest(text):
    send({{"type": "prompt_suggestion", "suggestion": text, "uuid": "s-" + str(len(text)), "session_id": sid}})
{turn}
for _ in sys.stdin:
    pass
"#
    )
}

struct Rig {
    _tmp: tempfile::TempDir,
    events: broadcast::Receiver<Value>,
    preview: Arc<Mutex<Preview>>,
    task: tokio::task::JoinHandle<()>,
    _commands: mpsc::Sender<Value>,
    sid: String,
    suggestions: crate::suggestions::Suggestions,
}

impl Rig {
    /// The native suggestion the service holds for the chat's turn end.
    fn native(&self) -> Option<String> {
        self.suggestions.get().unwrap().early_native_text(&self.sid)
    }
}

/// Runs one turn against `cli`, then waits for commands with the CLI parked, as the chat actor does between turns.
async fn run_turn(cli: &str, host_turns: bool) -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    if host_turns {
        set_test_host_turns(&proj);
    }
    let home = tmp.path().join("ppm-home");
    std::fs::create_dir_all(&home).unwrap();
    let server = crate::test_server(home);
    server.suggestions.set(crate::suggestions::test_service());
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let dir = tmp.path().join("cli");
    std::fs::create_dir_all(&dir).unwrap();
    let cli_path = dir.join("fake-claude.py");
    std::fs::write(&cli_path, cli).unwrap();
    std::fs::set_permissions(&cli_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let sid = uuid::Uuid::new_v4().to_string();
    let (events_tx, events_rx) = broadcast::channel(256);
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
            preview: preview.clone(),
            commands: cmd_tx.clone(),
            events: events_tx,
            state,
            deleted,
            delete_scope,
        },
    );
    let mut inbox = CommandInbox::new(cmd_rx, wakes_rx, deleted_rx, turn.acks.clone());
    let cli = cli_path.as_os_str().to_os_string();
    let suggestions = server.suggestions.clone();
    let task = tokio::spawn(async move {
        let msg = json!({"type":"message","content":"go","permissionMode":"bypassPermissions","clientMessageId":uuid::Uuid::new_v4().to_string(),"_fromUserSocket":true});
        turn.execute_with_cli(msg, false, &mut inbox, cli).await.expect("the turn runs");
        assert!(turn.claude_warm.is_some(), "the CLI is parked after the turn");
        // Between turns: what the chat actor's idle loop does while a parked CLI is held.
        let _ = turn.next_idle_command(&mut inbox).await;
    });
    Rig { _tmp: tmp, events: events_rx, preview, task, _commands: cmd_tx, sid, suggestions }
}

/// Every event until `dones` turns have ended and then 1.5 s of quiet (the suggestion follows the last `done`).
async fn collect(rig: &mut Rig, dones: usize) -> Vec<Value> {
    let mut seen = Vec::new();
    let mut ended = 0;
    loop {
        let wait = if ended < dones { std::time::Duration::from_secs(20) } else { std::time::Duration::from_millis(1500) };
        match tokio::time::timeout(wait, rig.events.recv()).await {
            Ok(Ok(ev)) => {
                if ev["type"] == "done" {
                    ended += 1;
                }
                seen.push(ev);
            }
            Ok(Err(e)) => panic!("event recv: {e}"),
            Err(_) if ended >= dones => return seen,
            Err(_) => panic!("event timeout, {ended} of {dones} turns ended: {seen:?}"),
        }
    }
}

fn suggestions(seen: &[Value]) -> Vec<&Value> {
    seen.iter().filter(|e| e["type"] == "prompt_suggestion").collect()
}

/// The common case: the turn ends, the CLI is parked, and the suggestion it writes then reaches the suggestion service,
/// trimmed, and not the browser; a blank one is dropped, and the CLI stays parked (a suggestion is not the CLI starting
/// work of its own).
async fn a_suggestion_after_the_turn_reaches_the_chat(host_turns: bool) {
    let mut rig = run_turn(&fake_cli("assistant('a-1', 'done')\nresult()\nsuggest('   ')\nsuggest('  Run the tests  ')"), host_turns).await;
    let seen = collect(&mut rig, 1).await;
    assert!(suggestions(&seen).is_empty(), "never broadcast as it came: {seen:?}");
    assert_eq!(rig.native().as_deref(), Some("Run the tests"), "{seen:?}");
    assert!(rig.preview.lock().unwrap().warm, "the parked CLI was kept, not torn down as idle output");
    assert!(!rig.task.is_finished(), "still waiting for the next command with the CLI parked");
    rig.task.abort();
}

#[tokio::test]
async fn a_suggestion_written_after_the_result_reaches_the_chat_from_the_parked_cli() {
    a_suggestion_after_the_turn_reaches_the_chat(false).await;
}

/// The SDK host's turns (`PPM_RS_CLAUDE_SDK_HOST` on): the same frames through the same reader.
#[tokio::test]
async fn a_suggestion_reaches_the_chat_with_host_turns() {
    a_suggestion_after_the_turn_reaches_the_chat(true).await;
}

/// A background task keeps the turn loop reading after the `result`: the suggestion is taken from there too.
#[tokio::test]
async fn a_suggestion_written_while_a_background_task_runs_reaches_the_chat() {
    let script = "send({'type': 'system', 'subtype': 'task_started', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'session_id': sid})\n\
assistant('a-1', 'started it')\n\
result()\n\
suggest('Check the build')\n\
send({'type': 'system', 'subtype': 'task_notification', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'status': 'completed', 'output_file': '', 'summary': 'done', 'session_id': sid})\n\
assistant('a-2', 'it finished')\n\
result()";
    let mut rig = run_turn(&fake_cli(script), false).await;
    let seen = collect(&mut rig, 2).await;
    assert_eq!(seen.iter().filter(|e| e["type"] == "done").count(), 2, "{seen:?}");
    assert!(suggestions(&seen).is_empty(), "never broadcast as it came: {seen:?}");
    assert_eq!(rig.native().as_deref(), Some("Check the build"), "{seen:?}");
    rig.task.abort();
}
