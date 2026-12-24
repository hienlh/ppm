//! ppm/319: a Claude thinking block says in its signature whether it is reasoning or a sentence for
//! the user ("narration"). History tells the browser which, and how long it took, and never sends the
//! signature itself. The signatures below are made up, in the shape of the real ones.

use super::*;

const THINKING: &str = "CAISEgoMMAFCCHRoaW5raW5nGgJ4eSoDYWJj";
const NARRATION: &str = "CAISEwoNMAFCCW5hcnJhdGlvbhoCeHkqA2FiYw==";

fn record(uuid: &str, text: &str, signature: Option<&str>, ms: Option<u64>) -> String {
    let mut block = json!({"type": "thinking", "thinking": text});
    if let Some(signature) = signature {
        block["signature"] = json!(signature);
    }
    let mut entry = json!({"type": "assistant", "uuid": uuid, "timestamp": "2026-12-24T00:00:00.000Z",
        "message": {"id": "msg_1", "role": "assistant", "content": [block]}});
    if let Some(ms) = ms {
        entry["thinkingDurationMs"] = json!(ms);
    }
    entry.to_string()
}

fn thinking_events(lines: &[String]) -> Vec<Value> {
    let opts = Options { before_uuid: None, one_segment: false, session_dir: None };
    let events: Vec<Value> = parse(lines, &opts).into_iter().flat_map(|m| m.events.unwrap_or_default()).collect();
    assert!(
        !serde_json::to_string(&events).unwrap().contains("CAIS"),
        "a signature reached the browser's events"
    );
    events.into_iter().filter(|e| e["type"] == "thinking").collect()
}

#[test]
fn reasoning_and_a_sentence_for_the_user_are_told_apart() {
    let events = thinking_events(&[
        record("a", "weighing it", Some(THINKING), Some(2400)),
        record("b", "I will run the check.", Some(NARRATION), Some(1)),
    ]);
    assert_eq!(events.len(), 2);
    assert_eq!((&events[0]["end"], &events[0]["ms"]), (&json!(true), &json!(2400)));
    assert!(events[0].get("narration").is_none(), "{}", events[0]);
    assert_eq!(events[1]["narration"], json!(true));
    assert_eq!(events[1]["content"], json!("I will run the check."));
}

#[test]
fn an_older_record_with_no_duration_gets_none_invented() {
    let events = thinking_events(&[record("a", "I will run the check.", Some(NARRATION), None)]);
    assert_eq!(events[0]["narration"], json!(true));
    assert!(events[0].get("ms").is_none(), "{}", events[0]);
}

#[test]
fn a_block_with_no_readable_signature_keeps_todays_shape() {
    for signature in [None, Some("c2ln"), Some("not base64 !"), Some("")] {
        let events = thinking_events(&[record("a", "weighing it", signature, None)]);
        assert_eq!(events[0], json!({"type": "thinking", "content": "weighing it", "end": true}), "{signature:?}");
    }
}

#[test]
fn an_empty_block_is_not_marked() {
    // A mark with no text would close whatever the browser holds open before it.
    for signature in [THINKING, NARRATION] {
        for event in thinking_events(&[record("a", "", Some(signature), Some(900))]) {
            assert_eq!(event, json!({"type": "thinking", "content": ""}));
        }
    }
}
