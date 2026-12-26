//! ppm/371: a background task that ends a moment before the turn's last message makes the Claude CLI open a follow-up
//! turn of its own right after the `result`. PPM has parked the CLI by then and closes it as `idle_output`; the chat
//! must then hear what ended from PPM itself, as a system note with the task, its exit code and its last output lines.

use super::*;

/// Answers `initialize`, takes the prompt, runs `turn`, then stays alive on its input like a parked CLI.
fn fake_cli(turn: &str) -> String {
    format!(
        r#"#!/usr/bin/env python3
import json, sys, time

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
{turn}
for _ in sys.stdin:
    pass
"#
    )
}

struct Rig {
    _tmp: tempfile::TempDir,
    server: Server,
    preview: Arc<Mutex<Preview>>,
    /// The command the chat actor took next with its CLI parked.
    task: tokio::task::JoinHandle<Option<Value>>,
    _commands: mpsc::Sender<Value>,
    sid: String,
    output: std::path::PathBuf,
    /// Every frame the chat's tabs were sent.
    events: broadcast::Receiver<Value>,
}

/// Runs one turn against the script `turn` (`OUT` in it is replaced by the task's output file), then waits for the
/// chat's next command with the CLI parked, as the chat actor does between turns.
async fn run_turn(turn: &str) -> Rig {
    run_turn_with(turn, false).await
}

/// `run_turn`, where `host_ended` makes the fake CLI's exit read as the SDK host PPM ended on purpose; the turn then
/// leaves no CLI parked, so nothing is waited for after it.
async fn run_turn_with(turn: &str, host_ended: bool) -> Rig {
    start_rig(turn, host_ended, false).await
}

/// `run_turn_with`; `accounts` seeds two Claude accounts, `lent` (the one the chat's first turn runs on) and `spare`,
/// both with room, and leaves the CLI unchecked after the turn: a test that caps `lent` closes it.
async fn start_rig(turn: &str, host_ended: bool, accounts: bool) -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    if host_ended {
        set_test_host_ends_on_purpose(&proj);
    }
    let home = tmp.path().join("ppm-home");
    std::fs::create_dir_all(&home).unwrap();
    let server = crate::test_server(home);
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    if accounts {
        for id in ["lent", "spare"] {
            crate::accounts::seed_claude_account(&server, id, &format!("sk-ant-oat-{id}"));
            crate::accounts::seed_claude_usage(&server, id, 0.10, 0.50);
        }
        // The higher priority is taken first while it has room: the chat's first turn runs on `lent`.
        let mut lent = crate::accounts::store::account(&db, "claude", "lent").unwrap().unwrap();
        lent["priority"] = json!(1);
        crate::accounts::store::update(&db, "claude", &lent).unwrap();
    }
    let output = tmp.path().join("bg1.output");
    std::fs::write(&output, "running waiting-window-e2e.mjs\r\n\u{1b}[31mcode: 'ERR_UNSUPPORTED_ESM_URL_SCHEME'\u{1b}[0m\r\n").unwrap();
    let dir = tmp.path().join("cli");
    std::fs::create_dir_all(&dir).unwrap();
    let cli_path = dir.join("fake-claude.py");
    let script = turn.replace("OUT", &output.to_string_lossy());
    crate::test_fakes::write_fake(&cli_path, &fake_cli(&script));

    let sid = uuid::Uuid::new_v4().to_string();
    let (events_tx, events_rx) = broadcast::channel(1024);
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
    let task = tokio::spawn(async move {
        let msg = json!({"type":"message","content":"go","permissionMode":"bypassPermissions","clientMessageId":uuid::Uuid::new_v4().to_string(),"_fromUserSocket":true});
        turn.execute_with_cli(msg, false, &mut inbox, cli).await.expect("the turn runs");
        if host_ended {
            return None;
        }
        assert!(accounts || turn.claude_warm.is_some(), "the CLI is parked after the turn");
        turn.next_idle_command(&mut inbox).await
    });
    Rig { _tmp: tmp, server, preview, task, _commands: cmd_tx, sid, output, events: events_rx }
}

