//! What a tab joining a Claude chat is told while and after a turn runs (gaps.md G12 h and i), against a fake CLI:
//! - a turn goes `initializing` → `connecting` (a beat with the elapsed seconds every 5 s) → `thinking` at the CLI's
//!   first system frame → `streaming` at its first text, as TS's `startSessionConsumer` does;
//! - a chat this server holds greets with the turns it started (`turnBindings`) and, for Claude, whether its prompt cache
//!   is still warm (`promptCache`), from memory while it has a turn and from the `turn_usage` row after a restart.

use super::*;
use std::time::Duration;

/// A CLI that answers `initialize`, then reads a prompt: `LATE` makes it wait 5.6 s (a beat is due) before the system
/// `init` frame and 0.3 s more before its first word; any other prompt is answered at once, with no system frame at all.
/// Every result names its usage the way the CLI does, so the turn's token split is recorded.
const FAKE_CLAUDE: &str = r#"#!/usr/bin/python3
import json, sys, time

def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()

for line in sys.stdin:
    m = json.loads(line)
    if m.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})
        continue
    if m.get("type") != "user":
        continue
    sid = m["session_id"]
    content = m["message"]["content"]
    text = content if isinstance(content, str) else "".join(b.get("text", "") for b in content)
    if "LATE" in text:
        time.sleep(5.6)
        send({"type": "system", "subtype": "init", "session_id": sid, "mcp_servers": []})
        time.sleep(0.3)
    send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None,
          "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "hello"}}})
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-1",
          "message": {"id": "m-1", "role": "assistant", "model": "fake-model", "content": [{"type": "text", "text": "hello"}],
                      "usage": {"input_tokens": 10, "cache_read_input_tokens": 200, "cache_creation_input_tokens": 5, "output_tokens": 3,
                                "cache_creation": {"ephemeral_1h_input_tokens": 5, "ephemeral_5m_input_tokens": 0}}}})
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "hello", "num_turns": 1,
          "modelUsage": {"fake-model": {"inputTokens": 10, "cacheReadInputTokens": 200, "cacheCreationInputTokens": 5,
                                        "outputTokens": 3, "costUSD": 0.01, "contextWindow": 200000}}})
"#;

struct Fixture {
    _tmp: tempfile::TempDir,
    server: Server,
    sid: String,
    chat: DeliveryChat,
    events: broadcast::Receiver<Value>,
}

async fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let sid = crate::chat::sessions::insert_session(&db, "demo", "t", false).unwrap().0;
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-cli.py");
    crate::test_fake_script::write_fake_script(&cli, FAKE_CLAUDE);
    set_test_cli(&proj, cli.as_os_str());
    let chat = open_for_delivery_provider(server.clone(), "demo".into(), sid.clone(), "claude").await.unwrap();
    let events = chat.events();
    Fixture { _tmp: tmp, server, sid, chat, events }
}

impl Fixture {
    fn send(&self, content: &str, client: &str) {
        self.chat
            .submit(json!({"type":"message","content":content,"permissionMode":"bypassPermissions","clientMessageId":client,"_fromUserSocket":true}))
            .unwrap();
    }
    /// Every event up to and including the next one `done` matches.
    async fn until(&mut self, what: &str, mut done: impl FnMut(&Value) -> bool) -> Vec<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut seen = Vec::new();
        loop {
            let ev = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}; events {seen:?}"))
                .expect("events");
            seen.push(ev.clone());
            if done(&ev) {
                return seen;
            }
        }
    }
    async fn turn_over(&mut self) -> Vec<Value> {
        self.until("the turn's idle", |e| e["type"] == "phase_changed" && e["phase"] == "idle").await
    }
    /// What the greeting adds for a chat the server holds.
    async fn facts(&self) -> Value {
        let mut state = self.chat.state();
        add_entry_facts(&self.server, &self.chat.0, &mut state).await;
        state
    }
}

