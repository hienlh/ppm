//! Several queued messages as the one message they go out as (TS `mergeablePrefix` + `mergeEntries`,
//! `src/server/ws/chat-message-queue.ts`). Send now hands the model everything that waits, in order, as the Claude CLI
//! does with its own queue: a turn takes in every waiting prompt (`getTurnStartFoldCommands`), and the model reads them
//! as one user message whose parts are separated by a blank line.
//!
//! A stored message ends in its own blocks (voice hints, tasks, turn references, then a reply), and a block decodes only at the
//! end of a message, so the bodies are joined and the blocks written once more at the end. Where TS can drop something, this
//! keeps it by ending the batch instead (`docs/deviations.md`, ppm/65).
use serde_json::{json, Value};

use crate::assistant::full_mode::MessagePriority;
use crate::assistant::forward_blocks::decode_task_refs;
use crate::assistant::provenance::{decode_reply, encode_reply, DecodedReply};
use crate::speech::voice_hints::{decode_voice_hints, encode_voice_hints, own_voice_part, VoiceHints};
use crate::tab_tools::{decode_turn_refs, encode_turn_refs, TurnRef};

/// What one queued message holds, its blocks taken off.
struct Parts {
    body: String,
    refs: Vec<TurnRef>,
    hints: Option<VoiceHints>,
    voice: bool,
    reply: Option<DecodedReply>,
}

fn parts(msg: &Value) -> Parts {
    let (content, reply) = decode_reply(msg["content"].as_str().unwrap_or(""));
    let (after_refs, refs) = decode_turn_refs(content);
    // A task block is taken off and not written again: TS `mergeEntries` re-encodes the reply and turn references only.
    let (after_tasks, _tasks) = decode_task_refs(&after_refs);
    let (body, hints) = decode_voice_hints(after_tasks);
    Parts { voice: own_voice_part(body).is_some(), body: body.to_owned(), refs: refs.unwrap_or_default(), hints, reply }
}

/// The settings a turn runs with: messages that differ in any of them never share a turn (a native push would run under
/// the other's grant, as the steering loops already refuse).
fn turn_picks(msg: &Value) -> [&Value; 4] {
    [&msg["permissionMode"], &msg["model"], &msg["effort"], &msg["thinking"]]
}

/// A message that can go out inside another: one the person typed in a PPM tab, that is not a slash command, which
/// must stay the whole message for the provider to run it.
fn joinable(msg: &Value) -> bool {
    msg["_fromUserSocket"] == true
        && !msg["mediaPaths"].as_array().is_some_and(|paths| !paths.is_empty())
        && !msg["_extension"].is_string()
        && MessagePriority::of_message(msg) != Some(MessagePriority::Later)
        && !msg["content"].as_str().unwrap_or("").trim_start().starts_with('/')
}

fn refs_fit(refs: &[TurnRef]) -> bool {
    let mut seen = std::collections::HashSet::new();
    refs.len() <= crate::tab_tools::MAX_TURN_REFS && refs.iter().all(|r| seen.insert((&r.provider, &r.session, &r.turn)))
}

/// How many leading messages can go out as one: one reply, one valid set of turn references (TS), the same turn
/// settings, and a voice message only last. Never less than one.
pub(crate) fn mergeable_prefix(queue: &[&Value]) -> usize {
    let Some(first) = queue.first() else { return 0 };
    if !joinable(first) {
        return 1;
    }
    let mut replies = usize::from(!first["replyTo"].is_null());
    let first_parts = parts(first);
    let mut refs = first_parts.refs;
    let mut voice_before = first_parts.voice || first_parts.hints.is_some();
    for (i, msg) in queue.iter().enumerate().skip(1) {
        if !joinable(msg) || turn_picks(msg) != turn_picks(first) || voice_before {
            return i;
        }
        let p = parts(msg);
        replies += usize::from(!msg["replyTo"].is_null());
        refs.extend(p.refs);
        if replies > 1 || !refs_fit(&refs) {
            return i;
        }
        voice_before = p.voice || p.hints.is_some();
    }
    queue.len()
}