/// The task fails before the turn's last message; the CLI then opens its own turn to answer it.
const RACE: &str = "send({'type': 'system', 'subtype': 'task_started', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'session_id': sid})\n\
send({'type': 'system', 'subtype': 'task_notification', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'status': 'failed', 'output_file': 'OUT', 'summary': 'Background command \"Run the e2e\" failed with exit code 1', 'session_id': sid})\n\
assistant('a-1', 'The e2e runs; I will continue when it finishes.')\n\
result()\n\
time.sleep(0.3)\n\
send({'type': 'stream_event', 'session_id': sid, 'event': {'type': 'message_start'}})";

#[tokio::test]
async fn a_follow_up_the_parked_cli_could_not_answer_reaches_the_chat_from_ppm() {
    let rig = run_turn(RACE).await;
    let next = tokio::time::timeout(std::time::Duration::from_secs(20), rig.task).await.expect("a command came").unwrap().expect("not closed");
    assert_eq!(next["type"], "message", "{next}");
    assert_eq!(next["_systemTurn"], true, "{next}");
    assert_eq!(next["priority"], "later", "{next}");
    let text = next["content"].as_str().unwrap();
    assert!(text.starts_with("[PPM] This message was written by PPM"), "{text}");
    assert!(text.contains("failed, exit code 1 (task bg1"), "{text}");
    assert!(text.contains("code: 'ERR_UNSUPPORTED_ESM_URL_SCHEME'"), "the output tail, ANSI stripped: {text}");
    assert!(text.contains(&format!("Last lines of {}", rig.output.to_string_lossy())), "{text}");
    let p = rig.preview.lock().unwrap();
    assert!(!p.warm, "the CLI that started a turn of its own was closed");
    assert!(p.task_ends.is_empty(), "the ends were handed to the note");
    drop(p);
    let logged = crate::chat::background_wake::recent().into_iter().rev().find(|r| r.session_id == rig.sid);
    // The log entry is written once the note is handed over; it races the command we just read, so wait briefly.
    let logged = match logged {
        Some(l) => l,
        None => {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            crate::chat::background_wake::recent().into_iter().rev().find(|r| r.session_id == rig.sid).expect("the wake is logged")
        }
    };
    assert_eq!(logged.kind, "background");
    assert!(logged.reason.contains("bg1 failed"), "{logged:?}");
}

/// The CLI answers a task that ends after the turn's result itself: PPM keeps reading, sends no note of its own.
#[tokio::test]
async fn a_follow_up_the_cli_answers_itself_needs_no_note() {
    let script = "send({'type': 'system', 'subtype': 'task_started', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'session_id': sid})\n\
assistant('a-1', 'started it')\n\
result()\n\
send({'type': 'system', 'subtype': 'task_notification', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'status': 'completed', 'output_file': 'OUT', 'summary': 'done (exit code 0)', 'session_id': sid})\n\
assistant('a-2', 'it finished')\n\
result()";
    let rig = run_turn(script).await;
    let next = tokio::time::timeout(std::time::Duration::from_secs(3), rig.task).await;
    assert!(next.is_err(), "nothing was sent to the chat: {next:?}");
    assert!(rig.preview.lock().unwrap().task_ends.is_empty(), "the CLI's own answer settled the end");
    assert!(crate::chat::background_wake::recent().iter().all(|r| r.session_id != rig.sid));
}

/// The frames the tabs were sent until `until` holds for them, or twenty seconds passed.
async fn frames_until(events: &mut broadcast::Receiver<Value>, until: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    frames_within(events, 20, until).await
}

/// The frames the tabs were sent until `until` holds for them, or `secs` seconds passed.
async fn frames_within(events: &mut broadcast::Receiver<Value>, secs: u64, until: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(secs);
    while !until(&seen) {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Ok(frame)) => seen.push(frame),
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            _ => break,
        }
    }
    seen
}