fn phases(events: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in events.iter().filter(|e| e["type"] == "phase_changed") {
        let p = e["phase"].as_str().unwrap().to_owned();
        if out.last() != Some(&p) {
            out.push(p);
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_connects_with_a_beat_until_the_cli_s_first_system_frame_and_only_then_thinks() {
    let mut f = fixture().await;
    f.send("LATE hello", "c-1");
    // Before the CLI has said anything the chat is `connecting`, for a tab opened now too.
    f.until("connecting", |e| e["type"] == "phase_changed" && e["phase"] == "connecting").await;
    assert_eq!(f.chat.state()["phase"], "connecting", "{}", f.chat.state());
    let beat = f.until("the first beat", |e| e["type"] == "phase_changed" && e["elapsed"].is_u64()).await;
    assert_eq!(beat.last().unwrap(), &json!({"type":"phase_changed","phase":"connecting","elapsed":5}), "{beat:?}");
    assert_eq!(f.chat.state()["phase"], "connecting", "a beat tells the time and changes nothing");
    let rest = f.turn_over().await;
    let all: Vec<Value> = beat.into_iter().chain(rest).collect();
    assert_eq!(phases(&all), ["connecting", "thinking", "streaming", "idle"], "{all:?}");
    assert!(
        all.iter().filter(|e| e["phase"] == "connecting" && e["elapsed"].is_u64()).count() == 1,
        "one beat, then the system frame ends them: {all:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cli_that_streams_before_any_system_frame_still_leaves_connecting() {
    let mut f = fixture().await;
    f.send("hello", "c-1");
    let all = f.turn_over().await;
    assert_eq!(phases(&all)[..2], ["initializing", "connecting"], "{all:?}");
    let seen = phases(&all);
    assert!(seen.contains(&"thinking".to_owned()) && seen.last().unwrap() == "idle", "{seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chat_with_a_finished_turn_greets_with_its_turns_and_its_prompt_cache() {
    let mut f = fixture().await;
    // Nothing yet: no turns, and a cache window but no write.
    let before = f.facts().await;
    assert_eq!(before["turnBindings"], json!([]));
    assert_eq!(before["promptCache"]["lastTurnEndedAt"], Value::Null);
    assert!(before["promptCache"]["ttlMs"].is_i64(), "{before}");

    f.send("hello", "c-1");
    f.turn_over().await;
    let after = f.facts().await;
    let bindings = after["turnBindings"].as_array().unwrap();
    assert_eq!(bindings.len(), 1, "{after}");
    assert_eq!(bindings[0]["clientMessageId"], "c-1");
    assert!(bindings[0]["turnId"].is_string());
    let cache = &after["promptCache"];
    assert_eq!(cache["ttlMs"], 3_600_000, "the window the API reported (1 h), not the credential's guess: {cache}");
    assert_eq!(cache["billedPrefixTokens"], 215, "{cache}");
    assert_eq!(cache["contextTokens"], 215, "the last call's own input side: {cache}");
    assert!(cache["lastTurnEndedAt"].as_i64().unwrap() > 0 && cache.get("compactedAt").is_none(), "{cache}");

    // The row the turn wrote answers for a chat the server holds no turn of (a restart).
    let db = crate::storage::open_known(&f.server.home, Some(f.server.db_id)).unwrap();
    let row = crate::chat::prompt_cache::read_persisted(&db, &f.sid).unwrap().expect("the turn's usage row");
    let revived = crate::chat::prompt_cache::snapshot(1, &crate::chat::prompt_cache::LastTurn::default(), Some(&row));
    assert_eq!(revived["ttlMs"], 3_600_000);
    assert_eq!(revived["billedPrefixTokens"], 215);
    assert_eq!(revived["contextTokens"], 215);
    assert!(revived["lastTurnEndedAt"].as_i64().unwrap() >= cache["lastTurnEndedAt"].as_i64().unwrap() / 1000 * 1000 - 1000, "{revived}");
}
