//! A chat's new permission mode put in force mid-turn (TS b39b1f736 and its fixes), against fake CLIs that write down
//! what they were asked: Claude's running CLI is switched with `set_permission_mode`, a kept one is switched before the
//! next turn goes into it, and a Codex turn stops at its first safe point and goes on in the new mode.

use super::*;
use std::time::Duration;

const FAKE_CLAUDE: &str = include_str!("../../../tests/e2e/fixtures/send-now-fake-claude.py");
const FAKE_CODEX: &str = include_str!("../../../tests/e2e/fixtures/mode-switch-fake-codex.py");

/// Antigravity (ACP): a prompt holding `ASK` asks `session/request_permission` for `make build` and ends its turn once
/// answered (or on `session/cancel`); every message PPM sends is written to `requests.jsonl`.
const FAKE_AGY_PERMISSION: &str = r#"#!/usr/bin/python3
import json, os, sys, uuid
here = os.path.dirname(os.path.abspath(__file__))
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
held = None
for line in sys.stdin:
    m = json.loads(line)
    with open(os.path.join(here, "requests.jsonl"), "a") as f:
        f.write(json.dumps(m) + "\n")
    rid, method, p = m.get("id"), m.get("method"), m.get("params") or {}
    if method is None and rid == "perm-1":
        if held is not None:
            send({"jsonrpc": "2.0", "id": held, "result": {"stopReason": "end_turn"}}); held = None
        continue
    if method == "session/cancel":
        if held is not None:
            send({"jsonrpc": "2.0", "id": held, "result": {"stopReason": "cancelled"}}); held = None
        continue
    if rid is None or method is None:
        continue
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1, "agentCapabilities": {}, "agentInfo": {"name": "fake", "version": "1"}}})
    elif method in ("session/new", "session/load"):
        sid = p.get("sessionId") or str(uuid.uuid4())
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": sid, "models": {"currentModelId": "fake", "availableModels": [{"modelId": "fake", "name": "Fake"}]}, "modes": {"currentModeId": "default"}}})
    elif method == "session/prompt":
        text = "\n".join(b.get("text", "") for b in (p.get("prompt") or []) if b.get("type") == "text")
        if "ASK" in text:
            held = rid
            send({"jsonrpc": "2.0", "id": "perm-1", "method": "session/request_permission", "params": {"sessionId": p.get("sessionId"),
                "toolCall": {"toolCallId": "t-1", "title": "make build", "kind": "execute", "rawInput": {"command": "make build"}},
                "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}, {"optionId": "no", "name": "Reject", "kind": "reject_once"}]}})
        else:
            send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
    else:
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
"#;

struct Fixture {
    _tmp: tempfile::TempDir,
    server: Server,
    sid: String,
    chat: DeliveryChat,
    events: broadcast::Receiver<Value>,
    cli_dir: PathBuf,
}

async fn fixture(provider: &str) -> Fixture {
    fixture_with(provider, if provider == "codex" { FAKE_CODEX } else { FAKE_CLAUDE }).await
}

async fn fixture_with(provider: &str, script: &str) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let sid = crate::chat::sessions::insert_session(&db, "demo", "t", provider == "codex").unwrap().0;
    if provider == "antigravity" {
        db.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?1,?2)", rusqlite::params![sid, provider]).unwrap();
    }
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-cli.py");
    crate::test_fake_script::write_fake_script(&cli, script);
    set_test_cli(&proj, cli.as_os_str());
    let chat = open_for_delivery_provider(server.clone(), "demo".into(), sid.clone(), provider).await.unwrap();
    let events = chat.events();
    Fixture { _tmp: tmp, server, sid, chat, events, cli_dir }
}

impl Fixture {
    fn lines(&self, name: &str) -> Vec<Value> {
        std::fs::read_to_string(self.cli_dir.join(name))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    fn requests(&self, method: &str) -> Vec<Value> {
        self.lines("requests.jsonl").into_iter().filter(|r| r["method"] == method).collect()
    }
    async fn until_lines(&self, name: &str, what: &str, n: usize, matching: impl Fn(&Value) -> bool) -> Vec<Value> {
        for _ in 0..400 {
            let found: Vec<Value> = self.lines(name).into_iter().filter(|l| matching(l)).collect();
            if found.len() >= n {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("waited for {what} in {name}: {:?}; chat {}", self.lines(name), self.chat.state());
    }
    async fn until(&mut self, what: &str, mut done: impl FnMut(&Value) -> bool) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut seen = Vec::new();
        loop {
            let ev = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}; events {seen:?}"))
                .expect("events");
            seen.push(ev["type"].to_string());
            if done(&ev) {
                return ev;
            }
        }
    }
    fn send(&self, content: &str, mode: &str, client: &str) {
        self.chat
            .submit(json!({"type":"message","content":content,"permissionMode":mode,"clientMessageId":client,"_fromUserSocket":true}))
            .unwrap();
    }
    async fn change_mode(&self, mode: &str) -> ModeInForce {
        self.server.chats.apply_permission_mode(&self.server, &self.sid, mode, crate::chat::socket::ModeAnnounce::All).await.unwrap().1
    }
    /// The `error` events left unread.
    fn errors(&mut self) -> Vec<Value> {
        let mut found = Vec::new();
        while let Ok(ev) = self.events.try_recv() {
            if ev["type"] == "error" {
                found.push(ev);
            }
        }
        found
    }
    /// Idle with its Claude CLI parked for the next turn: the phase goes idle a moment before the CLI is kept.
    async fn parked(&mut self) {
        self.idle().await;
        for _ in 0..400 {
            {
                let p = self.chat.0.preview.lock().unwrap();
                if p.warm && p.claude_control.is_some() && p.claude_live.is_some() {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the CLI was never parked: {}", self.chat.state());
    }
    async fn idle(&mut self) {
        for _ in 0..400 {
            if self.chat.state()["phase"] == "idle" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the chat never went idle: {}", self.chat.state());
    }
}

use super::super::live_mode::{LiveSwitch, TakesEffect};

fn took(applied: &ModeInForce) -> Option<(TakesEffect, bool)> {
    match &applied.live {
        Some(LiveSwitch::Took { takes_effect, waiting_for_agent }) => Some((*takes_effect, *waiting_for_agent)),
        _ => None,
    }
}

/// The policy a Codex thread was resumed or started under.
fn policy(req: &Value) -> (Value, Value) {
    (req["params"]["approvalPolicy"].clone(), req["params"]["sandbox"].clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_claude_cli_takes_the_new_mode_without_a_restart() {
    let mut f = fixture("claude").await;
    f.send("HOLD one", "default", "c-1");
    f.until_lines("inputs.jsonl", "the first turn", 1, |_| true).await;
    // Every chat's CLI is started allowing a later switch to Bypass, which the CLI refuses otherwise.
    assert!(f.lines("argv.jsonl")[0].as_array().unwrap().iter().any(|a| a == "--allow-dangerously-skip-permissions"));
    let applied = f.change_mode("acceptEdits").await;
    assert_eq!((applied.restart, took(&applied)), ("none", Some((TakesEffect::NextToolCall, false))));
    let switched = f.until_lines("controls.jsonl", "the switch", 1, |c| c["subtype"] == "set_permission_mode").await;
    assert_eq!(switched[0]["mode"], "acceptEdits");
    // The same CLI runs on: nothing was started again.
    assert_eq!(f.lines("argv.jsonl").len(), 1);
    f.chat.submit(json!({"type":"cancel"})).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_claude_cli_in_another_mode_is_switched_before_the_next_turn_goes_in() {
    let mut f = fixture("claude").await;
    f.send("first", "default", "c-1");
    f.until_lines("inputs.jsonl", "the first turn", 1, |_| true).await;
    f.idle().await;
    // A message in another mode, sent past the WS door: the turn that takes the kept CLI switches it.
    f.send("second", "plan", "c-2");
    let inputs = f.until_lines("inputs.jsonl", "the second turn", 2, |_| true).await;
    assert_eq!(inputs[0]["pid"], inputs[1]["pid"], "the kept CLI ran the second turn");
    let switched = f.lines("controls.jsonl").into_iter().filter(|c| c["subtype"] == "set_permission_mode").collect::<Vec<_>>();
    assert_eq!(switched.len(), 1, "{switched:?}");
    assert_eq!(switched[0]["mode"], "plan");
    f.until("done", |e| e["type"] == "done").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parked_claude_cli_is_switched_when_the_mode_changes_and_runs_the_next_turn() {
    let mut f = fixture("claude").await;
    f.send("first", "default", "c-1");
    f.until_lines("inputs.jsonl", "the first turn", 1, |_| true).await;
    f.parked().await;
    // The picker while the chat is idle: no message goes with it.
    let applied = f.change_mode("plan").await;
    assert_eq!(applied.restart, "none");
    assert!(took(&applied).is_some(), "{:?}", applied.live);
    let switched = f.until_lines("controls.jsonl", "the switch", 1, |c| c["subtype"] == "set_permission_mode").await;
    assert_eq!(switched[0]["mode"], "plan");
    assert_eq!(f.lines("argv.jsonl").len(), 1, "switched, not started again");
    f.send("second", "plan", "c-2");
    let inputs = f.until_lines("inputs.jsonl", "the second turn", 2, |_| true).await;
    assert_eq!(inputs[0]["pid"], inputs[1]["pid"], "the parked CLI ran the second turn");
    let switches = f.lines("controls.jsonl").into_iter().filter(|c| c["subtype"] == "set_permission_mode").count();
    assert_eq!(switches, 1, "already in the turn's mode: not switched again");
    f.until("done", |e| e["type"] == "done").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_turn_stops_once_its_command_is_done_and_goes_on_in_the_new_mode() {
    let mut f = fixture("codex").await;
    f.send("TOOL run it", "bypassPermissions", "c-1");
    f.until("the command", |e| e["type"] == "tool_use").await;
    let applied = f.change_mode("default").await;
    assert_eq!((applied.restart, took(&applied)), ("none", Some((TakesEffect::SafePoint, false))));
    // Not while the command runs.
    assert!(f.requests("turn/interrupt").is_empty(), "stopped mid-command");
    f.until_lines("requests.jsonl", "the stop", 1, |r| r["method"] == "turn/interrupt").await;
    let inputs = f.until_lines("inputs.jsonl", "the continue", 2, |_| true).await;
    let text = inputs[1]["text"].as_str().unwrap();
    assert!(text.starts_with("Continue where you left off. PPM stopped the turn to switch this chat to"), "{text}");
    // The continue's app-server resumed the thread in the new mode.
    let resumed: Vec<Value> = f.lines("requests.jsonl").into_iter().filter(|r| r["method"] == "thread/resume" || r["method"] == "thread/start").collect();
    assert_eq!(resumed.len(), 2, "{resumed:?}");
    assert_ne!(policy(&resumed[0]), policy(&resumed[1]));
    f.idle().await;
    assert_eq!(f.lines("inputs.jsonl").len(), 2, "one continue, no more");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_call_waiting_for_its_card_does_not_hold_the_stop_back_and_its_card_goes() {
    let mut f = fixture("codex").await;
    f.send("ASK may I", "default", "c-1");
    let card = f.until("the card", |e| e["type"] == "approval_request").await;
    let applied = f.change_mode("plan").await;
    assert_eq!(took(&applied), Some((TakesEffect::SafePoint, false)));
    // Declined and stopped at once: the call never started.
    let answers = f.until_lines("requests.jsonl", "the decline", 1, |r| r["id"] == 900 && r.get("method").is_none()).await;
    assert_eq!(answers[0]["result"]["decision"], "decline");
    f.until_lines("requests.jsonl", "the stop", 1, |r| r["method"] == "turn/interrupt").await;
    let request = card["requestId"].clone();
    let resolved = f.until("the card taken away", |e| e["type"] == "approval_resolved" && e["requestId"] == request).await;
    assert_eq!(resolved["approved"], false);
    f.until_lines("inputs.jsonl", "the continue", 2, |_| true).await;
    assert!(f.chat.state()["pendingApproval"].is_null(), "the declined card left the slot");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changing_a_codex_chat_back_before_the_stop_cancels_it() {
    let mut f = fixture("codex").await;
    f.send("TOOL run it", "bypassPermissions", "c-1");
    f.until("the command", |e| e["type"] == "tool_use").await;
    assert_eq!(took(&f.change_mode("default").await), Some((TakesEffect::SafePoint, false)));
    // Back to the running turn's own mode: nothing is left to stop for.
    let back = f.change_mode("bypassPermissions").await;
    assert_eq!((back.restart, took(&back)), ("none", Some((TakesEffect::NextToolCall, false))));
    f.until("the command's end", |e| e["type"] == "tool_result").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(f.requests("turn/interrupt").is_empty(), "stopped for a mode taken back");
    f.chat.submit(json!({"type":"cancel"})).unwrap();
    f.idle().await;
    assert_eq!(f.lines("inputs.jsonl").len(), 1, "no continue");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_codex_chat_takes_the_mode_for_its_next_turn() {
    let mut f = fixture("codex").await;
    f.send("hello", "bypassPermissions", "c-1");
    f.until("done", |e| e["type"] == "done").await;
    f.idle().await;
    let applied = f.change_mode("default").await;
    assert_eq!((applied.restart, took(&applied)), ("none", Some((TakesEffect::NextTurn, false))));
    let changed = super::super::live_mode::takes_effect_label(applied.restart, applied.live.as_ref());
    assert_eq!(changed, "next_message");
}

/// ppm/189: the turn's `idle` goes out first and the chat is warm (a subprocess kept for the next turn) only after it. A mode
/// picked in that gap found an idle chat that was "not warm" and was dropped: no restart, no "takes effect next message".
/// The actor is held right after its `idle`, so the gap is there on every run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_chat_that_just_showed_idle_still_takes_the_mode_for_its_next_turn() {
    use std::sync::atomic::Ordering::SeqCst;
    let mut f = fixture("codex").await;
    let hold = hold_test_after_idle(&f._tmp.path().join("demo"));
    f.send("hello", "bypassPermissions", "c-1");
    for _ in 0..600 {
        if hold.reached.load(SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(hold.reached.load(SeqCst), "the turn never ended: {}", f.chat.state());
    assert_eq!(f.chat.state()["phase"], "idle", "the gap is after the idle phase");
    let applied = f.change_mode("default").await;
    hold.release.store(true, SeqCst);
    assert_eq!((applied.restart, took(&applied)), ("none", Some((TakesEffect::NextTurn, false))));
    f.idle().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_before_the_safe_point_ends_the_turn_with_no_continue() {
    let mut f = fixture("codex").await;
    f.send("TOOL run it", "bypassPermissions", "c-1");
    f.until("the command", |e| e["type"] == "tool_use").await;
    assert_eq!(took(&f.change_mode("default").await), Some((TakesEffect::SafePoint, false)));
    f.chat.submit(json!({"type":"cancel","_fromUserSocket":true})).unwrap();
    f.idle().await;
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert_eq!(f.requests("turn/interrupt").len(), 1, "one stop, the user's");
    assert_eq!(f.lines("inputs.jsonl").len(), 1, "no continue after the user's Stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_after_the_mode_stop_was_sent_sends_no_second_interrupt() {
    let mut f = fixture("codex").await;
    f.send("ASK SLOW may I", "default", "c-1");
    f.until("the card", |e| e["type"] == "approval_request").await;
    assert_eq!(took(&f.change_mode("plan").await), Some((TakesEffect::SafePoint, false)));
    f.until_lines("requests.jsonl", "the mode's stop", 1, |r| r["method"] == "turn/interrupt").await;
    f.chat.submit(json!({"type":"cancel","_fromUserSocket":true})).unwrap();
    f.idle().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(f.requests("turn/interrupt").len(), 1, "the turn was already stopping");
    assert_eq!(f.lines("inputs.jsonl").len(), 1, "no continue after the user's Stop");
    assert!(f.errors().is_empty(), "no error line");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mode_change_after_the_users_stop_applies_to_the_next_message() {
    let mut f = fixture("codex").await;
    f.send("TOOL SLOW run it", "bypassPermissions", "c-1");
    f.until("the command", |e| e["type"] == "tool_use").await;
    f.chat.submit(json!({"type":"cancel","_fromUserSocket":true})).unwrap();
    f.until_lines("requests.jsonl", "the user's stop", 1, |r| r["method"] == "turn/interrupt").await;
    let applied = f.change_mode("default").await;
    assert_eq!((applied.restart, took(&applied)), ("none", Some((TakesEffect::NextTurn, false))));
    f.idle().await;
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert_eq!(f.requests("turn/interrupt").len(), 1);
    assert_eq!(f.lines("inputs.jsonl").len(), 1, "no continue");
}

/// TS b39b1f736 (`ws/chat.ts`): only a change made outside the chat's tabs is broadcast. A message that carries a mode tells
/// no tab (the paired `basic-chat-ws-fields` suite: the sender's frames are `message_accepted`, `turn_started`, `done`);
/// the picker tells every tab but its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_change_from_outside_the_chat_s_tabs_is_announced_to_all_of_them() {
    use crate::chat::socket::ModeAnnounce;
    let mut f = fixture("claude").await;
    let announced = |f: &mut Fixture| {
        let mut found = Vec::new();
        while let Ok(ev) = f.events.try_recv() {
            if ev["type"] == "permission_mode_changed" {
                found.push(ev);
            }
        }
        found
    };
    for (mode, announce) in [("plan", ModeAnnounce::Silent), ("acceptEdits", ModeAnnounce::Except(7)), ("default", ModeAnnounce::All)] {
        f.server.chats.apply_permission_mode(&f.server, &f.sid, mode, announce).await.unwrap();
        // The mode is the chat's either way.
        assert_eq!(f.chat.state()["permissionMode"], mode);
        let frames = announced(&mut f);
        match announce {
            ModeAnnounce::Silent => assert!(frames.is_empty(), "{frames:?}"),
            ModeAnnounce::Except(socket) => {
                assert_eq!(frames.len(), 1);
                let frame = frames[0].clone();
                assert_eq!(frame_for_socket(frame.clone(), socket), None, "the picker's own tab");
                let other = frame_for_socket(frame, socket + 1).expect("another tab");
                assert_eq!(other, json!({"type":"permission_mode_changed","sessionId":f.sid,"mode":mode}), "no server field leaves");
            }
            ModeAnnounce::All => {
                assert_eq!(frames.len(), 1);
                assert_eq!(frame_for_socket(frames[0].clone(), 1), Some(json!({"type":"permission_mode_changed","sessionId":f.sid,"mode":mode})));
            }
        }
    }
}

/// TS `chat.ts` (0136cd5d1): the turn a deferred card's outcome opens has nobody in it, so Codex's own approval is
/// declined there with no card; the same ask in a turn the user opened still shows one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_turn_ppm_opened_with_nobody_in_it_declines_its_approval_without_a_card() {
    let mut f = fixture("codex").await;
    f.chat
        .submit(json!({"type":"message","content":"ASK may I","permissionMode":"default","clientMessageId":"c-1","_systemTurn":true,"_unattendedTurn":true}))
        .unwrap();
    let answers = f.until_lines("requests.jsonl", "the decline", 1, |r| r["id"] == 900 && r.get("method").is_none()).await;
    assert_eq!(answers[0]["result"]["decision"], "decline");
    let mut seen = Vec::new();
    while let Ok(ev) = f.events.try_recv() {
        seen.push(ev);
    }
    assert!(seen.iter().all(|e| e["type"] != "approval_request"), "{seen:?}");
    assert!(f.chat.state()["pendingApproval"].is_null());
    f.chat.submit(json!({"type":"cancel"})).unwrap();
    f.idle().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_turn_the_user_opened_still_shows_its_approval_card() {
    let mut f = fixture("codex").await;
    f.send("ASK may I", "default", "c-1");
    f.until("the card", |e| e["type"] == "approval_request").await;
    assert!(!f.chat.state()["pendingApproval"].is_null());
    assert!(f.lines("requests.jsonl").iter().all(|r| !(r["id"] == 900 && r.get("method").is_none())), "answered before the user");
    f.chat.submit(json!({"type":"cancel"})).unwrap();
    f.idle().await;
}

/// Codex asking the user (`item/tool/requestUserInput`) in a turn PPM opened with nobody in it: no card, and Codex hears
/// the question skipped (no answers), as every other door of such a turn answers (306b018d).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_question_in_a_turn_ppm_opened_with_nobody_in_it_is_skipped_without_a_card() {
    let mut f = fixture("codex").await;
    f.chat
        .submit(json!({"type":"message","content":"QUESTION","permissionMode":"default","clientMessageId":"c-1","_systemTurn":true,"_unattendedTurn":true}))
        .unwrap();
    let answers = f.until_lines("requests.jsonl", "the skip", 1, |r| r["id"] == 901 && r.get("method").is_none()).await;
    assert_eq!(answers[0]["result"], json!({"answers":{}}));
    let mut seen = Vec::new();
    while let Ok(ev) = f.events.try_recv() {
        seen.push(ev);
    }
    assert!(seen.iter().all(|e| e["type"] != "approval_request"), "{seen:?}");
    assert!(f.chat.state()["pendingApproval"].is_null());
    f.chat.submit(json!({"type":"cancel"})).unwrap();
    f.idle().await;
}

/// The same question in a turn the user opened is PPM's question card, and the answer goes back under Codex's id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_question_the_user_is_asked_is_a_card_answered_under_codexs_id() {
    let mut f = fixture("codex").await;
    f.send("QUESTION", "default", "c-1");
    let card = f.until("the question card", |e| e["type"] == "approval_request").await;
    assert_eq!(card["tool"], "AskUserQuestion");
    assert_eq!(card["questions"][0]["id"], "color");
    assert!(!f.chat.state()["pendingApproval"].is_null());
    assert!(f.lines("requests.jsonl").iter().all(|r| !(r["id"] == 901 && r.get("method").is_none())), "answered before the user");
    let request = card["requestId"].as_str().unwrap().to_owned();
    let handle = f.server.chats.handle(&format!("demo/{}", f.sid)).expect("live chat");
    let token = match handle.cards.lock().unwrap().claim(&handle.state.lock().unwrap(), &request) {
        ClaimOutcome::Claimed { token, .. } => token,
        _ => panic!("the chat's own socket can claim {request}"),
    };
    handle
        .commands
        .send(json!({"type":"approval_response","requestId":request,"_claimToken":token,"approved":true,"answersById":{"color":["blue"]},"_fromUserSocket":true,"_answerBy":"ws"}))
        .await
        .unwrap();
    let answers = f.until_lines("requests.jsonl", "the answer", 1, |r| r["id"] == 901 && r.get("method").is_none()).await;
    assert_eq!(answers[0]["result"], json!({"answers":{"color":{"answers":["blue"]}}}));
    f.chat.submit(json!({"type":"cancel"})).unwrap();
    f.idle().await;
}

/// The permission answer the fake Antigravity CLI was sent, once it was sent.
fn agy_answer(f: &Fixture) -> Option<Value> {
    f.lines("requests.jsonl").into_iter().find(|r| r["id"] == "perm-1" && r.get("method").is_none()).map(|r| r["result"].clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_antigravity_turn_ppm_opened_with_nobody_in_it_rejects_its_permission_without_a_card() {
    let mut f = fixture_with("antigravity", FAKE_AGY_PERMISSION).await;
    f.chat
        .submit(json!({"type":"message","content":"ASK may I","permissionMode":"default","clientMessageId":"c-1","_systemTurn":true,"_unattendedTurn":true}))
        .unwrap();
    let answer = f.until_lines("requests.jsonl", "the rejection", 1, |r| r["id"] == "perm-1" && r.get("method").is_none()).await;
    assert_eq!(answer[0]["result"], json!({"outcome":{"outcome":"selected","optionId":"no"}}));
    f.idle().await;
    let mut seen = Vec::new();
    while let Ok(ev) = f.events.try_recv() {
        seen.push(ev);
    }
    assert!(seen.iter().all(|e| e["type"] != "approval_request"), "{seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_antigravity_turn_the_user_opened_still_shows_its_permission_card() {
    let mut f = fixture_with("antigravity", FAKE_AGY_PERMISSION).await;
    f.send("ASK may I", "default", "c-1");
    f.until("the card", |e| e["type"] == "approval_request").await;
    assert!(!f.chat.state()["pendingApproval"].is_null());
    assert_eq!(agy_answer(&f), None, "answered before the user");
    f.chat.submit(json!({"type":"cancel"})).unwrap();
    f.idle().await;
}
