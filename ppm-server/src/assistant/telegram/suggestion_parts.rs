//! The parts of the Telegram next-message suggestion that need no state (TS `assistant-telegram-suggestion-parts.ts`):
//! the button's label, the line a press leaves in the chat, taking one button off a message, and whether a pressed
//! suggestion may still be sent. The button's life is `suggestion_button.rs`.
use super::{
    client::Client,
    ports::Live,
    redact::redact_for_telegram,
    send_queue::{Outcome, Task},
};
use crate::notifications::escape_html;
use serde_json::{json, Value};
use std::sync::Arc;

/// The longest button label; Telegram shows about this much on a phone before cutting it itself.
pub const SUGGESTION_LABEL_MAX: usize = 60;
pub const SUGGESTION_OUT_OF_DATE: &str = "This suggestion is out of date.";
pub const SUGGESTION_SENT: &str = "Sent.";

/// The suggestion under an Assistant answer, pressed: `text` goes to `session_id` as the user's next message, unless the
/// chat has moved on since `suggestion_id` was offered for `turn_id`.
#[derive(Clone, Debug, PartialEq)]
pub struct SuggestionPress {
    pub session_id: String,
    pub suggestion_id: String,
    pub turn_id: Option<String>,
    pub text: String,
}

/// One line: secrets out, every run of whitespace a single space, trimmed; as code points.
fn one_line(text: &str) -> Vec<char> {
    let redacted = redact_for_telegram(text);
    let joined = redacted.split(crate::suggestions::prompt::js_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    joined.chars().collect()
}

/// Whether the whole suggestion fits on its button, so what is pressed is what is sent.
pub fn suggestion_fits_label(text: &str) -> bool {
    one_line(text).len() <= SUGGESTION_LABEL_MAX
}

/// The suggestion as a one-line button label of at most [`SUGGESTION_LABEL_MAX`] characters.
pub fn suggestion_label(text: &str) -> String {
    let chars = one_line(text);
    if chars.len() <= SUGGESTION_LABEL_MAX {
        return chars.into_iter().collect();
    }
    let head: String = chars[..SUGGESTION_LABEL_MAX - 1].iter().collect();
    format!("{}…", crate::basic::appearance::js_trim(&head))
}

/// The line that shows on Telegram what a press sent, as a typed message would show itself.
pub fn suggestion_echo_html(text: &str) -> String {
    format!("↳ {}", escape_html(&redact_for_telegram(text)))
}

/// `rows` without any row holding the button `data` stands for; None when nothing is left.
pub fn without_button(rows: Option<&Vec<Value>>, data: Option<&str>) -> Option<Value> {
    let kept: Vec<Value> = rows
        .into_iter()
        .flatten()
        .filter(|row| !row.as_array().is_some_and(|row| row.iter().any(|b| data.is_some() && b["callback_data"].as_str() == data)))
        .cloned()
        .collect();
    (!kept.is_empty()).then(|| json!({"inline_keyboard": kept}))
}

/// A task setting a message's buttons; keyed per message, so a removal queued behind an attach replaces it.
pub fn markup_task(chat_id: &str, message_id: i64, markup: Option<Value>, label: &str, final_: bool) -> Task {
    let chat = chat_id.to_owned();
    Task {
        key: Some(format!("suggestion:{chat_id}:{message_id}")),
        final_,
        label: label.into(),
        run: Arc::new(move |client: Arc<Client>| {
            let (chat, markup) = (chat.clone(), markup.clone());
            Box::pin(async move {
                match client.edit_message_reply_markup(&chat, message_id, markup.as_ref()).await {
                    Ok(_) => Outcome::Done,
                    // "Not modified" counts as done: a removal racing the press's own is fine.
                    Err(f) if f.description.contains("message is not modified") => Outcome::Done,
                    Err(f) => Outcome::Failed(format!("{} {}", f.error_code.map(|c| c.to_string()).unwrap_or_default(), f.description)),
                }
            })
        }),
        on_dropped: None,
    }
}

/// What a press asks of the suggestion service.
pub trait PressService: Send + Sync {
    /// The id of the suggestion shown for the chat now, if any.
    fn current_id(&self, session_id: &str) -> Option<String>;
    /// The person took this suggestion (the back-off resets).
    fn used(&self, suggestion_id: &str);
    /// Whether two ids name one chat (a provider may have renamed it since).
    fn same_session(&self, a: &str, b: &str) -> bool;
}

/// Whether a pressed suggestion may no longer be sent: the chat is running, the chat talks to another session now, a
/// newer turn opened, or the suggestion is no longer the one shown (withdrawn, replaced, or PPM restarted).
pub fn suggestion_stale(press: &SuggestionPress, bound_session_id: Option<&str>, service: Option<&dyn PressService>, live: Option<&Live>) -> bool {
    let (Some(service), Some(bound)) = (service, bound_session_id) else { return true };
    if bound != press.session_id && !service.same_session(bound, &press.session_id) {
        return true;
    }
    if live.is_some_and(|l| l.running) {
        return true;
    }
    if let (Some(asked), Some(now)) = (&press.turn_id, live.and_then(|l| l.turn_id.as_ref())) {
        if asked != now {
            return true;
        }
    }
    service.current_id(&press.session_id).as_deref() != Some(press.suggestion_id.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_one_line_at_most_60_characters_cut_with_an_ellipsis() {
        assert_eq!(suggestion_label("Ship it"), "Ship it");
        let long = suggestion_label("Please also update the changelog for this release and the docs");
        assert_eq!(long.chars().count(), SUGGESTION_LABEL_MAX);
        assert!(long.ends_with('…'));
        assert_eq!(suggestion_label("two\nlines"), "two lines");
        assert!(suggestion_fits_label("Please also update the changelog for this release"));
        assert!(!suggestion_fits_label(&"x".repeat(61)));
    }

    #[test]
    fn a_button_is_removed_alone_keeping_the_message_s_other_buttons() {
        let rows = vec![json!([{"text": "Open", "callback_data": "a:x"}]), json!([{"text": "Next", "callback_data": "a:s"}])];
        assert_eq!(without_button(Some(&rows), Some("a:s")), Some(json!({"inline_keyboard": [[{"text": "Open", "callback_data": "a:x"}]]})));
        assert_eq!(without_button(Some(&vec![json!([{"text": "Next", "callback_data": "a:s"}])]), Some("a:s")), None);
        assert_eq!(suggestion_echo_html("a <b>"), "↳ a &lt;b&gt;");
    }

    struct Svc(Option<&'static str>);
    impl PressService for Svc {
        fn current_id(&self, _: &str) -> Option<String> {
            self.0.map(str::to_owned)
        }
        fn used(&self, _: &str) {}
        fn same_session(&self, a: &str, b: &str) -> bool {
            a == b || (a == "old" && b == "new")
        }
    }

    #[test]
    fn a_press_is_stale_once_the_chat_moved_on() {
        let press = SuggestionPress { session_id: "new".into(), suggestion_id: "sg".into(), turn_id: Some("t1".into()), text: "go".into() };
        let idle = Live { running: false, turn_id: Some("t1".into()), ..Live::default() };
        let shown = Svc(Some("sg"));
        assert!(!suggestion_stale(&press, Some("new"), Some(&shown), Some(&idle)));
        assert!(!suggestion_stale(&press, Some("old"), Some(&shown), Some(&idle)), "a renamed binding is the same chat");
        assert!(suggestion_stale(&press, None, Some(&shown), Some(&idle)), "no chat bound");
        assert!(suggestion_stale(&press, Some("other"), Some(&shown), Some(&idle)), "bound to another chat now");
        assert!(suggestion_stale(&press, Some("new"), None, Some(&idle)), "no service (PPM restarted)");
        assert!(suggestion_stale(&press, Some("new"), Some(&shown), Some(&Live { running: true, ..idle.clone() })));
        assert!(suggestion_stale(&press, Some("new"), Some(&shown), Some(&Live { turn_id: Some("t2".into()), ..idle.clone() })));
        assert!(suggestion_stale(&press, Some("new"), Some(&Svc(Some("other"))), Some(&idle)), "replaced");
        assert!(suggestion_stale(&press, Some("new"), Some(&Svc(None)), Some(&idle)), "withdrawn");
    }
}
