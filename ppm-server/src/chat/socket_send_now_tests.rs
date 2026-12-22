//! The queue and Stop as TS runs them, against fake Claude, Codex and Antigravity CLIs that write down every input the
//! model would read (`tests/e2e/fixtures/send-now-fake-*.py`):
//! - ppm/65: Send now hands the model every queued message at once, in order, each with its images (TS
//!   `sendQueueNow`), and leaves the queue empty on every device;
//! - ppm/49: a turn's end does the same with what PPM holds (TS `dispatchQueued`); a message typed during a Claude turn
//!   goes into the CLI at once, which reads it with the rest when the turn ends (TS `enqueueMessage`, native); a turn
//!   ends with `done` and then idle for the tabs already open, Codex included; a Stop in the middle of a turn ends it as
//!   TS does: `done` only on a Claude CLI that has not finished a turn yet, then idle (gaps.md G17).

use super::*;
use std::time::Duration;

/// Claude (stream-json) with the CLI's own queue: pushes during a turn wait and then run together.
const FAKE_CLAUDE: &str = include_str!("../../../tests/e2e/fixtures/send-now-fake-claude.py");

/// Codex app-server: `turn/start` holding `HOLD` stays open until `turn/interrupt`, `WAIT` ends after 1.5 s; every
/// `turn/start` and `turn/steer` input is written down. Writes nothing under any Codex home.
const FAKE_CODEX: &str = include_str!("../../../tests/e2e/fixtures/send-now-fake-codex.py");

/// Antigravity (ACP). A prompt holding `HOLD` is answered on `session/cancel` or when the next prompt arrives, `WAIT`
/// after 1.5 s.
const FAKE_AGY: &str = include_str!("../../../tests/e2e/fixtures/send-now-fake-agy.py");

/// cursor-agent (`-p … --output-format stream-json`): prints nothing and holds the turn open until it is killed.
const FAKE_CURSOR: &str = "#!/bin/sh\nexec sleep 60\n";

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

struct Fixture {
    _tmp: tempfile::TempDir,
    /// Held so the chat's weak handle on it stays good.
    server: Server,
    chat: DeliveryChat,
    events: broadcast::Receiver<Value>,
    other: broadcast::Receiver<Value>,
    cli_dir: PathBuf,
}

async fn fixture(provider: &str) -> Fixture {
    fixture_seeded(provider, |_, _| {}).await
}

/// [`fixture`] with rows `seed`ed before the chat opens, as a server that restarted finds them.
async fn fixture_seeded(provider: &str, seed: impl FnOnce(&rusqlite::Connection, &str)) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let sid = crate::chat::sessions::insert_session(&db, "demo", "t", provider == "codex").unwrap().0;
    if provider == "antigravity" || provider == "cursor" {
        db.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?1,?2)", rusqlite::params![sid, provider]).unwrap();
    }
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-cli.py");
    crate::test_fake_script::write_fake_script(&cli, &match provider { "codex" => FAKE_CODEX, "antigravity" => FAKE_AGY, "cursor" => FAKE_CURSOR, _ => FAKE_CLAUDE });
    set_test_cli(&proj, cli.as_os_str());
    seed(&db, &sid);
    let chat = open_for_delivery_provider(server.clone(), "demo".into(), sid, provider).await.unwrap();
    let (events, other) = (chat.events(), chat.events());
    Fixture { _tmp: tmp, server, chat, events, other, cli_dir }
}

