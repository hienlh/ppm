//! ppm/319: while a turn streams, a Claude thinking block's kind is known only once it has ended. The
//! chat then says, with an empty `thinking` event, what the text just streamed was and how long it took.
//! Through the chat actor and a scripted CLI; the signatures are made up, in the shape of the real ones.

use super::notify_done_tests::{message, rig_with};
use super::*;

const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, sys

THINKING = "CAISEgoMMAFCCHRoaW5raW5nGgJ4eSoDYWJj"
NARRATION = "CAISEwoNMAFCCW5hcnJhdGlvbhoCeHkqA2FiYw=="

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

sid, n = "", 0

def event(delta, parent):
    send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": parent,
          "event": {"type": "content_block_delta", "index": 0, "delta": delta}})

def block(text, signature, ms, parent=None):
    global n
    n += 1
    if text:
        half = len(text) // 2
        for piece in (text[:half], text[half:]):
            event({"type": "thinking_delta", "thinking": piece}, parent)
    event({"type": "signature_delta", "signature": signature}, parent)
    record = {"type": "assistant", "session_id": sid, "parent_tool_use_id": parent, "uuid": "a-%d" % n,
              "message": {"id": "msg_1", "role": "assistant",
                          "content": [{"type": "thinking", "thinking": text, "signature": signature}]}}
    if ms is not None:
        record["thinking_duration_ms"] = ms
    send(record)

def begin(kind):
    for piece in ({"type": "message_start", "message": {"id": "msg_%d" % n}},
                  {"type": "content_block_start", "index": 0, "content_block": {"type": kind}}):
        send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None, "event": piece})

for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": msg["request_id"], "response": {}}})
        continue
    if msg.get("type") != "user":
        continue
    sid = msg["session_id"]
    send({"type": "system", "subtype": "init", "session_id": sid, "mcp_servers": []})
    # A block the CLI gives up on to ask the API again: no record ever comes for it.
    begin("thinking")
    event({"type": "thinking_delta", "thinking": "half a thought"}, None)
    begin("thinking")
    block("weighing it", THINKING, None)
    # A sentence straight after plain thinking, with nothing between them.
    block("I will run the check.", NARRATION, 1)
    block("an older CLI says no duration", NARRATION, None)
    block("", THINKING, 700)
    block("unsigned", "c2ln", None)
    block("inside an agent", NARRATION, 1, "toolu_agent")
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "", "num_turns": 1})
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_block_that_ends_says_what_it_was() {
    let mut rig = rig_with(FAKE_CLI, message("go", true), |_| {}).await;
    let mut thinking = Vec::new();
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(20), rig.events.recv())
            .await
            .expect("a turn ends")
            .expect("events");
        assert!(!ev.to_string().contains("CAIS"), "a signature reached the browser: {ev}");
        if ev["type"] == "done" {
            break;
        }
        if ev["type"] == "thinking" {
            thinking.push(ev);
        }
    }
    // What was streamed, block by block, and the marks that close them.
    let mut pending = String::new();
    let mut closed = Vec::new();
    for ev in thinking.iter().filter(|e| e.get("parentToolUseId").is_none()) {
        let text = ev["content"].as_str().unwrap();
        if ev["end"] == true {
            assert_eq!(text, "", "a live mark carries no text: {ev}");
            closed.push((std::mem::take(&mut pending), ev.get("narration").cloned(), ev.get("ms").cloned()));
        } else {
            pending.push_str(text);
        }
    }
    let yes = Some(json!(true));
    assert_eq!(
        closed,
        vec![
            ("half a thought".to_owned(), None, None),
            ("weighing it".to_owned(), None, None),
            ("I will run the check.".to_owned(), yes.clone(), Some(json!(1))),
            ("an older CLI says no duration".to_owned(), yes, None),
            ("unsigned".to_owned(), None, None),
        ],
        "{thinking:?}"
    );
    assert_eq!(pending, "");
    // A subagent's records emit no thinking, so nothing marks one either.
    assert!(!thinking.iter().any(|e| e["parentToolUseId"] == "toolu_agent" && e["end"] == true), "{thinking:?}");
}