/// What a turn shows first from `from` on: a phase, or one of its own blocks (thinking, a tool, text).
fn first_sign_after(frames: &[Value], from: usize) -> Option<&Value> {
    frames[from..].iter().find(|f| {
        matches!(f["type"].as_str(), Some("phase_changed" | "thinking" | "tool_use" | "text")) && f["parentToolUseId"].is_null()
    })
}

/// A turn the CLI opens to answer a background task's end often starts with thinking or a tool, not text. The chat shows
/// it working from its start (`thinking`), as for a queued message, so the tabs draw it as a turn of its own and offer
/// Stop, rather than reading idle until its first word.
#[tokio::test]
async fn a_turn_the_cli_opens_itself_shows_the_chat_working_before_its_first_block() {
    let script = "send({'type': 'system', 'subtype': 'task_started', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'session_id': sid})\n\
assistant('a-1', 'started it')\n\
result()\n\
time.sleep(0.3)\n\
send({'type': 'system', 'subtype': 'task_notification', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'status': 'completed', 'output_file': 'OUT', 'summary': 'done (exit code 0)', 'session_id': sid})\n\
send({'type': 'stream_event', 'session_id': sid, 'parent_tool_use_id': None, 'event': {'type': 'content_block_delta', 'index': 0, 'delta': {'type': 'thinking_delta', 'thinking': 'Reading what it printed'}}})\n\
send({'type': 'assistant', 'session_id': sid, 'parent_tool_use_id': None, 'uuid': 'a-t', 'message': {'role': 'assistant', 'content': [{'type': 'tool_use', 'id': 'toolu_read', 'name': 'Read', 'input': {'file_path': 'OUT'}}]}})\n\
send({'type': 'user', 'session_id': sid, 'parent_tool_use_id': None, 'uuid': 'r-t', 'message': {'role': 'user', 'content': [{'type': 'tool_result', 'tool_use_id': 'toolu_read', 'content': 'done'}]}})\n\
send({'type': 'stream_event', 'session_id': sid, 'parent_tool_use_id': None, 'event': {'type': 'content_block_delta', 'index': 0, 'delta': {'type': 'text_delta', 'text': 'it finished'}}})\n\
assistant('a-2', 'it finished')\n\
result()";
    let mut rig = run_turn(script).await;
    let frames = frames_until(&mut rig.events, |seen| seen.iter().filter(|f| f["type"] == "done").count() >= 2).await;
    let dones: Vec<usize> = frames.iter().enumerate().filter(|(_, f)| f["type"] == "done").map(|(i, _)| i).collect();
    assert_eq!(dones.len(), 2, "both turns ended: {frames:?}");
    let idle = frames[dones[0]..].iter().position(|f| f["type"] == "phase_changed" && f["phase"] == "idle").map(|i| i + dones[0]);
    let idle = idle.unwrap_or_else(|| panic!("the first turn ended idle: {frames:?}"));
    assert!(idle < dones[1], "{frames:?}");
    let first = first_sign_after(&frames, idle + 1).expect("the CLI's own turn showed something");
    assert_eq!((first["type"].as_str(), first["phase"].as_str()), (Some("phase_changed"), Some("thinking")), "the chat works before the turn's first block: {frames:?}");
    let blocks: Vec<&str> = frames[idle + 1..dones[1]]
        .iter()
        .filter(|f| f["parentToolUseId"].is_null())
        .filter_map(|f| f["type"].as_str())
        .filter(|t| matches!(*t, "thinking" | "tool_use" | "text"))
        .collect();
    assert_eq!(blocks.first(), Some(&"thinking"), "the turn opened with thinking, as written: {blocks:?}");
    assert!(blocks.contains(&"tool_use") && blocks.contains(&"text"), "{blocks:?}");
    assert!(
        !frames[idle + 1..dones[1]].iter().any(|f| f["type"] == "phase_changed" && f["phase"] == "idle"),
        "the chat stays working until the turn's end: {frames:?}"
    );
}

