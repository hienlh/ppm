//! The parts of the Telegram next-message suggestion that need no state (`assistant-telegram-suggestion-parts.ts`):
//! the button's label, the line a press leaves in the chat, taking one button off a message, and whether a pressed
//! suggestion may still be sent. The button's life is `suggestion_button.rs`.
use super::{
    client::Client,
    ports::{BoxFut, Live},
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

/// The next-message suggestion under an Assistant answer: pressed, `text` goes to `session_id` as the user's next
/// message, unless the chat has moved on since `suggestion_id` was offered for `turn_id`.
#[derive(Clone, Debug, PartialEq)]
pub struct SuggestionPress {
    pub session_id: String,
    pub suggestion_id: String,
    pub turn_id: Option<String>,
    pub text: String,
}

/// Whether the whole suggestion fits on its button, so what is pressed is what is sent.
pub fn suggestion_fits_label(text: &str) -> bool {
    one_line(text).chars().count() <= SUGGESTION_LABEL_MAX
}

fn one_line(text: &str) -> String {
    redact_for_telegram(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The suggestion as a one-line button label of at most [`SUGGESTION_LABEL_MAX`] characters.
pub fn suggestion_label(text: &str) -> String {
    let line = one_line(text);
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= SUGGESTION_LABEL_MAX {
        return line;
    }
    let head: String = chars[..SUGGESTION_LABEL_MAX - 1].iter().collect();
    format!("{}…", head.trim_end())
}

/// The line that shows on Telegram what a press sent, as a typed message would show itself.
pub fn suggestion_echo_html(text: &str) -> String {
    format!("↳ {}", escape_html(&redact_for_telegram(text)))
}

/// `rows` without any row holding the button `data` stands for; `None` when nothing is left.
pub fn without_button(rows: Option<&Value>, data: Option<&str>) -> Option<Value> {
    let kept: Vec<Value> = rows
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|row| {
            !row.as_array().into_iter().flatten().any(|b| data.is_some() && b["callback_data"].as_str() == data)
        })
        .cloned()
        .collect();
    (!kept.is_empty()).then(|| json!({ "inline_keyboard": kept }))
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
                    // A removal racing the press's own is fine.
                    Err(f) if f.description.contains("message is not modified") => Outcome::Done,
                    Err(f) => Outcome::Failed(format!("{} {}", f.error_code.map(|c| c.to_string()).unwrap_or_default(), f.description)),
                }
            }) as BoxFut<Outcome>
        }),
        on_dropped: None,
    }
}

/// What [`suggestion_stale`] reads about the chat now.
pub struct StaleFacts<'a> {
    /// The session the Telegram chat talks to now.
    pub bound_session_id: Option<&'a str>,
    /// The id of the suggestion shown for the pressed session now; `None` with no service or none shown.
    pub current_id: Option<String>,
    pub live: Option<Live>,
    /// Whether two session ids name one chat once migrations are followed.
    pub same_session: &'a dyn Fn(&str, &str) -> bool,
}

/// Whether a pressed suggestion may no longer be sent: the chat is running, the Telegram chat talks to another session
/// now, a newer turn opened, or the suggestion is no longer the one shown (withdrawn, replaced, or PPM restarted).
pub fn suggestion_stale(press: &SuggestionPress, facts: &StaleFacts) -> bool {
    let Some(bound) = facts.bound_session_id else { return true };
    if bound != press.session_id && !(facts.same_session)(bound, &press.session_id) {
        return true;
    }
    if facts.live.as_ref().is_some_and(|l| l.running) {
        return true;
    }
    if let (Some(pressed), Some(now)) = (press.turn_id.as_deref(), facts.live.as_ref().and_then(|l| l.turn_id.as_deref())) {
        if pressed != now {
            return true;
        }
    }
    facts.current_id.as_deref() != Some(press.suggestion_id.as_str())
}