impl Fixture {
    fn lines(&self, name: &str) -> Vec<Value> {
        std::fs::read_to_string(self.cli_dir.join(name))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    fn inputs(&self) -> Vec<Value> {
        self.lines("inputs.jsonl")
    }
    async fn until(&mut self, what: &str, done: impl FnMut(&Value) -> bool) -> Value {
        self.until_within(what, Duration::from_secs(30), done).await
    }
    async fn until_within(&mut self, what: &str, within: Duration, mut done: impl FnMut(&Value) -> bool) -> Value {
        let deadline = tokio::time::Instant::now() + within;
        let mut seen = Vec::new();
        loop {
            let ev = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}; events {seen:?}; inputs {:?}", self.inputs()))
                .expect("events");
            seen.push(format!("{} {}", ev["type"], ev.get("phase").or(ev.get("resultSubtype")).unwrap_or(&Value::Null)));
            if done(&ev) {
                return ev;
            }
        }
    }
    async fn until_inputs(&self, n: usize) {
        for _ in 0..300 {
            if self.inputs().len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the CLI got {} inputs, waited for {n}: {:?}; chat {}", self.inputs().len(), self.inputs(), self.chat.state());
    }
    fn send(&self, msg: Value) {
        self.chat.submit(msg).unwrap();
    }
    /// A running turn (`first` says how it ends), then three messages queued behind it as the composer queues them, the
    /// second with an image.
    async fn run_and_queue_three(&mut self, first: &str) {
        self.send(json!({"type":"message","content":first,"permissionMode":"bypassPermissions","clientMessageId":"c-first","_fromUserSocket":true}));
        self.until_inputs(1).await;
        for (i, n) in ["one", "two", "three"].iter().enumerate() {
            let mut msg = json!({"type":"message","content":format!("queued {n}"),"queued":true,"permissionMode":"bypassPermissions","clientMessageId":format!("c-{n}"),"_fromUserSocket":true});
            if i == 1 {
                msg["images"] = json!([{"data":PNG,"mediaType":"image/png"}]);
            }
            self.send(msg);
        }
        self.until("three queued", |e| e["type"] == "queue_state" && e["queue"].as_array().is_some_and(|q| q.len() == 3)).await;
    }
    /// Lets the chat settle, then checks that the model got the three messages as one input after the first, in order
    /// and with the image, and that every listener saw the queue empty.
    async fn assert_all_went_as_one(&mut self) {
        self.until_inputs(2).await;
        // Long enough for another turn to start if any message had been left behind.
        tokio::time::sleep(Duration::from_millis(2000)).await;
        let inputs = self.inputs();
        assert_eq!(inputs.len(), 2, "one input after the first carries every queued message: {inputs:?}");
        let text = inputs[1]["text"].as_str().unwrap();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s:?} is not in {text:?}"));
        assert!(at("queued one") < at("queued two") && at("queued two") < at("queued three"), "in order: {text:?}");
        assert_eq!(inputs[1]["images"], 1, "the second message's image goes along: {inputs:?}");
        let mut last = None;
        while let Ok(ev) = self.other.try_recv() {
            if ev["type"] == "queue_state" {
                last = Some(ev["queue"].clone());
            }
        }
        assert_eq!(last, Some(json!([])), "every device sees the queue empty");
        assert!(self.chat.state()["queue"].as_array().is_none_or(Vec::is_empty), "{}", self.chat.state());
    }
    /// After the next `done`, the tabs already open are told the chat is idle (TS `setPhase(idle)` after every `done`).
    async fn assert_done_then_idle(&mut self, what: &str) -> Value {
        let done = self.until(&format!("{what}: done"), |e| e["type"] == "done").await;
        self.until_within(&format!("{what}: idle after done"), Duration::from_secs(3), |e| {
            assert!(!(e["type"] == "phase_changed" && e["phase"] != "idle"), "{what}: the phase moved on before idle: {e}");
            e["type"] == "phase_changed" && e["phase"] == "idle"
        })
        .await;
        done
    }
}

