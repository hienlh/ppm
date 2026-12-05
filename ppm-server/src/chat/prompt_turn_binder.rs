//! Which browser message each Claude turn was opened by: TS `PromptTurnBinder`
//! (`src/providers/claude-prompt-turn-binder.ts`), used with `ai.claude_sdk_host` on (design step 5).
//!
//! The CLI's `UserPromptSubmit` hook fires once per prompt it starts a turn for, and its `prompt_id` is the
//! `promptId` the transcript records on that prompt, the turn id the turn index uses. The hook does not say which of
//! PPM's pushed messages it is about, and a message queued behind a running turn is submitted long after it was
//! pushed. So every push is remembered with its text and the browser's id, and the hook's `prompt` text picks the
//! oldest pending push that matches it. Prompts no browser sent (a task notification, the CLI's own continuation,
//! PPM's retry nudge) match nothing and announce nothing.

use std::collections::HashMap;
use std::sync::Mutex;

/// Pushes remembered per session; older ones beyond this are dropped unbound (TS `MAX_PENDING`).
const MAX_PENDING: usize = 32;

#[derive(Clone, Debug, PartialEq)]
struct Pending {
    text: String,
    client_message_id: Option<String>,
}

/// One binder per server, keyed by session, as TS keeps one per provider.
static PENDING: Mutex<Option<HashMap<String, Vec<Pending>>>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut HashMap<String, Vec<Pending>>) -> T) -> T {
    let mut guard = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(guard.get_or_insert_with(HashMap::new))
}

/// TS `normalize`: `stripSharedContext(text).trim()`, with JavaScript's whitespace.
fn normalize(text: &str) -> String {
    crate::basic::appearance::js_trim(&crate::basic::turns::strip_shared_context(text)).to_owned()
}

/// What the CLI is given as a user frame's prompt: its string content, or the text of its text blocks (TS registers
/// `modelInput`, the text an image message carries beside its images).
pub(crate) fn frame_text(frame: &serde_json::Value) -> String {
    let content = &frame["message"]["content"];
    match content {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A message was pushed to the CLI for `session` (TS `register`).
pub(crate) fn register(session: &str, text: &str, client_message_id: Option<&str>) {
    with(|map| {
        let list = map.entry(session.to_owned()).or_default();
        // An empty id is no id: TS's `clientMessageId ? { clientMessageId } : {}`.
        let client_message_id = client_message_id.filter(|c| !c.is_empty()).map(str::to_owned);
        list.push(Pending { text: normalize(text), client_message_id });
        if list.len() > MAX_PENDING {
            let over = list.len() - MAX_PENDING;
            list.drain(..over);
        }
    });
}

/// The CLI submitted a prompt: the `(turnId, clientMessageId)` to announce, or `None` when the prompt is not one PPM
/// pushed or carries no usable id. The oldest matching push wins (TS `bind`).
pub(crate) fn bind(session: &str, prompt_id: &serde_json::Value, prompt: &serde_json::Value) -> Option<(String, Option<String>)> {
    let (Some(prompt_id), Some(prompt)) = (prompt_id.as_str(), prompt.as_str()) else { return None };
    // TS `TURN_ID_RE`.
    static TURN_ID: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    if !TURN_ID.get_or_init(|| regex::Regex::new(r"^(u:)?[A-Za-z0-9-]{8,64}$").expect("pattern")).is_match(prompt_id) {
        return None;
    }
    with(|map| {
        let list = map.get(session).filter(|l| !l.is_empty())?;
        let text = normalize(prompt);
        // The CLI may append pasted content to what was typed; the push is still where it starts.
        let at = list
            .iter()
            .position(|p| p.text == text)
            .or_else(|| list.iter().position(|p| !p.text.is_empty() && text.starts_with(&p.text)))?;
        let found = list[at].clone();
        // Re-sends of the same browser message became this one turn and go with it. Everything else stays: a `now`
        // message can be submitted ahead of older ones, and the same words sent twice are two messages.
        let rest: Vec<Pending> = list.iter().enumerate().filter(|(i, p)| *i != at && **p != found).map(|(_, p)| p.clone()).collect();
        if rest.is_empty() {
            map.remove(session);
        } else {
            map.insert(session.to_owned(), rest);
        }
        Some((prompt_id.to_owned(), found.client_message_id))
    })
}

/// Whether the push sent under `client_message_id` still waits for the CLI to submit it (TS `has`; Rust's queue
/// answers `isMessageQueued` itself, so only the tests ask).
#[cfg(test)]
fn has(session: &str, client_message_id: &str) -> bool {
    with(|map| map.get(session).is_some_and(|l| l.iter().any(|p| p.client_message_id.as_deref() == Some(client_message_id))))
}

/// The session's CLI is gone with its queue: pushes it never submitted will not open a turn (TS `forget`).
pub(crate) fn forget(session: &str) {
    with(|map| {
        map.remove(session);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "0b1e6f7a-1111-4222-8333-444455556666";

    #[test]
    fn the_hook_names_the_oldest_matching_push_and_ignores_prompts_ppm_did_not_send() {
        let s = "binder-a";
        register(s, "<ppm-shared-context>\nrules\n</ppm-shared-context>\n\n  hello  ", Some("c1"));
        register(s, "hello", Some("c2"));
        assert_eq!(bind(s, &json!(ID), &json!("Continue from where you left off.")), None, "a nudge matches nothing");
        assert_eq!(bind(s, &json!("bad id!"), &json!("hello")), None, "an unusable id binds nothing");
        assert_eq!(bind(s, &json!(ID), &json!(null)), None);
        assert_eq!(bind(s, &json!(ID), &json!("hello")), Some((ID.to_owned(), Some("c1".to_owned()))));
        assert!(has(s, "c2"));
        // Pasted content appended by the CLI still binds by prefix.
        assert_eq!(bind(s, &json!(ID), &json!("hello\n[Pasted text #1]")), Some((ID.to_owned(), Some("c2".to_owned()))));
        assert!(!has(s, "c2"));
        assert_eq!(bind(s, &json!(ID), &json!("hello")), None, "each push binds once");
    }

    #[test]
    fn a_resend_goes_with_its_turn_the_same_words_twice_are_two_and_forget_drops_all() {
        let s = "binder-b";
        register(s, "again", Some("c1"));
        register(s, "again", Some("c1"));
        register(s, "again", Some("c2"));
        assert_eq!(bind(s, &json!(ID), &json!("again")).unwrap().1.as_deref(), Some("c1"));
        assert!(has(s, "c2") && !has(s, "c1"), "the re-send of c1 went with its turn, c2 stays");
        forget(s);
        assert!(!has(s, "c2"));
        assert_eq!(bind(s, &json!(ID), &json!("again")), None);
    }

    #[test]
    fn at_most_32_pushes_are_kept_and_an_image_message_registers_its_text() {
        let s = "binder-c";
        for n in 0..40 {
            register(s, &format!("m{n}"), Some(&format!("c{n}")));
        }
        assert!(!has(s, "c7") && has(s, "c8") && has(s, "c39"));
        forget(s);
        let frame = json!({"message": {"content": [{"type": "image", "source": {}}, {"type": "text", "text": "look"}]}});
        assert_eq!(frame_text(&frame), "look");
        assert_eq!(frame_text(&json!({"message": {"content": "plain"}})), "plain");
    }
}
