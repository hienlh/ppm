//! Answers in the user's own words to a question card on Telegram: the "Other" a chat's question form offers beside its
//! choices (`assistant-telegram-typed-answers.ts`).
//!
//! Two ways in, both read by `approval_cards::ApprovalCards::typed`: "✏️ Other" on a question arms the chat (its next message
//! answers that question; the bot says which, offers Cancel, and stops waiting after `TYPED_ANSWER_WINDOW_MS`, when the card
//! ends, or when Other is pressed on another card), and a message sent as a reply to the card (or to the bot's "type your
//! answer" line) answers the question on screen, with nothing to arm, when that question takes words.
use super::{card_format::js_space, redact::redact_for_telegram};
use crate::notifications::format::escape_html;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

/// How long the next message stays meant as an answer after Other.
pub const TYPED_ANSWER_WINDOW_MS: i64 = 10 * 60_000;
/// How much of the question the "type your answer" line repeats, and of the answer the confirmation.
const QUESTION_ECHO_MAX: usize = 200;
const ANSWER_ECHO_MAX: usize = 300;
const ARMED_CHATS_MAX: usize = 100;

/// Why a chat stopped waiting for a typed answer, as the "type your answer" line then says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitEnded {
    Answered,
    Cancelled,
    Expired,
    Moved,
    Replaced,
    // wired by Telegram /tasks task-message about/ask (TS assistant-telegram.service.ts:270), tracked as ppm/14
    #[allow(dead_code)]
    Elsewhere,
    Ended,
}

#[cfg(test)]
pub const WAIT_ENDED_ALL: [(&str, WaitEnded); 7] = [
    ("answered", WaitEnded::Answered),
    ("cancelled", WaitEnded::Cancelled),
    ("expired", WaitEnded::Expired),
    ("moved", WaitEnded::Moved),
    ("replaced", WaitEnded::Replaced),
    ("elsewhere", WaitEnded::Elsewhere),
    ("ended", WaitEnded::Ended),
];

impl WaitEnded {
    pub fn text(self) -> &'static str {
        match self {
            Self::Answered => "Answer taken.",
            Self::Cancelled => "Cancelled. Your next message goes to the Assistant.",
            Self::Expired => "No longer waiting: the time ran out. Your next message goes to the Assistant.",
            Self::Moved => "No longer waiting: the card moved on. Press ✏️ Other again to type an answer.",
            Self::Replaced => "No longer waiting: you pressed ✏️ Other on another question.",
            Self::Elsewhere => "No longer waiting: your next message goes elsewhere.",
            Self::Ended => "No longer waiting: the card is no longer open.",
        }
    }
}

/// A chat waiting for its next message to answer one question of one card.
pub struct Armed {
    pub card_key: String,
    pub question_id: String,
    pub until: i64,
    /// That line's first part, kept so the edit can say how the wait ended under it.
    pub prompt_head: String,
    seq: u64,
    state: Mutex<ArmedState>,
}

#[derive(Default)]
struct ArmedState {
    /// The bot's "type your answer" line, once sent: a reply to it answers too, and it is edited when the wait ends.
    prompt_message_id: Option<i64>,
    /// Set once the wait is over, so a line still on its way is closed as soon as it is sent.
    ended_why: Option<WaitEnded>,
    timer: Option<tokio::task::AbortHandle>,
}

impl Armed {
    pub fn new(card_key: String, question_id: String, until: i64, prompt_head: String) -> Self {
        Self { card_key, question_id, until, prompt_head, seq: 0, state: Mutex::default() }
    }
    pub fn prompt_message_id(&self) -> Option<i64> {
        self.state.lock().unwrap().prompt_message_id
    }
    pub fn set_prompt_message_id(&self, id: i64) {
        self.state.lock().unwrap().prompt_message_id = Some(id);
    }
    pub fn ended_why(&self) -> Option<WaitEnded> {
        self.state.lock().unwrap().ended_why
    }
}

type OnEnd = Arc<dyn Fn(&str, &Arc<Armed>, WaitEnded) + Send + Sync>;

struct Inner {
    by_chat: Mutex<HashMap<String, Arc<Armed>>>,
    next_seq: Mutex<u64>,
    on_end: OnEnd,
}

/// Which chats wait for a typed answer, one card question each. Every way a wait ends (an answer, Cancel, the window passing,
/// the card moving on or ending, another wait in its place) goes through `on_end`, which edits the "type your answer" line so
/// it never claims to wait when it does not.
#[derive(Clone)]
pub struct ArmedAnswers(Arc<Inner>);

impl ArmedAnswers {
    pub fn new(on_end: impl Fn(&str, &Arc<Armed>, WaitEnded) + Send + Sync + 'static) -> Self {
        Self(Arc::new(Inner { by_chat: Mutex::default(), next_seq: Mutex::new(0), on_end: Arc::new(on_end) }))
    }