/// Stop with three messages queued keeps them, held; Send now then sends all three in one turn.
async fn send_now_after_stop(provider: &str) {
    let mut f = fixture(provider).await;
    f.run_and_queue_three("HOLD first").await;
    f.send(json!({"type":"cancel","_fromUserSocket":true}));
    f.until("the stopped turn's end", |e| e["type"] == "done" || (e["type"] == "phase_changed" && e["phase"] == "idle")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(f.inputs().len(), 1, "a Stop sends nothing by itself");
    f.send(json!({"type":"queue_send_now","_fromUserSocket":true}));
    f.assert_all_went_as_one().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_send_now_after_stop_sends_every_held_message_in_one_turn() {
    send_now_after_stop("claude").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_send_now_after_stop_sends_every_held_message_in_one_turn() {
    send_now_after_stop("codex").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn antigravity_send_now_after_stop_sends_every_held_message_in_one_turn() {
    send_now_after_stop("antigravity").await;
}

/// ppm/81: TS `rememberTurnBinding` runs on every provider's `turn_started`, so `waitForTurnBinding` resolves when an
/// Antigravity turn begins. RS recorded the binding for Claude (and, since ppm/76, Codex) only: a delivery to an agy chat
/// waited out the whole 120 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn antigravity_turn_start_records_its_turn_binding() {
    let mut f = fixture("antigravity").await;
    let client = "session-p81-agy-binding";
    f.send(json!({"type":"message","content":"HOLD first","permissionMode":"bypassPermissions","clientMessageId":client,"_fromUserSocket":true}));
    f.until("the turn's start", |e| e["type"] == "turn_started" && e["clientMessageId"] == client).await;
    let started = tokio::time::Instant::now();
    assert!(crate::chat::turn_bindings::wait(client, Duration::from_secs(5)).await, "the agy turn was never bound");
    assert!(started.elapsed() < Duration::from_secs(2), "the binding came after {:?}", started.elapsed());
    f.send(json!({"type":"cancel","_fromUserSocket":true}));
}

/// ppm/103: as for Antigravity (ppm/81), TS `rememberTurnBinding` runs on a Cursor turn's `turn_started` too, so a
/// delivery to a Cursor chat is bound when its turn begins instead of waiting out the whole 120 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cursor_turn_start_records_its_turn_binding() {
    let mut f = fixture("cursor").await;
    let client = "session-p103-cursor-binding";
    f.send(json!({"type":"message","content":"HOLD first","permissionMode":"bypassPermissions","clientMessageId":client,"_fromUserSocket":true}));
    f.until("the turn's start", |e| e["type"] == "turn_started" && e["clientMessageId"] == client).await;
    let started = tokio::time::Instant::now();
    assert!(crate::chat::turn_bindings::wait(client, Duration::from_secs(5)).await, "the cursor turn was never bound");
    assert!(started.elapsed() < Duration::from_secs(2), "the binding came after {:?}", started.elapsed());
    f.send(json!({"type":"cancel","_fromUserSocket":true}));
}

/// Antigravity mid-turn: Send now hands every queued message to the running session at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn antigravity_send_now_mid_turn_sends_every_queued_message() {
    let mut f = fixture("antigravity").await;
    f.run_and_queue_three("HOLD first").await;
    f.send(json!({"type":"queue_send_now","_fromUserSocket":true}));
    f.assert_all_went_as_one().await;
}

/// ppm/49 (2): a turn that ends by itself with three messages held sends them as one, as Send now does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_turn_end_sends_every_held_message_in_one_turn() {
    let mut f = fixture("codex").await;
    f.run_and_queue_three("WAIT first").await;
    f.assert_all_went_as_one().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn antigravity_turn_end_sends_every_held_message_in_one_turn() {
    let mut f = fixture("antigravity").await;
    f.run_and_queue_three("WAIT first").await;
    f.assert_all_went_as_one().await;
}

/// ppm/49 (a): each message typed during a Claude turn goes into the CLI at once, marked to be read next with its queue
/// id, and the CLI reads all three together when the turn ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_messages_typed_during_a_turn_go_into_the_cli_at_once() {
    let mut f = fixture("claude").await;
    f.run_and_queue_three("WAIT first").await;
    f.assert_all_went_as_one().await;
    let pushed: Vec<Value> = f.lines("frames.jsonl").into_iter().filter(|fr| fr["text"].as_str().unwrap_or("").contains("queued")).collect();
    assert_eq!(pushed.len(), 3, "one push per message: {pushed:?}");
    for fr in &pushed {
        assert_eq!(fr["duringTurn"], true, "given to the CLI while the turn ran: {pushed:?}");
        assert_eq!(fr["priority"], "next", "{pushed:?}");
        assert!(fr["uuid"].is_string(), "pushed with its queue id: {pushed:?}");
    }
}