/// A prompt the CLI submits itself under the SDK host, bound to a message PPM pushed with no browser message id, opens a
/// turn with no message of anyone's: the chat shows it working from that turn's start too.
#[tokio::test]
async fn a_prompt_turn_with_no_browser_message_shows_the_chat_working_from_its_start() {
    let script = "send({'type': 'system', 'subtype': 'task_started', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'session_id': sid})\n\
assistant('a-1', 'started it')\n\
result()\n\
time.sleep(1.0)\n\
send({'type': 'control_request', 'request_id': 'hook-1', 'request': {'subtype': 'hook_callback', 'callback_id': 'prompt-turn', 'input': {'prompt_id': 'cli-own-prompt-1', 'prompt': 'carry on with the check'}}})\n\
time.sleep(0.3)\n\
send({'type': 'stream_event', 'session_id': sid, 'parent_tool_use_id': None, 'event': {'type': 'content_block_delta', 'index': 0, 'delta': {'type': 'thinking_delta', 'thinking': 'Checking'}}})\n\
send({'type': 'stream_event', 'session_id': sid, 'parent_tool_use_id': None, 'event': {'type': 'content_block_delta', 'index': 0, 'delta': {'type': 'text_delta', 'text': 'checked'}}})";
    let mut rig = run_turn(script).await;
    // A message PPM pushed for this chat with no browser message id: the prompt the CLI submits next binds to it.
    crate::chat::prompt_turn_binder::register(&rig.sid, "carry on with the check", None);
    let frames = frames_until(&mut rig.events, |seen| seen.iter().any(|f| f["type"] == "text" && f["content"] == "checked")).await;
    let started = frames.iter().position(|f| f["type"] == "turn_started" && f["turnId"] == "cli-own-prompt-1");
    let started = started.unwrap_or_else(|| panic!("the prompt opened a turn: {frames:?}"));
    let first = first_sign_after(&frames, started + 1).expect("the turn showed something");
    assert_eq!((first["type"].as_str(), first["phase"].as_str()), (Some("phase_changed"), Some("thinking")), "the chat works from the turn's start: {frames:?}");
}

/// The phases the tabs were told of, in order.
fn phases(frames: &[Value]) -> Vec<&str> {
    frames.iter().filter(|f| f["type"] == "phase_changed").filter_map(|f| f["phase"].as_str()).collect()
}

/// PPM ends the SDK host on purpose while the turn the CLI opened for a task's end is showing: that turn ends there, so
/// the chat reads idle again rather than working with nothing running (a wake, a schedule or a waiting message would
/// otherwise wait on it for good).
#[tokio::test]
async fn a_host_ended_on_purpose_during_the_clis_own_turn_leaves_the_chat_idle() {
    let script = "send({'type': 'system', 'subtype': 'task_started', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'session_id': sid})\n\
assistant('a-1', 'started it')\n\
result()\n\
time.sleep(0.3)\n\
send({'type': 'system', 'subtype': 'task_notification', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'status': 'completed', 'output_file': 'OUT', 'summary': 'done (exit code 0)', 'session_id': sid})\n\
send({'type': 'stream_event', 'session_id': sid, 'parent_tool_use_id': None, 'event': {'type': 'content_block_delta', 'index': 0, 'delta': {'type': 'thinking_delta', 'thinking': 'Reading what it printed'}}})\n\
time.sleep(0.5)\n\
sys.exit(0)";
    let mut rig = run_turn_with(script, true).await;
    tokio::time::timeout(std::time::Duration::from_secs(20), &mut rig.task).await.expect("the turn ended").expect("no panic");
    let mut frames = Vec::new();
    while let Ok(frame) = rig.events.try_recv() {
        frames.push(frame);
    }
    let thinking = frames.iter().position(|f| f["type"] == "thinking").unwrap_or_else(|| panic!("the CLI's own turn showed: {frames:?}"));
    assert!(phases(&frames[..thinking]).last() == Some(&"thinking"), "the chat worked while it showed: {frames:?}");
    let last = frames.iter().rev().find(|f| f["type"] == "phase_changed").expect("a phase");
    assert_eq!(last["phase"], "idle", "the chat reads idle once the host is gone: {frames:?}");
    assert!(frames[thinking..].iter().any(|f| f["type"] == "done"), "the cut turn ended for the tabs: {frames:?}");
}