    /// The chat now waits for its next message to answer `armed`. `now` is the clock the `until` was made from.
    pub fn arm(&self, chat_id: &str, mut armed: Armed, now: i64) -> Arc<Armed> {
        self.end(chat_id, WaitEnded::Replaced);
        // Bounded: only connected chats can press, but a store kept per chat id must still not grow without end.
        let oldest = {
            let all = self.0.by_chat.lock().unwrap();
            (all.len() >= ARMED_CHATS_MAX).then(|| all.iter().min_by_key(|(_, a)| a.seq).map(|(c, _)| c.clone())).flatten()
        };
        if let Some(oldest) = oldest {
            self.end(&oldest, WaitEnded::Expired);
        }
        armed.seq = {
            let mut n = self.0.next_seq.lock().unwrap();
            *n += 1;
            *n
        };
        let armed = Arc::new(armed);
        let wait = Duration::from_millis((armed.until - now).max(0) as u64);
        let (me, chat, this) = (self.clone(), chat_id.to_owned(), armed.clone());
        // A runtime-less caller (a plain unit test) arms without a timer: `get` still ends it when the window has passed.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let task = handle.spawn(async move {
                tokio::time::sleep(wait).await;
                let same = me.0.by_chat.lock().unwrap().get(&chat).is_some_and(|a| Arc::ptr_eq(a, &this));
                if same {
                    me.end(&chat, WaitEnded::Expired);
                }
            });
            armed.state.lock().unwrap().timer = Some(task.abort_handle());
        }
        self.0.by_chat.lock().unwrap().insert(chat_id.to_owned(), armed.clone());
        armed
    }

    /// What the chat waits for, unless the window has passed.
    pub fn get(&self, chat_id: &str, now: i64) -> Option<Arc<Armed>> {
        let armed = self.0.by_chat.lock().unwrap().get(chat_id).cloned()?;
        if armed.until <= now {
            self.end(chat_id, WaitEnded::Expired);
            return None;
        }
        Some(armed)
    }

    /// The chat stops waiting, for `why`; nothing happens when it was not waiting.
    pub fn end(&self, chat_id: &str, why: WaitEnded) {
        let Some(armed) = self.0.by_chat.lock().unwrap().remove(chat_id) else { return };
        let timer = {
            let mut st = armed.state.lock().unwrap();
            st.ended_why = Some(why);
            st.timer.take()
        };
        if let Some(t) = timer {
            t.abort();
        }
        (self.0.on_end)(chat_id, &armed, why);
    }

    /// No chat waits for words to this card any more.
    pub fn end_card(&self, card_key: &str, why: WaitEnded) {
        let chats: Vec<String> = self.0.by_chat.lock().unwrap().iter().filter(|(_, a)| a.card_key == card_key).map(|(c, _)| c.clone()).collect();
        for chat in chats {
            self.end(&chat, why);
        }
    }

    /// Forgets a chat without a word (it was disconnected: nothing more is sent to it).
    pub fn forget(&self, chat_id: &str) {
        if let Some(armed) = self.0.by_chat.lock().unwrap().remove(chat_id) {
            if let Some(t) = armed.state.lock().unwrap().timer.take() {
                t.abort();
            }
        }
    }
}

/// User text the bot repeats back: secrets hidden, cut, escaped.
pub fn echo_html(raw: &str, max: usize) -> String {
    let flat = raw.split(js_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    let plain = redact_for_telegram(&flat);
    let chars: Vec<char> = plain.chars().collect();
    escape_html(&if chars.len() <= max { plain } else { format!("{}…", chars[..max - 1].iter().collect::<String>().trim_end_matches(js_space)) })
}

/// The line's first part, which stays when the wait ends.
pub fn prompt_head(question: &Value) -> String {
    format!("✏️ Type your answer to: <b>{}</b>", echo_html(question["question"].as_str().unwrap_or(""), QUESTION_ECHO_MAX))
}

/// The line Other draws: which question the next message answers.
pub fn prompt_html(question: &Value) -> String {
    format!(
        "{}\n<i>Your next message is the answer. Send it within {} minutes, or press Cancel. Commands still go to the Assistant.</i>",
        prompt_head(question),
        (TYPED_ANSWER_WINDOW_MS as f64 / 60_000.0).round() as i64
    )
}

/// The line once the wait is over: the question, and how it ended.
pub fn prompt_ended_html(head: &str, why: WaitEnded) -> String {
    format!("{head}\n<i>{}</i>", escape_html(why.text()))
}

pub fn answer_sent_html(text: &str) -> String {
    format!("✅ Answer sent: <b>{}</b>", echo_html(text, ANSWER_ECHO_MAX))
}

#[cfg(test)]
pub fn answer_echo(text: &str) -> String {
    echo_html(text, ANSWER_ECHO_MAX)
}

/// A message of the user's, as far as a typed answer needs it.
pub struct TypedMessage {
    pub text: String,
    pub reply_to_message_id: Option<i64>,
    /// Forwarded, or sent through an inline bot: someone else's words, which never answer a card.
    pub not_the_users: bool,
    /// It carries a photo: a reply with one goes on to the chat whole, as it always did.
    pub has_photo: bool,
}
