//! A chat's permission mode changing while its provider runs, a turn in progress included: a Claude CLI switched with
//! `set_permission_mode` whose hooks read the mode per call, the fallback restart when it refuses, the chats whose policy
//! fixes their mode, and a Codex turn's pending mode (`pending_live_mode`) moving only once the turn that keeps the old
//! policy is over. The Claude cases run the real actor against a scripted CLI.

use super::*;
use crate::chat::live_mode::{LiveSwitch, TakesEffect};

/// The fake CLI: after the handshake and the prompt, each step asks PreToolUse through its `callback` (`approve-write`
/// unless named) and waits for the answer. While it waits it answers PPM's own control requests the way the CLI does: the
/// mode switch succeeds, or fails when `refuse` is set. Every control request is appended to `controls.jsonl`, every answer
/// to `answers.jsonl`.
const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
cfg = json.load(open(os.path.join(here, "cfg.json")))
controls = open(os.path.join(here, "controls.jsonl"), "a")
out = open(os.path.join(here, "answers.jsonl"), "a")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    return json.loads(line) if line else None

init = recv()
json.dump(init, open(os.path.join(here, "init.json"), "w"))
send({"type": "control_response", "response": {"subtype": "success", "request_id": init["request_id"], "response": {}}})
user = recv()
sid = user["session_id"]
for step in cfg["steps"]:
    send({"type": "control_request", "request_id": step["id"], "request": {
        "subtype": "hook_callback", "callback_id": step.get("callback", "approve-write"),
        "input": {"hook_event_name": "PreToolUse", "tool_name": step["tool"], "tool_input": step["input"]}}})
    while True:
        frame = recv()
        if frame is None:
            sys.exit(0)
        if frame.get("type") == "control_request":
            controls.write(json.dumps(frame["request"]) + "\n")
            controls.flush()
            if cfg.get("refuse"):
                send({"type": "control_response", "response": {"subtype": "error", "request_id": frame["request_id"], "error": "refused"}})
            else:
                send({"type": "control_response", "response": {"subtype": "success", "request_id": frame["request_id"], "response": {}}})
            continue
        out.write(json.dumps(frame["response"]) + "\n")
        out.flush()
        break
send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "ok"})
"#;

/// How the chat stands when the mode changes.
#[derive(Clone, Copy)]
struct Opts {
    /// The chat already ran a turn (a kept CLI), which a restart needs.
    warm: bool,
    /// An extension binds the chat with a tool policy after its turn started, so the turn runs the ordinary path and the
    /// switch is what decides.
    bind_extension: bool,
}
const WARM: Opts = Opts { warm: true, bind_extension: false };
const COLD: Opts = Opts { warm: false, bind_extension: false };

/// Which door puts the new mode in force.
#[derive(Clone, Copy)]
enum Door {
    /// `applyChatPermissionMode`: `ppm chat mode`, `session_set_mode`.
    Apply,
    /// The mode picker, and a person's message carrying another mode.
    Pick,
}

struct Outcome {
    /// What `apply_permission_mode` answered (the `Apply` door).
    applied: Option<AppliedMode>,
    /// What the picker door answered.
    picked: Option<LiveSwitch>,
    cards: Vec<Value>,
    /// The CLI's answers by request id: `allow`, `deny` or `{}` (no decision).
    answers: HashMap<String, Value>,
    /// The control requests PPM sent the CLI.
    controls: Vec<Value>,
    live_mode: Option<String>,
    pending_live_mode: Option<String>,
    cli_mode: Option<&'static str>,
    bypass_flag: bool,
    restart_pending: bool,
    restart_why: Option<String>,
}

fn setup() -> (tempfile::TempDir, Server, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    let home = tmp.path().join("ppm-home");
    std::fs::create_dir_all(&home).unwrap();
    let server = crate::test_server(home);
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    (tmp, server, proj)
}