/// A task's end the CLI never opens a turn for leaves the chat idle: the chat shows working only once the CLI's own
/// turn shows its first block.
#[tokio::test]
async fn a_task_end_the_cli_never_answers_leaves_the_chat_idle() {
    let script = "send({'type': 'system', 'subtype': 'task_started', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'session_id': sid})\n\
assistant('a-1', 'started it')\n\
result()\n\
time.sleep(0.3)\n\
send({'type': 'system', 'subtype': 'task_notification', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'status': 'completed', 'output_file': 'OUT', 'summary': 'done (exit code 0)', 'session_id': sid})";
    let mut rig = run_turn(script).await;
    let mut frames = frames_until(&mut rig.events, |seen| seen.iter().any(|f| f["type"] == "subagent_status")).await;
    // What comes in the three seconds after the task's end, with no turn opened for it.
    frames.extend(frames_within(&mut rig.events, 3, |_| false).await);
    let done = frames.iter().position(|f| f["type"] == "done").unwrap_or_else(|| panic!("the first turn ended: {frames:?}"));
    assert!(frames.iter().any(|f| f["type"] == "subagent_status"), "the task's end was heard: {frames:?}");
    assert_eq!(phases(&frames[done..]), vec!["idle"], "the chat stays idle: {frames:?}");
}

/// A task that ends after the turn's result while the chat still reads its CLI (a task runs): the notification is
/// heard in the turn loop, where the CLI is about to answer it in a turn of its own, on the account it is signed in to.
/// (The same stop runs for a parked CLI whose own turn opens with `init`.)
const LATE_END: &str = "send({'type': 'system', 'subtype': 'task_started', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'session_id': sid})\n\
assistant('a-1', 'started it')\n\
result()\n\
time.sleep(3.0)\n\
send({'type': 'system', 'subtype': 'task_notification', 'task_id': 'bg1', 'tool_use_id': 'toolu_bg', 'status': 'completed', 'output_file': 'OUT', 'summary': 'done (exit code 0)', 'session_id': sid})\n\
send({'type': 'system', 'subtype': 'init', 'session_id': sid, 'mcp_servers': []})";

/// `lent` crosses the weekly cap its lender set (96% used of 95%) while the task still runs.
fn cap_lent(rig: &Rig) {
    crate::accounts::seed_claude_usage(&rig.server, "lent", 0.10, 0.96);
    let db = crate::storage::open_known(&rig.server.home, Some(rig.server.db_id)).unwrap();
    let mut a = crate::accounts::store::account(&db, "claude", "lent").unwrap().unwrap();
    a["usageCaps"] = json!({"weekly": 95});
    crate::accounts::store::update(&db, "claude", &a).unwrap();
}

fn count(rig: &Rig, sql: &str) -> i64 {
    let db = crate::storage::open_known(&rig.server.home, Some(rig.server.db_id)).unwrap();
    db.query_row(sql, [&rig.sid], |r| r.get(0)).unwrap()
}