/// ppm/49 (1): every provider's turn end reaches the tabs already open as `done` and then idle.
async fn turn_end_tells_open_tabs_idle(provider: &str) {
    let mut f = fixture(provider).await;
    f.send(json!({"type":"message","content":"hello","permissionMode":"bypassPermissions","clientMessageId":"c-hello","_fromUserSocket":true}));
    f.assert_done_then_idle(provider).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_turn_end_tells_open_tabs_idle() {
    turn_end_tells_open_tabs_idle("codex").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn antigravity_turn_end_tells_open_tabs_idle() {
    turn_end_tells_open_tabs_idle("antigravity").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_turn_end_tells_open_tabs_idle() {
    turn_end_tells_open_tabs_idle("claude").await;
}

/// ppm/49 (b): a Stop in the middle of a turn ends it as TS does (gaps.md G17 b). TS's Claude stream yields a closing
/// `done` (no result) only while its CLI has not finished a turn (`!yieldedDone`); Codex and Antigravity close their
/// channel first, so no `done` reaches the chat. Idle follows either way.
async fn hold_then_stop(f: &mut Fixture, inputs_before: usize) {
    f.send(json!({"type":"message","content":"HOLD stop me","permissionMode":"bypassPermissions","clientMessageId":"c-hold","_fromUserSocket":true}));
    f.until_inputs(inputs_before + 1).await;
    f.send(json!({"type":"cancel","_fromUserSocket":true}));
}

/// Idle after the Stop, and no `done` before it or for a while after.
async fn assert_idle_without_done(f: &mut Fixture, what: &str) {
    f.until(&format!("{what}: idle"), |e| {
        assert!(e["type"] != "done", "{what}: a stopped turn sends no done: {e}");
        e["type"] == "phase_changed" && e["phase"] == "idle"
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    while let Ok(e) = f.events.try_recv() {
        assert!(e["type"] != "done", "{what}: no done after the Stop either: {e}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_stop_on_a_fresh_cli_sends_done() {
    let mut f = fixture("claude").await;
    hold_then_stop(&mut f, 0).await;
    let done = f.assert_done_then_idle("claude stopped").await;
    // The killed CLI never answered with a result.
    assert!(done["resultSubtype"].is_null(), "{done}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_stop_on_a_cli_that_finished_a_turn_sends_idle_alone() {
    let mut f = fixture("claude").await;
    f.send(json!({"type":"message","content":"hello","permissionMode":"bypassPermissions","clientMessageId":"c-hello","_fromUserSocket":true}));
    f.assert_done_then_idle("claude first turn").await;
    hold_then_stop(&mut f, 1).await;
    assert_idle_without_done(&mut f, "claude stopped on a kept CLI").await;
    let pids: Vec<_> = f.inputs().iter().map(|i| i["pid"].clone()).collect();
    assert_eq!(pids[0], pids[1], "the stopped turn ran on the CLI that finished the first one: {pids:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_stop_mid_turn_sends_idle_alone() {
    let mut f = fixture("codex").await;
    hold_then_stop(&mut f, 0).await;
    assert_idle_without_done(&mut f, "codex stopped").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn antigravity_stop_mid_turn_sends_idle_alone() {
    let mut f = fixture("antigravity").await;
    hold_then_stop(&mut f, 0).await;
    assert_idle_without_done(&mut f, "antigravity stopped").await;
}

/// ppm/84: Send now on a Claude turn with nothing to move to the background interrupts it; the turn ends (`done`, idle)
/// and the CLI starts on what was queued. From that moment the tabs show the AI working again, before the model says
/// anything (TS `queuedMessageStarted`: an idle phase becomes `thinking`), not an idle composer until its first token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_send_now_shows_thinking_as_soon_as_the_queued_turn_starts() {
    let mut f = fixture("claude").await;
    f.send(json!({"type":"message","content":"HOLD first","permissionMode":"bypassPermissions","clientMessageId":"c-first","_fromUserSocket":true}));
    f.until_inputs(1).await;
    f.send(json!({"type":"message","content":"SLOW queued one","queued":true,"permissionMode":"bypassPermissions","clientMessageId":"c-one","_fromUserSocket":true}));
    f.until("one queued", |e| e["type"] == "queue_state" && e["queue"].as_array().is_some_and(|q| q.len() == 1)).await;
    f.send(json!({"type":"queue_send_now","_fromUserSocket":true}));
    f.until("the interrupted turn's done", |e| e["type"] == "done").await;
    f.until("the queued message shown", |e| e["type"] == "user_message" && e["clientMessageId"] == "c-one").await;
    // The model is silent for 2 s: the phase has to move before its first word, not with it.
    f.until_within("thinking before the model's first output", Duration::from_millis(1000), |e| {
        assert!(!matches!(e["type"].as_str(), Some("text" | "done")), "the model spoke before the tabs saw the turn: {e}");
        e["type"] == "phase_changed" && e["phase"] == "thinking"
    })
    .await;
    assert_eq!(f.chat.state()["phase"], "thinking", "a tab opened now sees it too: {}", f.chat.state());
    f.assert_done_then_idle("the queued turn").await;
}

/// ppm/83 (review): Send now in a Claude turn, with two messages a Stop paused queued ahead of one already pushed into
/// the CLI, pushes each message into the CLI exactly once and loses none: the CLI is steered by queue id, never by a
/// position in the queue, which the paused entries ahead of the pushed one shift.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_send_now_mid_turn_pushes_each_paused_and_typed_message_once() {
    let mut f = fixture("claude").await;
    f.send(json!({"type":"message","content":"HOLD first","permissionMode":"bypassPermissions","clientMessageId":"c-first","_fromUserSocket":true}));
    f.until_inputs(1).await;
    let queued = |n: &str| json!({"type":"message","content":format!("queued {n}"),"queued":true,"permissionMode":"bypassPermissions","clientMessageId":format!("c-{n}"),"_fromUserSocket":true});
    f.send(queued("one"));
    f.send(queued("two"));
    f.until("two queued", |e| e["type"] == "queue_state" && e["queue"].as_array().is_some_and(|q| q.len() == 2)).await;
    f.send(json!({"type":"cancel","_fromUserSocket":true}));
    f.until("the stopped turn's end", |e| e["type"] == "phase_changed" && e["phase"] == "idle").await;
    // A new turn; the two the Stop paused stay held behind it.
    f.send(json!({"type":"message","content":"HOLD again","permissionMode":"bypassPermissions","clientMessageId":"c-again","_fromUserSocket":true}));
    f.until_inputs(2).await;
    f.send(queued("three"));
    f.until("three queued", |e| e["type"] == "queue_state" && e["queue"].as_array().is_some_and(|q| q.len() == 3)).await;
    let ids: Vec<String> = f.chat.state()["queue"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_owned()).collect();
    assert_eq!(ids.len(), 3, "{}", f.chat.state());
    for _ in 0..100 {
        if f.lines("frames.jsonl").iter().any(|fr| fr["text"] == "queued three") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    f.send(json!({"type":"queue_send_now","_fromUserSocket":true}));
    f.until_inputs(3).await;
    // Long enough for a message left behind, or pushed twice, to open another turn.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let frames = f.lines("frames.jsonl");
    let since = frames.iter().position(|fr| fr["text"] == "HOLD again").expect("the second turn's frame");
    let pushed: Vec<String> = frames[since..].iter().filter_map(|fr| fr["uuid"].as_str()).filter(|u| ids.iter().any(|i| i == u)).map(str::to_owned).collect();
    for id in &ids {
        assert_eq!(pushed.iter().filter(|u| *u == id).count(), 1, "each queued message is pushed once: ids {ids:?}, pushed {pushed:?}");
    }
    let inputs = f.inputs();
    assert_eq!(inputs.len(), 3, "the three go into one turn after the second: {inputs:?}");
    let text = inputs[2]["text"].as_str().unwrap();
    for n in ["one", "two", "three"] {
        assert_eq!(text.matches(&format!("queued {n}")).count(), 1, "{n} is read once: {text:?}");
    }
    assert!(f.chat.state()["queue"].as_array().is_none_or(Vec::is_empty), "nothing is left queued: {}", f.chat.state());
}

/// A message no tab typed (another chat's `send_to_session`, the PPM Assistant's, a card answer) that opens a turn is
/// shown on every device at once (TS `echoHandedOff`), as one leaving the queue already was: the manager chat used to
/// show only the reply. A message a tab typed is echoed to the others and not back to it (TS `echoUserMessage`'s
/// `except`), which the socket reads from `_exceptSocket`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_that_opens_a_turn_is_shown_on_every_device() {
    let mut f = fixture("claude").await;
    f.send(json!({"type":"message","content":"WAIT from another chat","permissionMode":"bypassPermissions","clientMessageId":"c-session"}));
    let echo = f.until("the other chat's message shown", |e| e["type"] == "user_message" && e["clientMessageId"] == "c-session").await;
    assert_eq!(echo["content"], "WAIT from another chat");
    assert!(echo.get("_exceptSocket").is_none(), "no device typed it, so every one draws it: {echo}");
    f.until("that turn's done", |e| e["type"] == "done").await;

    f.send(json!({"type":"message","content":"WAIT typed in a tab","permissionMode":"bypassPermissions","clientMessageId":"c-typed","_fromUserSocket":true,"_deviceSocket":7}));
    let echo = f.until("the typed message echoed", |e| e["type"] == "user_message" && e["clientMessageId"] == "c-typed").await;
    assert_eq!(echo["_exceptSocket"], 7, "the tab that typed it drew its own copy: {echo}");
}

const OUT_OF_CREDITS: &str = "Your workspace is out of credits.";

impl Fixture {
    fn db(&self) -> crate::storage::Db {
        crate::storage::open_known(&self.server.home, Some(self.server.db_id)).unwrap()
    }
    fn stored_stop(&self, sid: &str) -> Option<String> {
        use rusqlite::OptionalExtension;
        self.db().query_row("SELECT stop FROM chat_turn_stops WHERE id=?", [sid], |r| r.get(0)).optional().unwrap()
    }
    /// The titles of the notifications made so far (each goes into the feed before any channel).
    fn notified(&self) -> Vec<String> {
        let feed = crate::notifications::feed::list(&self.db(), Some(50.0), None).unwrap();
        feed["rows"].as_array().unwrap().iter().map(|r| r["title"].as_str().unwrap_or("").to_owned()).collect()
    }
    /// The turn that just succeeded shows, stores and notifies no earlier turn's stop.
    async fn assert_no_stop_left(&mut self, sid: &str) {
        for _ in 0..200 {
            if !self.notified().is_empty() && self.stored_stop(sid).is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let titles = self.notified();
        assert!(!titles.is_empty(), "the finished turn notifies");
        assert!(titles.iter().all(|t| !t.starts_with("Chat stopped")), "{titles:?}");
        assert!(self.chat.state()["turnStop"].is_null(), "{}", self.chat.state());
        assert_eq!(self.stored_stop(sid), None);
    }
}

fn hello(id: &str, content: &str) -> Value {
    json!({"type":"message","content":content,"permissionMode":"bypassPermissions","clientMessageId":id,"_fromUserSocket":true})
}

fn notify_at_once(db: &rusqlite::Connection) {
    crate::notifications::write(db, "notifications", &json!({"delay_seconds": 0})).unwrap();
}

/// A stop left by a turn days ago, a restart, then a turn that succeeds: "Chat completed", not "Chat stopped".
async fn stop_from_before_a_restart_is_forgotten(provider: &str) {
    let mut sid = String::new();
    let mut f = fixture_seeded(provider, |db, id| {
        notify_at_once(db);
        sid = id.to_owned();
        let stop = json!({"message": OUT_OF_CREDITS, "subtype": "success", "at": 1000}).to_string();
        db.execute("INSERT INTO chat_turn_stops VALUES (?1,?2)", rusqlite::params![id, stop]).unwrap();
    })
    .await;
    f.send(hello("c-hello", "hello"));
    f.assert_done_then_idle(provider).await;
    f.assert_no_stop_left(&sid).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_forgets_a_stop_from_before_a_restart() {
    stop_from_before_a_restart_is_forgotten("claude").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_forgets_a_stop_from_before_a_restart() {
    stop_from_before_a_restart_is_forgotten("codex").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn antigravity_forgets_a_stop_from_before_a_restart() {
    stop_from_before_a_restart_is_forgotten("antigravity").await;
}

/// A failed turn with a message waiting behind it: the queued message's turn succeeds and takes no stop from it.
async fn stop_of_the_turn_before_a_queued_one_is_forgotten(provider: &str) {
    let mut sid = String::new();
    let mut f = fixture_seeded(provider, |db, id| {
        notify_at_once(db);
        sid = id.to_owned();
    })
    .await;
    let _ports = crate::assistant::telegram::inbound::tests::PORTS_LOCK.lock().await;
    crate::assistant::chat_control::install(f.server.clone());
    let mut lifecycle = crate::assistant::telegram::ports::get().unwrap().lifecycle.subscribe();
    f.send(hello("c-first", "WAIT FAIL first"));
    f.until_inputs(1).await;
    let mut next = hello("c-next", "queued next");
    next["queued"] = json!(true);
    f.send(next);
    f.until("the failed turn's end", |e| e["type"] == "done").await;
    let done = f.until("the queued turn's end", |e| e["type"] == "done").await;
    f.assert_no_stop_left(&sid).await;
    // Codex names a turn's end by its thread, not by the chat.
    let ends = super::own_turn_tests::turn_ends(&mut lifecycle, done["sessionId"].as_str().unwrap());
    assert_eq!(ends.last(), Some(&(crate::assistant::telegram::ports::Outcome::Done, None)), "{ends:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_forgets_the_failed_turns_stop_when_the_queued_one_starts() {
    stop_of_the_turn_before_a_queued_one_is_forgotten("claude").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_forgets_the_failed_turns_stop_when_the_queued_one_starts() {
    stop_of_the_turn_before_a_queued_one_is_forgotten("codex").await;
}

/// The failure of the turn that just ended is still reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_a_turn_that_fails_still_says_chat_stopped() {
    let mut sid = String::new();
    let mut f = fixture_seeded("codex", |db, id| {
        notify_at_once(db);
        sid = id.to_owned();
    })
    .await;
    f.send(hello("c-first", "FAIL first"));
    f.until("the failed turn's end", |e| e["type"] == "done").await;
    for _ in 0..200 {
        if !f.notified().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(f.notified().iter().any(|t| t.starts_with("Chat stopped")), "{:?}", f.notified());
    assert!(f.stored_stop(&sid).is_some_and(|s| s.contains(OUT_OF_CREDITS)));
    assert!(!f.chat.state()["turnStop"].is_null());
}
