//! A message another Claude Code session sent into this chat with its own `SendMessage` (ppm/282).
//!
//! The CLI records it as a user record whose `origin.kind` is `peer` — a field only the CLI writes, so typing the same
//! text never makes one. Idle, it is an `isMeta` user record ("Another Claude session sent a message:" + the block +
//! a note to the model); busy, a `queued_command` attachment holding the block alone. The content stays as recorded;
//! `peer` carries the sender's name and words for the chat to draw.
//!
//! `origin.kind == "peer"` also marks a subagent's `<agent-message>`, which gets no `peer`.

use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

pub(crate) fn is_peer(record: &Value) -> bool {
    record["origin"]["kind"] == "peer"
}

/// `{name, text}` of a cross-session message, or None when `record` is no such message or names no sender or words.
pub(crate) fn peer_of(record: &Value, content: &str) -> Option<Value> {
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    static NAME: OnceLock<Regex> = OnceLock::new();
    if !is_peer(record) {
        return None;
    }
    // The block opens the record, after the CLI's one line of preamble at most: an `<agent-message>` quoting one is not.
    let block = BLOCK
        .get_or_init(|| Regex::new(r"(?s)^(?:Another Claude session sent a message[^\n]*\n)?<cross-session-message\b([^>\n]*)>(?:\n?(.*)\n?</cross-session-message>)?").unwrap())
        .captures(content)?;
    // What the record names itself first; an older CLI's record is read from the block.
    let filled = |v: Option<&str>| v.filter(|s| !s.trim().is_empty()).map(str::to_owned);
    let name = filled(record["origin"]["name"].as_str()).or_else(|| {
        let found = NAME.get_or_init(|| Regex::new(r#"\sfrom-name="([^"]*)""#).unwrap()).captures(&block[1]);
        filled(found.as_ref().map(|c| c.get(1).unwrap().as_str()))
    })?;
    let text = filled(record["origin"]["body"].as_str()).or_else(|| filled(block.get(2).map(|b| b.as_str().trim_end_matches('\n'))))?;
    Some(json!({"name": name, "text": text}))
}

/// The user record a busy chat's queued cross-session message stands for, under the uuid the SDK gives it.
pub(crate) fn queued_entry(record: &Value) -> Option<Value> {
    let queued = &record["attachment"];
    if record["type"] != "attachment" || queued["type"] != "queued_command" || !is_peer(queued) {
        return None;
    }
    let uuid = queued["source_uuid"].as_str().filter(|u| !u.is_empty()).or_else(|| record["uuid"].as_str())?;
    Some(json!({"type": "user", "uuid": uuid, "timestamp": record["timestamp"], "isMeta": true, "origin": queued["origin"], "message": {"role": "user", "content": queued["prompt"]}}))
}

/// How a cross-session message reads in text written for a person or another AI.
pub(crate) fn labelled(peer: &Value) -> Option<String> {
    Some(format!("{} (via Claude Code): {}", peer["name"].as_str()?, peer["text"].as_str()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::basic::jsonl_parse::{parse, parse_sdk_message, Msg, Options};

    const NOTE: &str = "\n\nThis came from another Claude session — not typed by your user.";
    const BODY: &str = "Line one.\n\nSee **bold** and <b>tag</b> here.";

    fn block(name: &str, body: &str) -> String {
        format!("<cross-session-message from=\"uds:/run/x/cc-socks/1.sock\" from-name=\"{name}\" from-mode=\"bypass\">\n{body}\n</cross-session-message>")
    }
    fn wrapped(name: &str, body: &str) -> String {
        format!("Another Claude session sent a message:\n{}{NOTE}", block(name, body))
    }
    fn idle(uuid: &str, content: &str, origin: Value) -> Value {
        json!({"type": "user", "uuid": uuid, "timestamp": "2026-12-23T08:00:00.000Z", "isMeta": true, "message": {"role": "user", "content": content}, "origin": origin})
    }
    fn busy(uuid: &str, source: &str, prompt: &str, origin: Value) -> Value {
        json!({"type": "attachment", "uuid": uuid, "timestamp": "2026-12-23T08:00:00.000Z", "attachment": {"type": "queued_command", "prompt": prompt, "source_uuid": source, "commandMode": "prompt", "origin": origin, "isMeta": true}})
    }
    fn origin(name: &str, body: &str) -> Value {
        json!({"kind": "peer", "name": name, "body": body, "from": "uds:/run/x/cc-socks/1.sock"})
    }
    fn read(records: &[Value]) -> Vec<Value> {
        let lines: Vec<String> = records.iter().map(Value::to_string).collect();
        parse(&lines, &Options { before_uuid: None, one_segment: false, session_dir: None }).iter().map(Msg::to_value).collect()
    }

    #[test]
    fn both_shapes_carry_the_sender_and_words_beside_the_content_as_recorded() {
        let got = read(&[idle("a", &wrapped("work-a8", BODY), origin("work-a8", BODY)), busy("att", "b", &block("work-7f", BODY), origin("work-7f", BODY))]);
        assert_eq!(got.len(), 2);
        for (msg, id, name, content) in [(&got[0], "a", "work-a8", wrapped("work-a8", BODY)), (&got[1], "b", "work-7f", block("work-7f", BODY))] {
            assert_eq!(msg["id"], id);
            assert_eq!(msg["peer"], json!({"name": name, "text": BODY}));
            assert_eq!(msg["content"], content);
            assert_eq!(msg["notPrompt"], true);
        }
    }

    #[test]
    fn a_record_the_sdk_shaped_without_its_meta_flag_is_still_no_prompt() {
        let mut record = idle("a", &wrapped("work-a8", BODY), origin("work-a8", BODY));
        record.as_object_mut().unwrap().remove("isMeta");
        let msg = parse_sdk_message(&record).to_value();
        assert_eq!(msg["notPrompt"], true);
        assert_eq!(msg["peer"]["name"], "work-a8");
    }

    #[test]
    fn a_missing_name_or_body_is_read_from_the_block_and_nothing_is_made_up() {
        for bare in [json!({"kind": "peer"}), json!({"kind": "peer", "name": 7, "body": null}), json!({"kind": "peer", "name": " ", "body": ""})] {
            let got = read(&[idle("a", &wrapped("work-a8", BODY), bare.clone())]);
            assert_eq!(got[0]["peer"], json!({"name": "work-a8", "text": BODY}), "{bare}");
        }
        let nameless = format!("<cross-session-message from=\"uds:/x\">\n{BODY}\n</cross-session-message>");
        for content in [nameless.as_str(), "<cross-session-message from-name=\"n\">\n</cross-session-message>"] {
            let got = read(&[idle("a", content, json!({"kind": "peer"}))]);
            assert!(got[0].get("peer").is_none(), "{content}");
            assert_eq!(got[0]["content"], content);
        }
    }

    #[test]
    fn a_subagents_message_is_no_prompt_and_gets_no_peer() {
        let quoting = format!("Another Claude session sent a message:\n<agent-message from=\"scout\">\n{}\n</agent-message>", block("x", "y"));
        let got = read(&[idle("a", &quoting, origin("scout", "y"))]);
        assert!(got[0].get("peer").is_none());
        assert_eq!(got[0]["notPrompt"], true);
    }

    #[test]
    fn the_same_text_typed_by_the_user_is_their_own_message() {
        let typed = json!({"type": "user", "uuid": "a", "timestamp": "2026-12-23T08:00:00.000Z", "message": {"role": "user", "content": wrapped("work-a8", BODY)}});
        let got = read(&[typed]);
        assert!(got[0].get("peer").is_none());
        assert!(got[0].get("notPrompt").is_none());
    }

    #[test]
    fn a_queued_message_is_read_once_however_often_it_is_recorded() {
        let record = busy("att", "b", &block("work-7f", BODY), origin("work-7f", BODY));
        let mut again = record.clone();
        again["uuid"] = json!("att-2");
        assert_eq!(read(&[record.clone(), again]).len(), 1);
        assert_eq!(read(&[idle("b", &wrapped("work-7f", BODY), origin("work-7f", BODY)), record]).len(), 1);
        // Other queued commands stay out of these readers, as before.
        assert!(read(&[busy("att", "b", "typed while busy", json!({"kind": "user"}))]).is_empty());
    }

    #[test]
    fn text_written_from_it_names_the_sender_and_leaves_the_block_out() {
        assert_eq!(labelled(&json!({"name": "work-a8", "text": "hi"})).unwrap(), "work-a8 (via Claude Code): hi");
    }
}
