//! ppm/65: Send now hands the model every queued message at once, in order, each with its images (TS `sendQueueNow`, the
//! Claude CLI's own queue), and leaves the queue empty on every device. Run against fake Claude, Codex and Antigravity
//! CLIs that write down every user input they receive.

use super::*;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

/// Claude (stream-json). A message holding `HOLD` streams a little and waits for an interrupt (or the CLI being
/// killed); any other answers at once.
const FAKE_CLAUDE: &str = r#"#!/usr/bin/python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
def record(content):
    if isinstance(content, str):
        text, images = content, 0
    else:
        text = "\n".join(b.get("text", "") for b in content if b.get("type") == "text")
        images = sum(1 for b in content if b.get("type") == "image")
    with open(os.path.join(here, "inputs.jsonl"), "a") as f:
        f.write(json.dumps({"text": text, "images": images}) + "\n")
    return text
n = 0
holding = None
for line in sys.stdin:
    m = json.loads(line)
    if m.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})
        if m["request"].get("subtype") == "interrupt" and holding:
            send({"type": "result", "subtype": "error_during_execution", "session_id": holding, "is_error": True, "num_turns": 1})
            holding = None
        continue
    if m.get("type") != "user":
        continue
    n += 1
    sid = m["session_id"]
    text = record(m["message"]["content"])
    send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None,
          "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "answer %d" % n}}})
    if "HOLD" in text:
        holding = sid
        continue
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-%d" % n,
          "message": {"id": "m-%d" % n, "role": "assistant", "content": [{"type": "text", "text": "answer %d" % n}]}})
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "answer %d" % n, "num_turns": 1})
"#;

/// Codex app-server: `turn/start` holding `HOLD` stays open until `turn/interrupt`; every `turn/start` and `turn/steer`
/// input is written down. Writes nothing under any Codex home.
const FAKE_CODEX: &str = include_str!("../../../tests/e2e/fixtures/send-now-fake-codex.py");

/// Antigravity (ACP). A prompt holding `HOLD` is answered on `session/cancel`, or when the next prompt arrives.
const FAKE_AGY: &str = include_str!("../../../tests/e2e/fixtures/send-now-fake-agy.py");

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

struct Fixture {
    _tmp: tempfile::TempDir,
    chat: DeliveryChat,
    events: broadcast::Receiver<Value>,
    other: broadcast::Receiver<Value>,
    cli_dir: PathBuf,
}

async fn fixture(provider: &str) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let sid = crate::chat::sessions::insert_session(&db, "demo", "t", provider == "codex").unwrap().0;
    if provider == "antigravity" {
        db.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?1,'antigravity')", [&sid]).unwrap();
    }
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-cli.py");
    std::fs::write(&cli, match provider { "codex" => FAKE_CODEX, "antigravity" => FAKE_AGY, _ => FAKE_CLAUDE }).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    set_test_cli(&proj, cli.as_os_str());
    let chat = open_for_delivery_provider(server, "demo".into(), sid, provider).await.unwrap();
    let (events, other) = (chat.events(), chat.events());
    Fixture { _tmp: tmp, chat, events, other, cli_dir }
}

impl Fixture {
    fn inputs(&self) -> Vec<Value> {
        std::fs::read_to_string(self.cli_dir.join("inputs.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    async fn until(&mut self, what: &str, mut done: impl FnMut(&Value) -> bool) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut seen = Vec::new();
        loop {
            let requests = std::fs::read_to_string(self.cli_dir.join("requests.log")).unwrap_or_default();
            let ev = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}; events {seen:?}; the CLI was asked {requests:?}"))
                .expect("events");
            seen.push(format!("{} {}", ev["type"], ev.get("phase").or(ev.get("message")).unwrap_or(&Value::Null)));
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
        let requests = std::fs::read_to_string(self.cli_dir.join("requests.log")).unwrap_or_default();
        panic!("the CLI got {} inputs, waited for {n}: {:?}; it was asked {requests:?}; chat {}", self.inputs().len(), self.inputs(), self.chat.state());
    }
    fn send(&self, msg: Value) {
        self.chat.submit(msg).unwrap();
    }
    /// A running turn that waits, then three messages queued behind it, the second with an image.
    async fn hold_and_queue_three(&mut self) {
        self.send(json!({"type":"message","content":"HOLD first","permissionMode":"bypassPermissions","clientMessageId":"c-first","_fromUserSocket":true}));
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
    /// Lets the chat settle, then checks that the CLI got the three messages as one input after the first, in order and
    /// with the image, and that every listener saw the queue empty.
    async fn assert_all_went_as_one(&mut self) {
        self.until_inputs(2).await;
        // Long enough for a second turn to start if any message had been left behind.
        tokio::time::sleep(Duration::from_millis(1500)).await;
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
}

/// Stop with three messages queued keeps them, held; Send now then sends all three in one turn.
async fn send_now_after_stop(provider: &str) {
    let mut f = fixture(provider).await;
    f.hold_and_queue_three().await;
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

/// Antigravity mid-turn: Send now hands every queued message to the running session at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn antigravity_send_now_mid_turn_sends_every_queued_message() {
    let mut f = fixture("antigravity").await;
    f.hold_and_queue_three().await;
    f.send(json!({"type":"queue_send_now","_fromUserSocket":true}));
    f.assert_all_went_as_one().await;
}
