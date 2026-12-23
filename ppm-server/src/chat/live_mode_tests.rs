//! A chat's new permission mode put in force mid-turn (TS b39b1f736 and its fixes), against fake CLIs that write down
//! what they were asked: Claude's running CLI is switched with `set_permission_mode`, a kept one is switched before the
//! next turn goes into it, and a Codex turn stops at its first safe point and goes on in the new mode.

use super::*;
use std::time::Duration;

const FAKE_CLAUDE: &str = include_str!("../../../tests/e2e/fixtures/send-now-fake-claude.py");
const FAKE_CODEX: &str = include_str!("../../../tests/e2e/fixtures/mode-switch-fake-codex.py");

/// Antigravity (ACP): a prompt holding `ASK` asks `session/request_permission` for `make build` and ends its turn once
/// answered (or on `session/cancel`), one holding `HOLD` too first waits for the file `go`; every message PPM sends is
/// written to `requests.jsonl`.
const FAKE_AGY_PERMISSION: &str = r#"#!/usr/bin/python3
import json, os, sys, time, uuid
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
        while "HOLD" in text and not os.path.exists(os.path.join(here, "go")):
            time.sleep(0.02)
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
use super::smart_tests::{make_design, set_limits_in_bypass};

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

/// ppm/190, the same gap in a Claude chat: a mode picked right after the first turn's `idle` was only stored, and the CLI
/// kept running in the old one. The next message is switched when it takes the CLI, but a turn the CLI opens by itself for
/// a background task is not, so the pick has to reach the CLI now.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claude_chat_that_just_showed_idle_still_switches_its_cli() {
    use std::sync::atomic::Ordering::SeqCst;
    let mut f = fixture("claude").await;
    let hold = hold_test_after_idle(&f._tmp.path().join("demo"));
    f.send("first", "bypassPermissions", "c-1");
    for _ in 0..600 {
        if hold.reached.load(SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(hold.reached.load(SeqCst), "the turn never ended: {}", f.chat.state());
    assert_eq!(f.chat.state()["phase"], "idle", "the gap is after the idle phase");
    // The actor reads the CLI's answer to the switch, so it is let go while the change waits for it.
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        hold.release.store(true, SeqCst);
    });
    let applied = f.change_mode("default").await;
    release.await.unwrap();
    assert_eq!((applied.restart, took(&applied)), ("none", Some((TakesEffect::NextToolCall, false))));
    let switched = f.until_lines("controls.jsonl", "the switch", 1, |c| c["subtype"] == "set_permission_mode").await;
    assert_eq!(switched[0]["mode"], "default");
    f.parked().await;
    assert_eq!(f.lines("argv.jsonl").len(), 1, "switched, not started again");
}

/// Every kind of message that names no mode, in the shape its sender gives it. Another chat's goes through `deliver_collab`.
const MODE_LESS: [&str; 6] = ["another chat", "a schedule", "PPM itself", "the Assistant", "Telegram", "PPM's continue"];

impl Fixture {
    async fn send_mode_less(&self, who: &str, content: &str, mode_now: &str) {
        let mut msg = json!({"type":"message","content":content,"clientMessageId":uuid::Uuid::new_v4().to_string()});
        let extra = match who {
            "another chat" => {
                let (server, id, delivery) = (self.server.clone(), self.sid.clone(), uuid::Uuid::new_v4().to_string());
                crate::chat::socket::deliver_collab(server, "demo".into(), id, &delivery, "sender", content.into(), mode_now, None).await.unwrap();
                return;
            }
            "a schedule" => json!({"origin":"schedule"}),
            "PPM itself" => json!({"priority":"later","_systemTurn":true}),
            "the Assistant" => json!({"priority":"next","_origin":"session"}),
            "Telegram" => json!({"priority":"next","_origin":"telegram","_fromTelegram":true}),
            "PPM's continue" => json!({"_providerContinue":true}),
            _ => unreachable!("{who}"),
        };
        msg.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.chat.submit(msg).unwrap();
    }
    /// How the turn that asks for `make build` went: its card, allowed here so the same `agy` goes on, or no card at all.
    async fn agy_asked(&mut self, who: &str) -> bool {
        let next = self.until(who, |e| e["type"] == "approval_request" || e["type"] == "done").await;
        let asked = next["type"] == "approval_request";
        if asked {
            let handle = self.server.chats.handle(&format!("demo/{}", self.sid)).expect("live chat");
            let request = next["requestId"].as_str().unwrap();
            assert_eq!(self.server.chats.answer_provider_card(&handle, request, &json!({"approved":true}), "ws").await, "answered");
            self.until(who, |e| e["type"] == "done").await;
        }
        self.idle().await;
        asked
    }
}