/// ppm/481: the CLI's follow-up for a finished task would run on an account now at its usage cap. Another account can take
/// it, so PPM closes that CLI before it spends and tells the chat what ended in a turn of its own: no error, no stop, no card.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_followup_on_an_account_at_its_cap_goes_on_with_another_account() {
    let mut rig = start_rig(LATE_END, false, true).await;
    let seen = frames_until(&mut rig.events, |seen| seen.iter().any(|f| f["type"] == "done")).await;
    assert!(seen.iter().any(|f| f["type"] == "done"), "the first turn ended: {seen:?}");
    cap_lent(&rig);
    let task = std::mem::replace(&mut rig.task, tokio::spawn(async { None }));
    let next = tokio::time::timeout(std::time::Duration::from_secs(30), task).await.expect("a command came").unwrap().expect("not closed");
    assert_eq!(next["type"], "message", "{next}");
    assert_eq!(next["_systemTurn"], true, "{next}");
    let text = next["content"].as_str().unwrap();
    assert!(text.contains("the account your CLI ran on (lent) reached its usage cap"), "the note names the account: {text}");
    assert!(text.contains("this turn runs on another account"), "{text}");
    assert!(text.contains("(task bg1"), "the chat is told what ended: {text}");
    assert_eq!(count(&rig, "SELECT count(*) FROM chat_turn_stops WHERE id=?1"), 0, "no stop is kept");
    assert_eq!(count(&rig, "SELECT count(*) FROM assistant_cards WHERE session_id=?1 AND status='open'"), 0, "no card");
    assert!(!rig.preview.lock().unwrap().warm, "the CLI on the capped account is closed");
    // That note opens a turn that picks its account as any new turn does: not the one at its cap.
    let (account, _) = crate::accounts::session_login_for(rig.server.clone(), rig.sid.clone(), "claude", None).await.unwrap().expect("an account");
    assert_eq!(account, "spare");
    let mut rest = Vec::new();
    while let Ok(frame) = rig.events.try_recv() {
        rest.push(frame);
    }
    assert!(!rest.iter().any(|f| f["resultSubtype"] == "error_accounts_capped" || f["type"] == "error"), "no error is shown: {rest:?}");
}

/// ppm/481: with the chat's hourly budget of notes spent, PPM cannot tell the chat what ended on another account, so the
/// turn is stopped with its card as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_followup_on_an_account_at_its_cap_stops_when_the_chat_cannot_be_told() {
    let mut rig = start_rig(LATE_END, false, true).await;
    let seen = frames_until(&mut rig.events, |seen| seen.iter().any(|f| f["type"] == "done")).await;
    assert!(seen.iter().any(|f| f["type"] == "done"), "the first turn ended: {seen:?}");
    let now = jiff::Timestamp::now().as_millisecond();
    for _ in 0..crate::chat::background_wake::MAX_BACKGROUND_WAKES_PER_HOUR {
        crate::chat::background_wake::record(crate::chat::background_wake::WakeRecord { at: now, session_id: rig.sid.clone(), kind: "background", reason: "earlier".into(), outcome: "delivered".into() });
    }
    cap_lent(&rig);
    let mut stops = 0;
    for _ in 0..200 {
        stops = count(&rig, "SELECT count(*) FROM chat_turn_stops WHERE id=?1");
        if stops > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(stops, 1, "the turn was stopped with a stop the chat keeps");
    let stop: String = {
        let db = crate::storage::open_known(&rig.server.home, Some(rig.server.db_id)).unwrap();
        db.query_row("SELECT stop FROM chat_turn_stops WHERE id=?1", [&rig.sid], |r| r.get(0)).unwrap()
    };
    assert!(stop.contains("error_accounts_capped"), "{stop}");
}

/// The only other account is drained (its 5-hour window is used up): a turn moved there would fail, so this one is stopped
/// with its card as when every account is at its cap, and no note is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_followup_on_an_account_at_its_cap_stops_when_the_other_account_is_drained() {
    let mut rig = start_rig(LATE_END, false, true).await;
    let seen = frames_until(&mut rig.events, |seen| seen.iter().any(|f| f["type"] == "done")).await;
    assert!(seen.iter().any(|f| f["type"] == "done"), "the first turn ended: {seen:?}");
    crate::accounts::seed_claude_usage(&rig.server, "spare", 1.0, 0.50);
    cap_lent(&rig);
    let mut stops = 0;
    for _ in 0..200 {
        stops = count(&rig, "SELECT count(*) FROM chat_turn_stops WHERE id=?1");
        if stops > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(stops, 1, "the turn was stopped with a stop the chat keeps");
    let mut rest = Vec::new();
    while let Ok(frame) = rig.events.try_recv() {
        rest.push(frame);
    }
    assert!(rest.iter().any(|f| f["resultSubtype"] == "error_accounts_capped"), "{rest:?}");
    let said = rest.iter().find(|f| f["type"] == "error").and_then(|f| f["message"].as_str()).expect("the stop is said");
    assert!(said.ends_with("Send a message, or press Continue, to go on. It uses another account if one has room."), "{said}");
}