/// The messages as one, sent with the first one's settings: bodies joined by a blank line (TS `joinQueuedContent`), then
/// the last message's voice hints, every message's turn references and the one reply (TS `mergeEntries`); images and image paths in order. Pass what
/// [`mergeable_prefix`] allows.
pub(crate) fn merge(entries: &[Value], own_project: &str) -> Value {
    let [first, ..] = entries else { return Value::Null };
    if entries.len() == 1 {
        return first.clone();
    }
    let decoded: Vec<Parts> = entries.iter().map(parts).collect();
    let bodies: Vec<&str> = decoded.iter().map(|p| p.body.trim()).filter(|b| !b.is_empty()).collect();
    let mut content = bodies.join("\n\n");
    if let Some(hints) = decoded.last().and_then(|p| p.hints.as_ref()) {
        content = encode_voice_hints(&content, Some(hints)).unwrap_or(content);
    }
    let reply = decoded.iter().find_map(|p| p.reply.clone());
    let refs: Vec<TurnRef> = decoded.into_iter().flat_map(|p| p.refs).collect();
    if !refs.is_empty() {
        content = encode_turn_refs(&content, &refs, own_project);
    }
    if let Some(ref reply) = reply {
        content = encode_reply(&content, reply);
    }
    let concat = |key: &str| -> Value {
        let all: Vec<Value> = entries.iter().flat_map(|m| m[key].as_array().cloned().unwrap_or_default()).collect();
        if all.is_empty() { Value::Null } else { json!(all) }
    };
    let mut out = first.clone();
    out["content"] = json!(content);
    out["images"] = concat("images");
    out["imagePaths"] = concat("imagePaths");
    out["mediaPaths"] = concat("mediaPaths");
    out["replyTo"] = entries.iter().map(|m| &m["replyTo"]).find(|r| !r.is_null()).cloned().unwrap_or(Value::Null);
    out["turnRefs"] = if refs.is_empty() { Value::Null } else { crate::tab_tools::turn_refs_json(&refs) };
    // Every message's client id, so each sender's receipt, unread mark and turn binding still finds it.
    out["_mergedClientIds"] = json!(entries.iter().filter_map(|m| m["clientMessageId"].as_str()).collect::<Vec<_>>());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(content: &str) -> Value {
        json!({"type":"message","content":content,"queued":true,"permissionMode":"default","_fromUserSocket":true,"clientMessageId":content})
    }

    #[test]
    fn plain_messages_join_in_order_with_their_images() {
        let mut two = typed("two");
        two["images"] = json!([{"data":"AA","mediaType":"image/png"}]);
        let mut three = typed("three ");
        three["imagePaths"] = json!(["/tmp/x.png"]);
        let q = [typed("one"), two, three];
        assert_eq!(mergeable_prefix(&q.iter().collect::<Vec<_>>()), 3);
        let m = merge(&q, "proj");
        assert_eq!(m["content"], "one\n\ntwo\n\nthree");
        assert_eq!(m["images"], json!([{"data":"AA","mediaType":"image/png"}]));
        assert_eq!(m["imagePaths"], json!(["/tmp/x.png"]));
        assert_eq!(m["clientMessageId"], "one");
        assert_eq!(m["_mergedClientIds"], json!(["one", "two", "three "]));
        assert_eq!(m["permissionMode"], "default");
    }

    #[test]
    fn one_message_goes_as_it_is() {
        let q = [typed("only")];
        assert_eq!(merge(&q, "proj"), q[0]);
    }

    #[test]
    fn a_second_reply_a_mode_change_a_command_or_another_sender_starts_the_next_message() {
        let mut reply = typed("b");
        reply["replyTo"] = json!({"messageId":"m1"});
        let mut first_reply = typed("a");
        first_reply["replyTo"] = json!({"messageId":"m0"});
        assert_eq!(mergeable_prefix(&[&first_reply, &typed("x"), &reply]), 2);
        let mut plan = typed("p");
        plan["permissionMode"] = json!("plan");
        assert_eq!(mergeable_prefix(&[&typed("a"), &plan]), 1);
        assert_eq!(mergeable_prefix(&[&typed("a"), &typed("/compact")]), 1);
        assert_eq!(mergeable_prefix(&[&typed("/compact"), &typed("a")]), 1);
        let mut scheduled = typed("s");
        scheduled["_fromUserSocket"] = Value::Null;
        assert_eq!(mergeable_prefix(&[&typed("a"), &scheduled]), 1);
        let mut later = typed("l");
        later["priority"] = json!("later");
        assert_eq!(mergeable_prefix(&[&typed("a"), &later]), 1);
    }

    #[test]
    fn the_reply_of_any_message_rides_on_the_merged_one() {
        let mut b = typed("b");
        b["replyTo"] = json!({"messageId":"m1"});
        let m = merge(&[typed("a"), b], "proj");
        assert_eq!(m["replyTo"], json!({"messageId":"m1"}));
    }

    /// TS `mergeEntries` decodes every block and writes back the reply and turn references only: a task block is dropped,
    /// never left in the middle of the merged text (ppm/77).
    #[test]
    fn a_task_block_is_dropped_when_queued_messages_merge() {
        use crate::assistant::forward_blocks::{encode_task_refs, TaskReference};
        let task = TaskReference {
            task_id: "0f1e2d3c-4b5a-4968-8776-655443322110".into(),
            reference: "proj/1".into(),
            number: 1,
            project_name: "proj".into(),
            title: "Fix it".into(),
            status: "To do".into(),
            urgency: "later".into(),
            due: None,
            link: "http://localhost:8080/project/proj/task/0f1e2d3c-4b5a-4968-8776-655443322110".into(),
        };
        let mut a = typed("a");
        a["content"] = json!(encode_task_refs("a", &[task]).unwrap());
        let q = [a, typed("b")];
        assert_eq!(mergeable_prefix(&q.iter().collect::<Vec<_>>()), 2);
        assert_eq!(merge(&q, "proj")["content"], json!("a\n\nb"));
    }

    /// TS `mergeEntries`: the bodies are joined and the blocks written once at the end, the reply last (ppm/71).
    #[test]
    fn the_reply_block_of_a_queued_message_goes_once_at_the_end_of_the_merged_one() {
        use crate::assistant::provenance::{decode_reply, encode_reply, validate_reply};
        use crate::speech::voice_hints::{VoiceHintPair, VoiceHints};
        let raw = json!({"version":1,"sessionId":"s","providerId":"claude","messageId":"m1","role":"assistant","timestamp":"2026-12-08T11:55:00.000Z","quote":"q","truncated":false});
        let hints = VoiceHints { version: 1, misheard: vec![VoiceHintPair { heard: "bxq".into(), meant: "BXQ".into() }], close: vec![] };
        let mut a = typed("a");
        let mut b = typed("b");
        b["content"] = json!(encode_reply(&encode_voice_hints("b", Some(&hints)).unwrap(), &validate_reply(&raw).unwrap()));
        b["replyTo"] = raw.clone();
        a["content"] = json!("a");
        let q = [a, b];
        assert_eq!(mergeable_prefix(&q.iter().collect::<Vec<_>>()), 2);
        let m = merge(&q, "proj");
        let content = m["content"].as_str().unwrap();
        let (rest, reply) = decode_reply(content);
        assert_eq!(reply.map(|r| r.message_id), Some("m1".into()));
        assert_eq!(content.matches("<ppm-reply-v1>").count(), 1);
        let (body, kept) = decode_voice_hints(rest);
        assert_eq!((body, kept.is_some()), ("a\n\nb", true));
        assert_eq!(m["replyTo"], raw);
    }
}