/// ppm/190: a mode changed from outside the chat's tabs is only stored for an idle Antigravity chat, whose `agy` stays up
/// between turns. A message that names no mode then ran in the mode that `agy` last ran in, so a chat lowered from Bypass
/// to Ask still ran its next command without a card, and one raised to Bypass still asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_antigravity_turn_nobody_named_a_mode_for_runs_in_the_chats_own() {
    let mut f = fixture_with("antigravity", FAKE_AGY_PERMISSION).await;
    f.send("hello", "bypassPermissions", "c-1");
    f.until("done", |e| e["type"] == "done").await;
    f.idle().await;
    let mut went = Vec::new();
    for who in MODE_LESS {
        f.change_mode("default").await;
        f.send_mode_less(who, "ASK may I", "default").await;
        let lowered = f.agy_asked(who).await;
        f.change_mode("bypassPermissions").await;
        f.send_mode_less(who, "ASK may I", "bypassPermissions").await;
        went.push((who, lowered, f.agy_asked(who).await));
    }
    assert_eq!(went, MODE_LESS.map(|who| (who, true, false)), "(from, asked once lowered, asked once raised)");
    assert_eq!(f.requests("session/prompt").len(), 1 + 2 * MODE_LESS.len());
    assert_eq!(f.requests("initialize").len(), 1, "the same agy ran every turn");
}

/// The same for a chat with no mode of its own: it follows its project's mode for new chats, as the chat shows it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_antigravity_chat_with_no_mode_of_its_own_follows_its_projects() {
    let mut f = fixture_with("antigravity", FAKE_AGY_PERMISSION).await;
    let server = f.server.clone();
    let project_mode = |mode: &str| {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        let extra = json!({"defaultPermissionMode":mode}).to_string();
        db.execute("INSERT INTO project_settings(name,extra) VALUES('demo',?1) ON CONFLICT(name) DO UPDATE SET extra=excluded.extra", [extra]).unwrap();
    };
    let mut asked = Vec::new();
    for mode in ["bypassPermissions", "default", "bypassPermissions"] {
        project_mode(mode);
        f.send_mode_less("a schedule", "ASK may I", mode).await;
        asked.push(f.agy_asked(mode).await);
    }
    assert!(f.chat.state()["permissionMode"].is_null(), "nothing is stored for the chat: {}", f.chat.state());
    assert_eq!(asked, [false, true, false]);
    assert_eq!(f.requests("initialize").len(), 1, "the same agy ran every turn");
}

/// A raise still waits for its card: until the user allows it, a turn that names no mode asks as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_antigravity_chat_is_not_raised_before_its_card_is_allowed() {
    use crate::chat::mode_change::{change, AskedBy, Change, Target};
    let mut f = fixture_with("antigravity", FAKE_AGY_PERMISSION).await;
    let manager = {
        let db = crate::storage::open_known(&f.server.home, Some(f.server.db_id)).unwrap();
        crate::chat::sessions::insert_session(&db, "demo", "manager", false).unwrap().0
    };
    let _manager = open_for_delivery_provider(f.server.clone(), "demo".into(), manager.clone(), "claude").await.unwrap();
    f.send("hello", "default", "c-1");
    f.until("done", |e| e["type"] == "done").await;
    f.idle().await;
    let raise = tokio::spawn({
        let (server, manager) = (f.server.clone(), manager.clone());
        let target = Target {
            session_id: f.sid.clone(),
            provider_id: "antigravity".into(),
            title: "t".into(),
            project_name: "demo".into(),
            assistant: false,
            bound_by_extension: false,
        };
        async move { change(&server, &target, "bypassPermissions", AskedBy::Manager, ("demo", &manager), None).await }
    });
    let mut card = None;
    for _ in 0..400 {
        card = f.server.collab_approvals.pending_id_for(&manager);
        if card.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let card = card.expect("the raise shows a card");
    f.send_mode_less("a schedule", "ASK may I", "default").await;
    assert!(f.agy_asked("a turn while the card waits").await, "raised before the user allowed it");
    assert!(f.server.collab_approvals.settle_test(&card, "allow_once"));
    let changed = raise.await.unwrap().unwrap_or_else(|e| panic!("{}", e.1));
    assert!(matches!(changed, Change::Changed { raised: true, allowed_by: "card", .. }), "{changed:?}");
    f.send_mode_less("a schedule", "ASK may I", "bypassPermissions").await;
    assert!(!f.agy_asked("a turn once it was allowed").await, "the allowed raise did not apply");
    assert_eq!(f.requests("initialize").len(), 1, "the same agy ran every turn");
}