fn handle_for(server: &Server, proj: &std::path::Path, provider: Provider, sid: &str, phase: &str, mode: &str) -> Handle {
    Handle {
        server: server.weak.clone(),
        project: "demo".into(),
        project_path: proj.to_path_buf(),
        provider,
        wakes: mpsc::channel(1).0,
        cards: Arc::default(),
        tab_results: broadcast::channel(4).0,
        preview: Arc::default(),
        commands: mpsc::channel(8).0,
        events: broadcast::channel(16).0,
        state: Arc::new(Mutex::new(json!({"sessionId": sid, "phase": phase, "pendingApproval": null, "permissionMode": mode}))),
        deleted: Arc::default(),
        delete_scope: server.chats.begin_scope(),
        deleted_signal: tokio::sync::watch::channel(false).0,
        acks: Default::default(),
        ack_timeout: std::time::Duration::from_secs(10),
    }
}

async fn add_chat(server: &Server, sid: &str) {
    let id = sid.to_owned();
    api::db(server.clone(), move |db| {
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Chat','2026-12-10T00:00:00.000Z')", [&id])?;
        Ok(())
    })
    .await
    .unwrap();
}

/// Runs one Claude turn of `steps` in `mode`. When its first card is open, the chat's mode is changed to `to` through `door`,
/// and then every card is approved.
async fn run_with_switch(server: &Server, proj: &std::path::Path, dir: &std::path::Path, sid: &str, mode: &str, to: &str, door: Door, cfg: Value, opts: Opts) -> Outcome {
    std::fs::create_dir_all(dir).unwrap();
    let cli_path = dir.join("fake-claude.py");
    crate::test_fakes::write_fake(&cli_path, &FAKE_CLI);
    std::fs::write(dir.join("cfg.json"), cfg.to_string()).unwrap();
    add_chat(server, sid).await;

    let (events_tx, mut events_rx) = broadcast::channel(256);
    let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"idle","pendingApproval":null})));
    let cards: Arc<Mutex<Cards>> = Default::default();
    let preview: Arc<Mutex<Preview>> = Default::default();
    let (cmd_tx, cmd_rx) = mpsc::channel(16);
    let (wakes_tx, wakes_rx) = mpsc::channel(4);
    let (deleted_tx, deleted_rx) = tokio::sync::watch::channel(false);
    let delete_scope = server.chats.begin_scope();
    let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (cards_watch, state_watch) = (cards.clone(), state.clone());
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
        cwd: proj.to_path_buf(),
        events: events_tx.clone(),
        state: state.clone(),
        deleted: deleted.clone(),
        delete_scope: delete_scope.clone(),
        started: false,
        queue: Default::default(),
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
    let handle = Handle {
        server: server.weak.clone(),
        project_path: proj.to_path_buf(),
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
    };
    server.chats.0.lock().unwrap().insert(format!("demo/{sid}"), handle.clone());
    let mut inbox = CommandInbox::new(cmd_rx, wakes_rx, deleted_rx, turn.acks.clone());
    inbox.requests = Some(preview.clone());
    let cli = cli_path.as_os_str().to_os_string();
    let mode_owned = mode.to_owned();
    let exec = tokio::spawn(async move {
        let msg = json!({"type":"message","content":"go","permissionMode":mode_owned,"clientMessageId":uuid::Uuid::new_v4().to_string(),"_fromUserSocket":true});
        turn.execute_with_cli(msg, false, &mut inbox, cli).await
    });
    let (mut seen, mut applied, mut picked) = (Vec::new(), None, None);
    // Read right after the switch: the turn's own end consumes a restart that was waiting for it.
    let (mut restart_pending, mut restart_why) = (false, None::<String>);
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(20), events_rx.recv()).await.expect("event timeout").expect("event recv");
        match ev["type"].as_str() {
            Some("approval_request") => {
                let req_id = ev["requestId"].as_str().unwrap().to_owned();
                if seen.is_empty() {
                    // The mode changes while this first call's card is open, between the CLI's first and second call.
                    if opts.warm {
                        preview.lock().unwrap().warm = true;
                    }
                    if opts.bind_extension {
                        let id = sid.to_owned();
                        api::db(server.clone(), move |db| {
                            db.execute(
                                "INSERT INTO extension_sessions(id,owner,bindable,binding,closed) VALUES(?1,'ext',1,?2,0)",
                                rusqlite::params![id, json!({"toolPolicy": {"allow": []}}).to_string()],
                            )?;
                            Ok(())
                        })
                        .await
                        .unwrap();
                    }
                    match door {
                        Door::Apply => applied = Some(server.chats.apply_permission_mode(server, sid, to).await.expect("apply")),
                        Door::Pick => picked = server.chats.pick_mode(server, &handle, sid, to, true, None).await,
                    }
                    {
                        let p = preview.lock().unwrap();
                        restart_pending = p.binding_restart_pending;
                        restart_why = p.restart_why.clone();
                    }
                }
                seen.push(ev);
                let ClaimOutcome::Claimed { token, .. } = cards_watch.lock().unwrap().claim(&state_watch.lock().unwrap(), &req_id) else {
                    panic!("expected a claimable card for {req_id}");
                };
                cmd_tx
                    .send(json!({"type":"approval_response","requestId":req_id,"_claimToken":token,"approved":true,"_fromUserSocket":true,"_answerBy":"ws"}))
                    .await
                    .unwrap();
            }
            Some("done") => break,
            _ => {}
        }
    }
    exec.await.unwrap().expect("execute_with_cli");
    let lines: Vec<Value> = std::fs::read_to_string(dir.join("answers.jsonl")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let answers = lines
        .iter()
        .map(|v| {
            let decision = v["response"]["hookSpecificOutput"]["permissionDecision"].clone();
            (v["request_id"].as_str().unwrap().to_owned(), if decision.is_null() { json!({}) } else { decision })
        })
        .collect();
    let controls = std::fs::read_to_string(dir.join("controls.jsonl")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let p = preview.lock().unwrap();
    Outcome {
        applied,
        picked,
        cards: seen,
        answers,
        controls,
        live_mode: p.live_mode.clone(),
        pending_live_mode: p.pending_live_mode.clone(),
        cli_mode: p.cli_mode,
        bypass_flag: p.cli_bypass.load(std::sync::atomic::Ordering::SeqCst),
        restart_pending,
        restart_why,
    }
}

/// Raised to Bypass while the first call's card is open: the CLI takes the switch, its hooks read the new mode on the next
/// call (which runs with no card), the chat's `liveMode` follows, and nothing is restarted.
#[tokio::test]
async fn a_mode_raised_while_a_card_is_open_decides_the_next_call_and_restarts_nothing() {
    let (tmp, server, proj) = setup();
    let steps = json!([
        {"id":"c-1","tool":"Bash","input":{"command":"make build"}},
        {"id":"c-2","tool":"Bash","input":{"command":"make test"}},
    ]);
    let sid = uuid::Uuid::new_v4().to_string();
    let run = run_with_switch(&server, &proj, &tmp.path().join("raise"), &sid, "default", "bypassPermissions", Door::Apply, json!({"steps": steps}), WARM).await;
    let applied = run.applied.expect("applied");
    assert_eq!((applied.restart, applied.live, applied.waiting_for_agent), ("none", Some(TakesEffect::NextToolCall), false));
    assert_eq!(run.controls, vec![json!({"subtype":"set_permission_mode","mode":"bypassPermissions"})]);
    let ids: Vec<&str> = run.cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
    assert_eq!(ids, vec!["c-1"], "Ask carded the first call; in Bypass the second asks nothing");
    assert_eq!(run.answers["c-1"], json!("allow"));
    assert_eq!(run.answers["c-2"], json!("allow"), "the permission hook explicitly honors the live Bypass mode");
    assert_eq!(run.live_mode.as_deref(), Some("bypassPermissions"));
    assert_eq!((run.cli_mode, run.bypass_flag), (Some("bypassPermissions"), true), "what the hooks and the shell capture read");
    assert_eq!(run.pending_live_mode, None, "a Claude CLI takes the mode at once: nothing waits");
    assert!(!run.restart_pending, "a live switch restarts nothing");
}

/// The other direction: a chat in Bypass lowered to Ask while a hard-limit card is open asks about the very next command,
/// which Bypass would have run without a word.
#[tokio::test]
async fn a_mode_lowered_while_a_card_is_open_makes_the_next_call_ask() {
    let (tmp, server, proj) = setup();
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    crate::smart_approval::hard_limits_in_bypass::set_hard_limits_in_bypass(&db, true).unwrap();
    let steps = json!([
        {"id":"d-1","callback":"hard-limit","tool":"Bash","input":{"command":"rm -rf /"}},
        {"id":"d-2","tool":"Bash","input":{"command":"make build"}},
    ]);
    let sid = uuid::Uuid::new_v4().to_string();
    let run = run_with_switch(&server, &proj, &tmp.path().join("lower"), &sid, "bypassPermissions", "default", Door::Apply, json!({"steps": steps}), WARM).await;
    let applied = run.applied.expect("applied");
    assert_eq!((applied.restart, applied.live), ("none", Some(TakesEffect::NextToolCall)));
    assert_eq!(run.controls, vec![json!({"subtype":"set_permission_mode","mode":"default"})]);
    let ids: Vec<&str> = run.cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
    assert_eq!(ids, vec!["d-1", "d-2"], "the second call asks: the CLI is in Ask now");
    assert_eq!((run.cli_mode, run.bypass_flag), (Some("default"), false));
    assert_eq!(run.live_mode.as_deref(), Some("default"));
}

/// A CLI that refuses the switch keeps the mode it has, so the chat falls back to restarting it at its first idle moment;
/// the running turn finishes in the old mode and nothing acts on a mode the CLI is not in.
#[tokio::test]
async fn a_refusal_falls_back_to_a_restart_at_the_first_idle_moment_and_the_hooks_keep_the_old_mode() {
    let (tmp, server, proj) = setup();
    let steps = json!([
        {"id":"f-1","tool":"Bash","input":{"command":"make build"}},
        {"id":"f-2","tool":"Bash","input":{"command":"make test"}},
    ]);
    let sid = uuid::Uuid::new_v4().to_string();
    let run = run_with_switch(&server, &proj, &tmp.path().join("refuse"), &sid, "default", "bypassPermissions", Door::Apply, json!({"steps": steps, "refuse": true}), WARM).await;
    let applied = run.applied.expect("applied");
    assert_eq!((applied.restart, applied.live), ("after-turn", None));
    assert_eq!(run.controls.len(), 1, "the switch was asked for once");
    let ids: Vec<&str> = run.cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
    assert_eq!(ids, vec!["f-1", "f-2"], "the CLI is still in Ask, so the second call asks too");
    assert_eq!(run.cli_mode, Some("default"), "recorded only once the CLI took it");
    assert_eq!(run.live_mode.as_deref(), Some("default"));
}

/// The mode picker and a person's message fall back the same way when the CLI refuses: a restart at the first idle moment.
#[tokio::test]
async fn the_picker_falls_back_to_a_restart_when_the_cli_refuses() {
    let (tmp, server, proj) = setup();
    let steps = json!([{"id":"p-1","tool":"Bash","input":{"command":"make build"}}]);
    let sid = uuid::Uuid::new_v4().to_string();
    let run = run_with_switch(&server, &proj, &tmp.path().join("pick-refuse"), &sid, "default", "bypassPermissions", Door::Pick, json!({"steps": steps, "refuse": true}), WARM).await;
    assert!(matches!(run.picked, Some(LiveSwitch::Refused(_))), "{:?}", run.picked);
    assert!(run.restart_pending, "the subprocess is restarted at its first idle moment");
    assert_eq!(run.restart_why.as_deref(), Some("permission_mode"));
}

/// The picker switches a running CLI the same way, and needs no card.
#[tokio::test]
async fn the_picker_switches_a_running_cli() {
    let (tmp, server, proj) = setup();
    let steps = json!([
        {"id":"k-1","tool":"Bash","input":{"command":"make build"}},
        {"id":"k-2","tool":"Bash","input":{"command":"make test"}},
    ]);
    let sid = uuid::Uuid::new_v4().to_string();
    let run = run_with_switch(&server, &proj, &tmp.path().join("pick"), &sid, "default", "bypassPermissions", Door::Pick, json!({"steps": steps}), COLD).await;
    assert_eq!(run.picked, Some(LiveSwitch::now()));
    assert_eq!(run.answers["k-2"], json!("allow"));
    assert_eq!(run.controls, vec![json!({"subtype":"set_permission_mode","mode":"bypassPermissions"})]);
}

/// A chat an extension bound with a tool policy never switches: its policy decides, and the CLI is not asked.
#[tokio::test]
async fn an_extension_bound_chat_is_never_switched() {
    let (tmp, server, proj) = setup();
    let steps = json!([
        {"id":"b-1","tool":"Bash","input":{"command":"make build"}},
        {"id":"b-2","tool":"Bash","input":{"command":"make test"}},
    ]);
    let sid = uuid::Uuid::new_v4().to_string();
    let opts = Opts { warm: true, bind_extension: true };
    let run = run_with_switch(&server, &proj, &tmp.path().join("bound"), &sid, "default", "bypassPermissions", Door::Apply, json!({"steps": steps}), opts).await;
    assert!(run.controls.is_empty(), "the CLI was never asked to switch: {:?}", run.controls);
    assert_eq!(run.cli_mode, Some("default"), "the hooks go on reading the mode the CLI is in");
    let applied = run.applied.expect("applied");
    assert_eq!((applied.live, applied.restart), (None, "after-turn"), "the policy decides; the mode applies when the CLI restarts");
    let ids: Vec<&str> = run.cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
    assert_eq!(ids, vec!["b-1", "b-2"], "the second call still asks");
}

/// The PPM Assistant's chat is under its own policy: its mode is never switched, whatever the CLI could do.
#[tokio::test]
async fn a_ppm_assistant_chat_is_never_switched() {
    let (_tmp, server, proj) = setup();
    let mut handle = handle_for(&server, &proj, Provider::Claude, "assistant-chat", "idle", "default");
    handle.project = "__assistant__".into();
    assert_eq!(server.chats.follow_mode_live(&server, &handle, "assistant-chat", "bypassPermissions").await, None);
}

/// A Codex chat that runs no turn has no app-server: the mode is stored, and the next turn starts in it. Nothing restarts.
#[tokio::test]
async fn an_idle_codex_chat_takes_the_mode_for_its_next_turn() {
    let (_tmp, server, proj) = setup();
    let sid = uuid::Uuid::new_v4().to_string();
    add_chat(&server, &sid).await;
    let handle = handle_for(&server, &proj, Provider::Codex, &sid, "idle", "acceptEdits");
    {
        let mut p = handle.preview.lock().unwrap();
        p.warm = true;
        p.live_mode = Some("acceptEdits".into());
    }
    server.chats.0.lock().unwrap().insert(format!("demo/{sid}"), handle.clone());
    let applied = server.chats.apply_permission_mode(&server, &sid, "plan").await.unwrap();
    assert_eq!((applied.restart, applied.live, applied.waiting_for_agent), ("none", Some(TakesEffect::NextTurn), false));
    assert_eq!(handle.preview.lock().unwrap().live_mode.as_deref(), Some("plan"));
    assert_eq!(handle.state.lock().unwrap()["permissionMode"], json!("plan"));
    assert!(!handle.preview.lock().unwrap().binding_restart_pending, "an app-server opened per turn has nothing to restart");
}

/// Answers the mode requests of a running Codex turn: `reply` for each, and counts them.
fn stand_in_codex_turn(handle: &Handle, replies: Vec<LiveSwitch>) -> Arc<Mutex<Vec<String>>> {
    let (tx, mut rx) = mpsc::unbounded_channel::<crate::chat::live_mode::CodexModeRequest>();
    handle.preview.lock().unwrap().codex_mode = Some(tx);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    tokio::spawn(async move {
        let mut replies = replies.into_iter();
        while let Some(request) = rx.recv().await {
            seen.lock().unwrap().push(request.mode.clone());
            let _ = request.reply.send(replies.next().unwrap_or(LiveSwitch::Refused("no more replies".into())));
        }
    });
    asked
}

fn safe_point(waiting_for_agent: bool) -> LiveSwitch {
    LiveSwitch::Taken { takes_effect: TakesEffect::SafePoint, waiting_for_agent }
}

/// While a Codex turn keeps its old policy the chat's `liveMode` stays the old mode; the mode it waits for is the pending one,
/// and only the turn's end puts it in force.
#[tokio::test]
async fn a_codex_stop_keeps_the_live_mode_until_the_turn_that_keeps_the_old_policy_is_over() {
    let (_tmp, server, proj) = setup();
    let sid = uuid::Uuid::new_v4().to_string();
    add_chat(&server, &sid).await;
    let handle = handle_for(&server, &proj, Provider::Codex, &sid, "thinking", "acceptEdits");
    handle.preview.lock().unwrap().live_mode = Some("acceptEdits".into());
    server.chats.0.lock().unwrap().insert(format!("demo/{sid}"), handle.clone());
    let asked = stand_in_codex_turn(&handle, vec![safe_point(false)]);
    let applied = server.chats.apply_permission_mode(&server, &sid, "bypassPermissions").await.unwrap();
    assert_eq!((applied.restart, applied.live, applied.waiting_for_agent), ("none", Some(TakesEffect::SafePoint), false));
    assert_eq!(*asked.lock().unwrap(), vec!["bypassPermissions".to_owned()]);
    {
        let p = handle.preview.lock().unwrap();
        assert_eq!(p.live_mode.as_deref(), Some("acceptEdits"), "the running turn still runs under the old policy");
        assert_eq!(p.pending_live_mode.as_deref(), Some("bypassPermissions"));
    }
    // The turn ends (stopped for the mode, or by itself): the old policy is gone.
    handle.preview.lock().unwrap().mode_applied();
    let p = handle.preview.lock().unwrap();
    assert_eq!((p.live_mode.as_deref(), p.pending_live_mode.as_deref()), (Some("bypassPermissions"), None));
}

/// While a spawned agent runs no safe point comes: the caller is told to wait for the agent, and the live mode still holds.
#[tokio::test]
async fn a_codex_chat_running_an_agent_reports_that_the_mode_waits_for_the_agent() {
    let (_tmp, server, proj) = setup();
    let sid = uuid::Uuid::new_v4().to_string();
    add_chat(&server, &sid).await;
    let handle = handle_for(&server, &proj, Provider::Codex, &sid, "thinking", "acceptEdits");
    handle.preview.lock().unwrap().live_mode = Some("acceptEdits".into());
    server.chats.0.lock().unwrap().insert(format!("demo/{sid}"), handle.clone());
    stand_in_codex_turn(&handle, vec![safe_point(true)]);
    let applied = server.chats.apply_permission_mode(&server, &sid, "bypassPermissions").await.unwrap();
    assert_eq!((applied.live, applied.waiting_for_agent), (Some(TakesEffect::SafePoint), true));
    assert_eq!(crate::chat::live_mode::takes_effect_label(applied.restart, applied.live, applied.waiting_for_agent), "after_agent");
    assert_eq!(handle.preview.lock().unwrap().live_mode.as_deref(), Some("acceptEdits"));
}

/// A later change is compared with the mode the chat waits for, not with the live one: changing back reaches the provider
/// (which cancels the stop or stops in the latest mode), and asking again for the pending mode asks nothing.
#[tokio::test]
async fn a_later_change_is_compared_with_the_pending_mode_not_the_live_one() {
    let (_tmp, server, proj) = setup();
    let sid = uuid::Uuid::new_v4().to_string();
    add_chat(&server, &sid).await;
    let handle = handle_for(&server, &proj, Provider::Codex, &sid, "thinking", "acceptEdits");
    handle.preview.lock().unwrap().live_mode = Some("acceptEdits".into());
    server.chats.0.lock().unwrap().insert(format!("demo/{sid}"), handle.clone());
    // Up to Bypass (stop pending), then back to Smart before the stop was sent (the provider cancels it), then down to Plan.
    let asked = stand_in_codex_turn(&handle, vec![safe_point(false), LiveSwitch::now(), safe_point(false)]);
    server.chats.apply_permission_mode(&server, &sid, "bypassPermissions").await.unwrap();
    assert_eq!(handle.preview.lock().unwrap().pending_live_mode.as_deref(), Some("bypassPermissions"));
    // The same mode again: the chat already waits for it, nothing reaches the provider.
    server.chats.apply_permission_mode(&server, &sid, "bypassPermissions").await.unwrap();
    assert_eq!(asked.lock().unwrap().len(), 1);
    // Smart is the live mode, but the chat waits for Bypass, so "back to Smart" is a change the provider must hear.
    let back = server.chats.apply_permission_mode(&server, &sid, "acceptEdits").await.unwrap();
    assert_eq!(back.live, Some(TakesEffect::NextToolCall), "the provider cancelled the stop: the turn already runs in it");
    {
        let p = handle.preview.lock().unwrap();
        assert_eq!((p.live_mode.as_deref(), p.pending_live_mode.as_deref()), (Some("acceptEdits"), None));
    }
    let down = server.chats.apply_permission_mode(&server, &sid, "plan").await.unwrap();
    assert_eq!(down.live, Some(TakesEffect::SafePoint));
    assert_eq!(*asked.lock().unwrap(), vec!["bypassPermissions".to_owned(), "acceptEdits".to_owned(), "plan".to_owned()]);
    handle.preview.lock().unwrap().mode_applied();
    assert_eq!(handle.preview.lock().unwrap().live_mode.as_deref(), Some("plan"), "up then down in one turn ends in the lower mode");
}

/// A Codex turn that cannot answer (it ended meanwhile) refuses, and the chat restarts it at its first idle moment instead.
#[tokio::test]
async fn a_codex_turn_that_has_ended_refuses_and_the_chat_falls_back_to_a_restart() {
    let (_tmp, server, proj) = setup();
    let sid = uuid::Uuid::new_v4().to_string();
    add_chat(&server, &sid).await;
    let handle = handle_for(&server, &proj, Provider::Codex, &sid, "thinking", "acceptEdits");
    {
        let mut p = handle.preview.lock().unwrap();
        p.live_mode = Some("acceptEdits".into());
        p.warm = true;
        // The turn's loop is gone: its end of the channel is dropped.
        let (tx, rx) = mpsc::unbounded_channel::<crate::chat::live_mode::CodexModeRequest>();
        drop(rx);
        p.codex_mode = Some(tx);
    }
    server.chats.0.lock().unwrap().insert(format!("demo/{sid}"), handle.clone());
    let applied = server.chats.apply_permission_mode(&server, &sid, "bypassPermissions").await.unwrap();
    assert_eq!((applied.live, applied.restart), (None, "after-turn"));
}

/// The picker tells the chat's other tabs, never its own (TS b39b1f736): the frame names the picking socket, which drops it.
/// A message carrying a mode tells none (the tab that sent it chose it).
#[tokio::test]
async fn the_picker_tells_the_chats_other_tabs_and_a_message_tells_none() {
    let (_tmp, server, proj) = setup();
    let sid = uuid::Uuid::new_v4().to_string();
    add_chat(&server, &sid).await;
    let handle = handle_for(&server, &proj, Provider::Codex, &sid, "idle", "acceptEdits");
    let mut seen = handle.events.subscribe();
    server.chats.pick_mode(&server, &handle, &sid, "plan", true, Some(7)).await;
    let told = seen.try_recv().expect("permission_mode_changed");
    assert_eq!((told["type"].clone(), told["mode"].clone(), told["_exceptSocket"].clone()), (json!("permission_mode_changed"), json!("plan"), json!(7)));
    server.chats.pick_mode(&server, &handle, &sid, "default", false, None).await;
    assert!(seen.try_recv().is_err(), "a message's own mode is told to no tab");
    assert_eq!(handle.state.lock().unwrap()["permissionMode"], json!("default"));
}

/// ppm/295: a lowering holds from the moment it is picked, before the running CLI answers and after it refuses; a raise
/// holds only once the CLI took it. The shell capture's Bypass flag follows the mode calls are decided in.
#[test]
fn a_lowering_is_decided_at_once_and_a_raise_once_the_cli_took_it() {
    use std::sync::atomic::Ordering::SeqCst;
    let mut p = Preview::default();
    p.cli_started("bypassPermissions");
    assert_eq!(p.judged_mode("bypassPermissions"), "bypassPermissions");
    assert!(p.cli_bypass.load(SeqCst));
    for lower in ["acceptEdits", "default", "plan"] {
        p.want_mode(lower);
        assert_eq!(p.judged_mode("bypassPermissions"), lower, "picked, not yet taken (or refused)");
        assert_eq!(p.cli_mode, Some("bypassPermissions"), "what the CLI said it is in is not rewritten");
        assert!(!p.cli_bypass.load(SeqCst));
    }
    // The CLI takes it: nothing waits any more.
    p.set_cli_mode("plan");
    assert_eq!((p.judged_mode("bypassPermissions"), p.wanted_mode), ("plan", None));
    // A raise waits for the CLI.
    p.want_mode("bypassPermissions");
    assert_eq!(p.judged_mode("plan"), "plan");
    p.set_cli_mode("bypassPermissions");
    assert_eq!(p.judged_mode("plan"), "bypassPermissions");
    // A new CLI started in the stored mode drops a pick still waiting.
    p.want_mode("default");
    p.cli_started("acceptEdits");
    assert_eq!((p.judged_mode("acceptEdits"), p.wanted_mode), ("acceptEdits", None));
}

/// ppm/295: every hook of one tool call is decided in the mode its first hook got, so a change between two of them never
/// leaves both standing aside.
#[test]
fn one_calls_hooks_are_all_decided_in_one_mode() {
    let mut p = Preview::default();
    assert_eq!(p.mode_for_call(Some("toolu_a"), "acceptEdits"), "acceptEdits");
    assert_eq!(p.mode_for_call(Some("toolu_a"), "bypassPermissions"), "acceptEdits", "the same call keeps its mode");
    assert_eq!(p.mode_for_call(Some("toolu_b"), "bypassPermissions"), "bypassPermissions");
    assert_eq!(p.mode_for_call(None, "plan"), "plan", "a request with no call id is decided now");
    for n in 0..256 {
        p.mode_for_call(Some(&format!("toolu_{n}")), "plan");
    }
    assert_eq!(p.mode_for_call(Some("toolu_a"), "default"), "default", "the oldest calls are forgotten");
}
