//! ppm/206: the API refuses an image, the CLI takes it out of the conversation by itself and answers. The chat used to show
//! "Invalid request sent to the API." in red over a good answer and end the turn as an error. The frames are those of the
//! real CLI 2.1.354 against an API that refuses the image; a turn that gets no answer must still end in error.

use super::notify_done_tests::{message, rig_with, Rig};
use super::*;

const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, sys

WORDS = "API Error: an image in the conversation could not be processed and was removed. Re-read the file with a different approach if you still need it."

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": msg["request_id"], "response": {}}})
        continue
    if msg.get("type") != "user":
        continue
    sid, text = msg["session_id"], json.dumps(msg["message"]["content"])
    def failed(error, words, stop, parent=None, **more):
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": parent, "uuid": "e-" + stop, "error": error, "is_api_error_message": True,
              "message": {"model": "<synthetic>", "role": "assistant", "stop_reason": stop, "content": [{"type": "text", "text": words}]}, **more})
    def removed(stop, parent=None):
        failed("invalid_request", WORDS, stop, parent, api_error="media_removed", api_error_params={"media": "image", "media_reason": "unprocessable"})
    def answer():
        send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None, "uuid": "s-1",
              "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "the answer"}}})
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-1",
              "message": {"role": "assistant", "content": [{"type": "text", "text": "the answer"}]}})
    def result(is_error, reason):
        send({"type": "result", "subtype": "success", "session_id": sid, "is_error": is_error, "terminal_reason": reason, "num_turns": 1, "result": ""})
    if "@@recovered@@" in text:
        removed("tool_use")
        answer()
        result(False, "completed")
    elif "@@subagent@@" in text:
        # A subagent's image: its own turn's to deal with, whatever comes after.
        answer()
        removed("tool_use", "toolu_agent")
        result(False, "completed")
    elif "@@given-up@@" in text:
        removed("stop_sequence")
        result(True, "image_error")
    elif "@@refused-again@@" in text:
        removed("tool_use")
        failed("billing_error", "API Error: 400 out of credits", "stop_sequence")
        result(True, "api_error")
    elif "@@removed-then-nothing@@" in text:
        removed("tool_use")
        result(False, "completed")
    else:
        answer()
        result(False, "completed")
"#;

const WORDS: &str = "API Error: an image in the conversation could not be processed and was removed. Re-read the file with a different approach if you still need it.";

const NOTICE: &str = "status:An image could not be processed and was removed. Answering without it...";

/// The turn's own text, status and error lines, then how it ended.
async fn turn(rig: &mut Rig) -> Vec<String> {
    let mut out = Vec::new();
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(20), rig.events.recv()).await.expect("the turn ends").unwrap();
        match ev["type"].as_str() {
            Some("status_update") if ev["phase"] == "retrying" => out.push(format!("status:{}", ev["message"].as_str().unwrap_or(""))),
            Some("text") if ev["parentToolUseId"].is_null() => out.push(format!("text:{}", ev["content"].as_str().unwrap_or(""))),
            Some("error") => out.push(format!("error:{}", ev["message"].as_str().unwrap_or(""))),
            Some("done") => {
                out.push(format!("done:{}", ev["resultSubtype"].as_str().unwrap_or("")));
                return out;
            }
            _ => {}
        }
    }
}

async fn first_turn(token: &str) -> (Rig, Vec<String>) {
    let mut rig = rig_with(FAKE_CLI, message(token, true), |_| {}).await;
    let seen = turn(&mut rig).await;
    (rig, seen)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_image_the_cli_removed_before_it_answered_is_no_error() {
    let (rig, seen) = first_turn("@@recovered@@").await;
    assert_eq!(seen, [NOTICE, "text:the answer", "done:success"]);
    rig.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subagents_removed_image_does_not_touch_the_turn() {
    let (rig, seen) = first_turn("@@subagent@@").await;
    assert_eq!(seen, ["text:the answer", "done:success"]);
    rig.task.abort();
}

/// The next turn starts clean after each.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_image_refused_for_good_still_ends_in_error_with_the_clis_words() {
    let (mut rig, seen) = first_turn("@@given-up@@").await;
    assert_eq!(seen, [format!("error:{WORDS}"), "done:error_during_execution".into()]);
    rig.commands.send(message("go on", true)).await.unwrap();
    assert_eq!(turn(&mut rig).await, ["text:the answer", "done:success"]);
    rig.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_refused_again_after_the_image_went_shows_that_error_only() {
    let (rig, seen) = first_turn("@@refused-again@@").await;
    assert_eq!(seen, [NOTICE, "error:Billing error on this account. Check your subscription status.", "done:error_during_execution"]);
    rig.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_with_no_answer_after_the_image_went_ends_in_error() {
    let (mut rig, seen) = first_turn("@@removed-then-nothing@@").await;
    assert_eq!(seen, [NOTICE.to_owned(), format!("error:{WORDS}"), "done:error_during_execution".into()]);
    rig.commands.send(message("go on", true)).await.unwrap();
    assert_eq!(turn(&mut rig).await, ["text:the answer", "done:success"]);
    rig.task.abort();
}