/// Lowered while a turn runs: that turn ends in the mode it began in, as in the reference, and the very next one, already
/// waiting behind it, asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_antigravity_chat_lowered_mid_turn_asks_in_the_turn_after() {
    let mut f = fixture_with("antigravity", FAKE_AGY_PERMISSION).await;
    f.send("HOLD then ASK", "bypassPermissions", "c-1");
    f.until_lines("requests.jsonl", "the held prompt", 1, |r| r["method"] == "session/prompt").await;
    let applied = f.change_mode("default").await;
    assert_eq!((applied.restart, took(&applied)), ("none", None));
    f.send_mode_less("a schedule", "ASK may I", "default").await;
    std::fs::write(f.cli_dir.join("go"), "").unwrap();
    let first = f.until("the held turn's end", |e| e["type"] == "approval_request" || e["type"] == "done").await;
    assert_eq!(first["type"], "done", "the running turn keeps its mode");
    assert_eq!(agy_answer(&f), Some(json!({"outcome":{"outcome":"selected","optionId":"yes"}})));
    assert!(f.agy_asked("the turn behind it").await, "the next command ran without asking");
    assert_eq!(f.requests("initialize").len(), 1, "the same agy ran both turns");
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

// ppm/288: a Design chat's Bypass is real Bypass, and a change of mode reaches its CLI.

/// Asks PreToolUse about each call and logs the answers. A message holding SWITCH waits for `set_permission_mode` after
/// its first call and again after its third; `inputs.jsonl` keeps the mode the CLI was in when each message came.
const FAKE_DESIGN_CLAUDE: &str = r#"#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
mode = sys.argv[sys.argv.index("--permission-mode") + 1]

def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()

def log(name, o):
    with open(os.path.join(here, name), "a") as f:
        f.write(json.dumps(o) + "\n")

def read(until):
    global mode
    while True:
        line = sys.stdin.readline()
        if not line:
            sys.exit(0)
        m = json.loads(line)
        if m.get("type") == "control_request":
            req = m["request"]
            if req.get("subtype") == "set_permission_mode":
                mode = req["mode"]
            send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})
        if until(m):
            return m

def ask(rid, tool, value):
    send({"type": "control_request", "request_id": rid, "request": {"subtype": "hook_callback", "callback_id": "approve-write",
          "input": {"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": value}}})
    answer = read(lambda m: m.get("type") == "control_response" and m["response"].get("request_id") == rid)
    log("answers.jsonl", {"id": rid, "answer": answer["response"].get("response", {})})

def switched():
    read(lambda m: m.get("type") == "control_request" and m["request"].get("subtype") == "set_permission_mode")

n = 0
while True:
    m = read(lambda m: m.get("type") == "user")
    n += 1
    content = m["message"]["content"]
    text = content if isinstance(content, str) else " ".join(b.get("text", "") for b in content if b.get("type") == "text")
    log("inputs.jsonl", {"mode": mode, "pid": os.getpid()})
    touch = {"command": "touch note.txt"}
    if "SWITCH" in text:
        ask("r1", "Bash", touch)
        switched()
        ask("r2", "Bash", touch)
        ask("r3", "Read", {"file_path": "/etc/hostname"})
        switched()
        ask("r4", "Bash", touch)
    else:
        ask("t%d" % n, "Bash", touch)
    send({"type": "result", "subtype": "success", "session_id": m["session_id"], "is_error": False, "result": "ok"})
"#;

async fn approve(f: &Fixture, card: &Value) {
    let request = card["requestId"].as_str().unwrap().to_owned();
    let handle = f.server.chats.handle(&format!("demo/{}", f.sid)).expect("live chat");
    let token = match handle.cards.lock().unwrap().claim(&handle.state.lock().unwrap(), &request) {
        ClaimOutcome::Claimed { token, .. } => token,
        _ => panic!("the chat's own socket can claim {request}"),
    };
    handle
        .commands
        .send(json!({"type":"approval_response","requestId":request,"_claimToken":token,"approved":true,"_fromUserSocket":true,"_answerBy":"ws"}))
        .await
        .unwrap();
}

fn decision(answers: &[Value], id: &str) -> Value {
    let found = answers.iter().find(|a| a["id"] == id).unwrap_or_else(|| panic!("no answer to {id}: {answers:?}"));
    found["answer"]["hookSpecificOutput"]["permissionDecision"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_design_chats_running_cli_follows_bypass_to_smart_and_back() {
    let mut f = fixture_with("claude", FAKE_DESIGN_CLAUDE).await;
    make_design(&f.server, &f._tmp.path().join("demo"), &f.sid);
    f.send("SWITCH", "bypassPermissions", "c-1");
    let inputs = f.until_lines("inputs.jsonl", "the turn", 1, |_| true).await;
    assert_eq!(inputs[0]["mode"], "bypassPermissions", "the CLI of a Design chat in Bypass runs in Bypass");
    f.until_lines("answers.jsonl", "the Bypass call", 1, |_| true).await;
    f.change_mode("acceptEdits").await;
    for id in ["r2", "r3"] {
        // Both are on the Bypass CLI's `--allowedTools`; Smart's hook still cards them.
        let card = f.until("a Smart card", |e| e["type"] == "approval_request").await;
        assert_eq!(card["requestId"], id);
        approve(&f, &card).await;
    }
    f.until_lines("answers.jsonl", "the Smart calls", 3, |_| true).await;
    f.change_mode("bypassPermissions").await;
    let answers = f.until_lines("answers.jsonl", "the call back in Bypass", 4, |_| true).await;
    assert_eq!(decision(&answers, "r1"), Value::Null);
    assert_eq!(decision(&answers, "r2"), "allow");
    assert_eq!(decision(&answers, "r4"), Value::Null, "no card back in Bypass");
    f.idle().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_design_chats_next_turn_runs_in_the_mode_picked_for_it() {
    let mut f = fixture_with("claude", FAKE_DESIGN_CLAUDE).await;
    make_design(&f.server, &f._tmp.path().join("demo"), &f.sid);
    f.send("one", "bypassPermissions", "c-1");
    f.until("done", |e| e["type"] == "done").await;
    f.idle().await;
    f.send("two", "acceptEdits", "c-2");
    let card = f.until("the Smart card", |e| e["type"] == "approval_request").await;
    approve(&f, &card).await;
    let inputs = f.until_lines("inputs.jsonl", "both turns", 2, |_| true).await;
    assert_eq!((&inputs[0]["mode"], &inputs[1]["mode"]), (&json!("bypassPermissions"), &json!("acceptEdits")));
    f.idle().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_design_codex_chat_in_bypass_brings_its_commands_to_ppm_for_the_hard_limits() {
    for (design, expected) in [(true, "untrusted"), (false, "never")] {
        let mut f = fixture("codex").await;
        if design {
            make_design(&f.server, &f._tmp.path().join("demo"), &f.sid);
        }
        f.send("hello", "bypassPermissions", "c-1");
        f.until("done", |e| e["type"] == "done").await;
        let threads: Vec<Value> = f.lines("requests.jsonl").into_iter().filter(|r| r["method"] == "thread/start" || r["method"] == "thread/resume").collect();
        assert_eq!(policy(&threads[0]), (json!(expected), json!("danger-full-access")), "design {design}");
    }
}

/// A CLI whose turn holds still around a mode switch, by the word in the message: `SWITCH-BEFORE` asks a call before
/// it answers the switch, `SWITCH-BACK` answers only once the test has made a second pick, `LOWER` and `RAISE` answer
/// and then wait, `TWO-HOOKS-*` asks two hooks about one call with the switch between them, and `RETRY` is refused with
/// a 401 once. A `refuse` or `mute` file makes it refuse or ignore every switch; `hold-init` holds its start.
const FAKE_HELD_CLAUDE: &str = r#"#!/usr/bin/env python3
import json, os, queue, sys, threading, time
here = os.path.dirname(os.path.abspath(__file__))
inbox = queue.Queue()

def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()

def log(name, o):
    with open(os.path.join(here, name), "a") as f:
        f.write(json.dumps(o) + "\n")

def reader():
    for line in sys.stdin:
        m = json.loads(line)
        inbox.put(m)
        if m.get("type") == "control_request":
            log("controls.jsonl", m["request"])
        if m.get("type") == "user":
            log("users.jsonl", {"uuid": m.get("uuid")})
    inbox.put(None)

threading.Thread(target=reader, daemon=True).start()

def there(name):
    return os.path.exists(os.path.join(here, name))

def wait_for(name):
    while not there(name):
        time.sleep(0.01)

def reply(m):
    switching = m["request"].get("subtype") == "set_permission_mode"
    if switching and there("mute"):
        return
    if switching and there("refuse"):
        send({"type": "control_response", "response": {"subtype": "error", "request_id": m["request_id"], "error": "no"}})
        return
    send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})

def read(until):
    while True:
        m = inbox.get()
        if m is None:
            sys.exit(0)
        if until(m):
            return m
        if m.get("type") == "control_request":
            if m["request"].get("subtype") == "initialize" and there("hold-init"):
                wait_for("go")
            reply(m)

def ask(rid, hook="approve-write", call=None):
    send({"type": "control_request", "request_id": rid, "request": {"subtype": "hook_callback", "callback_id": hook,
          "input": {"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": call or "call-" + rid,
                    "tool_input": {"command": "git push --force origin main"}}}})

def answered(rid):
    answer = read(lambda m: m.get("type") == "control_response" and m["response"].get("request_id") == rid)
    log("answers.jsonl", {"id": rid, "answer": answer["response"].get("response", {})})

def switch():
    return read(lambda m: m.get("type") == "control_request" and m["request"].get("subtype") == "set_permission_mode")

def refuse_token(session):
    open(os.path.join(here, "refused-once"), "w").close()
    wait_for("go-401")
    send({"type": "assistant", "session_id": session, "parent_tool_use_id": None, "uuid": "refused", "error": "authentication_failed",
          "message": {"role": "assistant", "content": [{"type": "text", "text": "Failed to authenticate: OAuth token revoked."}]}})

while True:
    m = read(lambda m: m.get("type") == "user")
    content = m["message"]["content"]
    text = content if isinstance(content, str) else " ".join(b.get("text", "") for b in content if b.get("type") == "text")
    log("inputs.jsonl", {"pid": os.getpid(), "mode": sys.argv[sys.argv.index("--permission-mode") + 1]})
    if "SWITCH-BEFORE" in text:
        ask("r1")
        answered("r1")
        asked = switch()
        ask("r2")
        reply(asked)
        answered("r2")
    elif "SWITCH-BACK" in text:
        asked = switch()
        wait_for("go")
        reply(asked)
        ask("r2")
        answered("r2")
    elif "LOWER" in text or "RAISE" in text:
        if "LOWER" in text:
            ask("r1")
            answered("r1")
        reply(switch())
        wait_for("go")
        ask("r2")
        answered("r2")
    elif "TWO-HOOKS" in text:
        first, second = ("hard-limit", "approve-write") if "TWO-HOOKS-SMART" in text else ("approve-write", "hard-limit")
        ask("r1", first, "one-call")
        answered("r1")
        reply(switch())
        ask("r2", second, "one-call")
        answered("r2")
    elif "STEER" in text and not there("refused-once"):
        second = read(lambda m: m.get("type") == "user")
        log("steered.jsonl", {"uuid": second["uuid"]})
        reply(switch())
        wait_for("go")
        send({"type": "command_lifecycle", "state": "started", "command_uuid": second["uuid"]})
        if "STEER-401" in text:
            refuse_token(m["session_id"])
            continue
        ask("r2")
        answered("r2")
    elif "PENDING-BYPASS" in text:
        asked = switch()
        wait_for("go-ask")
        ask("r2")
        answered("r2")
        wait_for("go")
        reply(asked)
    elif "RETRY" in text and not there("refused-once"):
        refuse_token(m["session_id"])
        continue
    else:
        ask("r2")
        answered("r2")
    send({"type": "result", "subtype": "success", "session_id": m["session_id"], "is_error": False, "result": "ok"})
"#;

impl Fixture {
    /// A mode picked while the test goes on.
    fn pick(&self, mode: &'static str) -> tokio::task::JoinHandle<()> {
        let (server, sid) = (self.server.clone(), self.sid.clone());
        tokio::spawn(async move {
            server.chats.apply_permission_mode(&server, &sid, mode, crate::chat::socket::ModeAnnounce::All).await.unwrap();
        })
    }
    /// The call `r2` must wait on a card, not run.
    async fn r2_waits_on_a_card(&mut self) {
        let ev = self.until("a card or the turn's end", |e| e["type"] == "approval_request" || e["type"] == "done").await;
        assert_eq!(ev["type"], "approval_request", "the call ran unasked: {:?}", self.lines("answers.jsonl"));
        assert_eq!(ev["requestId"], "r2");
        approve(self, &ev).await;
        self.until("done", |e| e["type"] == "done").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_asked_before_the_cli_answers_a_lowering_is_judged_in_the_lower_mode() {
    for mode in ["acceptEdits", "default", "plan"] {
        let mut f = fixture_with("claude", FAKE_HELD_CLAUDE).await;
        f.send("SWITCH-BEFORE", "bypassPermissions", "c-1");
        f.until_lines("answers.jsonl", "the Bypass call", 1, |_| true).await;
        let picked = f.pick(mode);
        f.r2_waits_on_a_card().await;
        picked.await.unwrap();
        f.idle().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lowering_picked_while_a_raise_is_still_unanswered_wins() {
    let mut f = fixture_with("claude", FAKE_HELD_CLAUDE).await;
    f.send("SWITCH-BACK", "acceptEdits", "c-1");
    f.until_lines("inputs.jsonl", "the turn", 1, |_| true).await;
    let switched = |l: &Value| l["subtype"] == "set_permission_mode";
    let raise = f.pick("bypassPermissions");
    f.until_lines("controls.jsonl", "the raise", 1, switched).await;
    let lower = f.pick("acceptEdits");
    f.until_live("the second pick", |live| live.wanted() == "acceptEdits").await;
    std::fs::write(f.cli_dir.join("go"), "").unwrap();
    f.r2_waits_on_a_card().await;
    raise.await.unwrap();
    lower.await.unwrap();
    f.idle().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lowering_picked_while_the_cli_is_starting_reaches_its_first_turn() {
    let mut f = fixture_with("claude", FAKE_HELD_CLAUDE).await;
    std::fs::write(f.cli_dir.join("hold-init"), "").unwrap();
    f.send("start", "bypassPermissions", "c-1");
    f.until_lines("controls.jsonl", "the CLI's start", 1, |l| l["subtype"] == "initialize").await;
    f.change_mode("acceptEdits").await;
    std::fs::write(f.cli_dir.join("go"), "").unwrap();
    f.r2_waits_on_a_card().await;
    f.idle().await;
}

impl Fixture {
    fn live(&self) -> Option<std::sync::Arc<crate::chat::live_mode::LiveMode>> {
        let handle = self.server.chats.handle(&format!("demo/{}", self.sid))?;
        let live = handle.preview.lock().unwrap().claude_live.clone();
        live
    }
    async fn until_live(&self, what: &str, done: impl Fn(&crate::chat::live_mode::LiveMode) -> bool) {
        for _ in 0..400 {
            if self.live().is_some_and(|live| done(&live)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("waited for {what}; chat {}", self.chat.state());
    }
    fn file(&self, name: &str) {
        std::fs::write(self.cli_dir.join(name), "").unwrap();
    }
    /// The chat's mode as its next turn will read it.
    fn stored_mode(&self) -> String {
        let db = crate::storage::open_known(&self.server.home, Some(self.server.db_id)).unwrap();
        db.query_row("SELECT mode FROM chat_permission_modes WHERE id=?1", [&self.sid], |r| r.get(0)).unwrap()
    }
    /// A Bypass turn that has a second message pushed into its CLI, and then Smart picked.
    async fn steer_then_lower(&self, turn: &str) {
        self.send(turn, "bypassPermissions", "c-1");
        self.until_lines("inputs.jsonl", "the turn", 1, |_| true).await;
        self.send("two", "bypassPermissions", "c-2");
        self.until_lines("steered.jsonl", "the message in the CLI", 1, |_| true).await;
        self.change_mode("acceptEdits").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lowering_the_cli_refuses_or_ignores_still_holds_until_it_restarts() {
    for trouble in ["refuse", "mute"] {
        let mut f = fixture_with("claude", FAKE_HELD_CLAUDE).await;
        f.file(trouble);
        // A first turn, so that the CLI is one PPM keeps: only such a one is marked to restart.
        f.send("one", "bypassPermissions", "c-0");
        f.until("done", |e| e["type"] == "done").await;
        f.idle().await;
        f.send("LOWER", "bypassPermissions", "c-1");
        f.until_lines("answers.jsonl", "the Bypass calls", 2, |_| true).await;
        let applied = f.change_mode("acceptEdits").await;
        assert_eq!(applied.restart, "after-turn", "{trouble}");
        let live = f.live().unwrap();
        assert_eq!((live.cli(), live.judged()), ("bypassPermissions".to_owned(), "acceptEdits".to_owned()), "{trouble}");
        f.file("go");
        f.r2_waits_on_a_card().await;
        f.idle().await;
        f.send("again", "acceptEdits", "c-2");
        f.r2_waits_on_a_card().await;
        let inputs = f.lines("inputs.jsonl");
        assert_eq!(inputs[0]["pid"], inputs[1]["pid"], "{trouble}: the lowering found the kept CLI");
        assert_ne!(inputs[1]["pid"], inputs[2]["pid"], "{trouble}: the CLI was restarted");
        assert_eq!(inputs[2]["mode"], "acceptEdits", "{trouble}");
        f.idle().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_raise_the_cli_refuses_changes_nothing_in_the_running_turn() {
    let mut f = fixture_with("claude", FAKE_HELD_CLAUDE).await;
    f.file("refuse");
    f.send("RAISE", "acceptEdits", "c-1");
    f.until_lines("inputs.jsonl", "the turn", 1, |_| true).await;
    f.change_mode("bypassPermissions").await;
    f.file("go");
    f.r2_waits_on_a_card().await;
    f.idle().await;
}

/// Hooks of one call stand aside in different modes: a change between two of them must not leave none asking.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_between_one_calls_hooks_leaves_one_of_them_asking() {
    for (word, from, to) in [("TWO-HOOKS-SMART", "acceptEdits", "bypassPermissions"), ("TWO-HOOKS-BYPASS", "bypassPermissions", "acceptEdits")] {
        let mut f = fixture_with("claude", FAKE_HELD_CLAUDE).await;
        set_limits_in_bypass(&f.server, true);
        f.send(word, from, "c-1");
        f.until_lines("answers.jsonl", "the first hook", 1, |_| true).await;
        let picked = f.pick(to);
        f.r2_waits_on_a_card().await;
        picked.await.unwrap();
        f.idle().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lowering_picked_between_turns_holds_for_a_message_sent_at_once() {
    let mut f = fixture_with("claude", FAKE_HELD_CLAUDE).await;
    f.send("one", "bypassPermissions", "c-1");
    f.until("done", |e| e["type"] == "done").await;
    f.idle().await;
    let picked = f.pick("acceptEdits");
    f.send("two", "acceptEdits", "c-2");
    f.r2_waits_on_a_card().await;
    picked.await.unwrap();
    f.idle().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lowering_picked_while_a_retry_is_starting_its_cli_reaches_it() {
    let mut f = fixture_with("claude", FAKE_HELD_CLAUDE).await;
    crate::accounts::seed_claude_account(&f.server, "acc", "token-old");
    f.send("RETRY", "bypassPermissions", "c-1");
    f.until_lines("inputs.jsonl", "the first CLI", 1, |_| true).await;
    f.file("hold-init");
    crate::accounts::seed_claude_account(&f.server, "acc", "token-new");
    f.file("go-401");
    f.until_lines("controls.jsonl", "both CLIs' starts", 2, |l| l["subtype"] == "initialize").await;
    let picked = f.pick("acceptEdits");
    f.until_live("the pick", |live| live.wanted() == "acceptEdits").await;
    f.file("go");
    f.r2_waits_on_a_card().await;
    picked.await.unwrap();
    f.idle().await;
}

/// A message pushed into the running CLI carries the mode that was in force then, not the one picked since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_steered_message_does_not_write_its_mode_over_a_later_lowering() {
    let mut f = fixture_with("claude", FAKE_HELD_CLAUDE).await;
    f.steer_then_lower("STEER").await;
    f.file("go");
    f.r2_waits_on_a_card().await;
    assert_eq!(f.chat.state()["permissionMode"], "acceptEdits");
    assert_eq!(f.stored_mode(), "acceptEdits");
    f.idle().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cli_rebuilt_after_a_steered_message_stays_in_the_lower_mode() {
    let mut f = fixture_with("claude", FAKE_HELD_CLAUDE).await;
    crate::accounts::seed_claude_account(&f.server, "acc", "token-old");
    f.steer_then_lower("STEER-401").await;
    f.file("go");
    crate::accounts::seed_claude_account(&f.server, "acc", "token-new");
    f.file("go-401");
    f.until_lines("inputs.jsonl", "the new CLI's prompt", 2, |_| true).await;
    assert_eq!(f.live().unwrap().wanted(), "acceptEdits");
    f.r2_waits_on_a_card().await;
    assert_eq!(f.stored_mode(), "acceptEdits");
    f.idle().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bypass_message_sent_while_the_raise_is_unanswered_does_not_join_the_smart_turn() {
    let mut f = fixture_with("claude", FAKE_HELD_CLAUDE).await;
    f.send("PENDING-BYPASS", "acceptEdits", "c-1");
    f.until_lines("inputs.jsonl", "the turn", 1, |_| true).await;
    let raise = f.pick("bypassPermissions");
    f.until_lines("controls.jsonl", "the raise", 1, |l| l["subtype"] == "set_permission_mode").await;
    f.send("two", "bypassPermissions", "c-2");
    f.until("the message queued", |e| e["type"] == "queue_state" && e["queue"].as_array().is_some_and(|q| !q.is_empty())).await;
    f.file("go-ask");
    let card = f.until("a card or the turn's end", |e| e["type"] == "approval_request" || e["type"] == "done").await;
    assert_eq!(card["type"], "approval_request", "the call ran unasked");
    approve(&f, &card).await;
    f.until_lines("answers.jsonl", "the card's answer", 1, |_| true).await;
    assert_eq!(f.lines("users.jsonl").len(), 1, "the message reached a CLI still in Smart");
    f.file("go");
    raise.await.unwrap();
    f.until_lines("users.jsonl", "the message", 2, |_| true).await;
    f.idle().await;
    assert_eq!(f.stored_mode(), "bypassPermissions");
}

/// A Design chat's cards in Smart stay per call, on Codex as on Claude (ppm/303): a remembered rule neither
/// answers them, nor is offered, nor is recorded or tallied from them. Ask and Bypass Design chats, and ordinary
/// chats, keep what they had.
#[tokio::test]
async fn a_design_codex_chat_in_smart_leaves_remembered_approvals_alone() {
    let command = FAKE_CODEX
        .replace("item/fileChange/requestApproval", "item/commandExecution/requestApproval")
        .replace("\"reason\": \"write\"", "\"command\": \"make\"");
    for (design, mode, seeded) in [
        (true, "acceptEdits", true),
        (true, "acceptEdits", false),
        (true, "default", true),
        (true, "bypassPermissions", true),
        (false, "acceptEdits", true),
        (false, "acceptEdits", false),
    ] {
        let case = format!("design={design} mode={mode} seeded={seeded}");
        let mut f = fixture_with("codex", &command).await;
        let proj = f._tmp.path().join("demo");
        if design {
            make_design(&f.server, &proj, &f.sid);
        }
        // Smart asks its judge about a command no rule answers; a fake one, so that no test reaches a real model.
        crate::chat::smart::TEST_JUDGES.lock().unwrap().insert(
            proj.to_string_lossy().into_owned(),
            std::sync::Arc::new(|_: crate::smart_approval::judge::JudgeRequest| {
                Box::pin(async { Ok(r#"{"verdict":"ask","hard_limit":null,"reason":"not sure"}"#.to_owned()) })
            }),
        );
        let db = crate::storage::open_known(&f.server.home, Some(f.server.db_id)).unwrap();
        db.execute("INSERT INTO settings(key,value) VALUES('remembered_approvals','{\"enabled\":true}') ON CONFLICT(key) DO UPDATE SET value=excluded.value", []).unwrap();
        if seeded {
            db.execute(
                "INSERT INTO approval_rules(id,project_key,project_name,kind,pattern,label,created_at,created_via,last_used_at,use_count) VALUES('rule-make',?1,'demo','command','make','Run `make`',100,'chat',NULL,0)",
                [crate::chat::remembered_approvals::project_key(&proj.to_string_lossy())],
            )
            .unwrap();
        }
        let count = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap() };
        f.send("ASK", mode, "c-1");
        if mode == "bypassPermissions" {
            f.until_lines("requests.jsonl", "the answer to codex", 1, |l| l["id"] == 900 && l.get("result").is_some()).await;
            while let Ok(ev) = f.events.try_recv() {
                assert_ne!(ev["type"], "approval_request", "{case}: {ev}");
            }
            continue;
        }
        let first = f.until("the call's card or its approval", |e| e["type"] == "approval_request" || e["type"] == "auto_approved").await;
        if seeded && !(design && mode == "acceptEdits") {
            assert_eq!(first["type"], "auto_approved", "{case}: {first}");
            assert_eq!(first["source"], "rule", "{case}: {first}");
            continue;
        }
        assert_eq!(first["type"], "approval_request", "{case}: approved without a card: {first}");
        assert_eq!(first.get("remember").is_some(), !design, "{case}: {first}");
        // The second send of "remember" is what a browser with the box ticked sends; a Design chat ignores it.
        let request = first["requestId"].as_str().unwrap().to_owned();
        let handle = f.server.chats.handle(&format!("demo/{}", f.sid)).expect("live chat");
        let ClaimOutcome::Claimed { token, .. } = handle.cards.lock().unwrap().claim(&handle.state.lock().unwrap(), &request) else {
            panic!("{case}: the chat's own socket can claim {request}");
        };
        handle
            .commands
            .send(json!({"type":"approval_response","requestId":request,"_claimToken":token,"approved":true,"_allowRemember":true,"_fromUserSocket":true,"_answerBy":"ws"}))
            .await
            .unwrap();
        // The card ends only after whatever the answer records has been written.
        f.until("the card closed", |e| e["type"] == "approval_resolved" && e["requestId"] == request.as_str()).await;
        let rules = count("SELECT count(*) FROM approval_rules");
        let used = count("SELECT COALESCE(sum(use_count),0) FROM approval_rules");
        let tallies = count("SELECT count(*) FROM approval_pattern_tallies");
        if design {
            assert_eq!((rules, used, tallies), (i64::from(seeded), 0, 0), "{case}: a Design chat used, recorded or tallied");
        } else {
            assert_eq!((rules, tallies), (1, 1), "{case}: an ordinary chat no longer records");
        }
    }
}
