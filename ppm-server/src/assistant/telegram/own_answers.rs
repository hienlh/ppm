//! Which of the bot's Telegram messages are the PPM Assistant's own answers, and whether the turn
//! that wrote each one stayed clear of outside text (`assistant-telegram-own-answers.ts`, pin `b22b8718`).
//!
//! Kept in memory and bounded: after a restart, or past [`OWN_ANSWERS_MAX`], an old answer is
//! quoted as a PPM message of unknown origin, which is the cautious side.
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, LazyLock, Mutex},
};

/// How many answer messages are remembered, oldest forgotten first.
pub const OWN_ANSWERS_MAX: usize = 5000;

#[derive(Debug)]
struct TurnState {
    session_id: String,
    trusted: bool,
}

/// The turn an answer came from. Shared by every message of that turn, and turned untrusted in
/// place the moment the turn is: a page already sent stops counting as clean too.
#[derive(Clone, Debug)]
pub struct AnswerTurn(Arc<Mutex<TurnState>>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerSnapshot {
    pub session_id: String,
    pub trusted: bool,
}

impl AnswerTurn {
    pub fn new(session_id: impl Into<String>, trusted: bool) -> Self {
        Self(Arc::new(Mutex::new(TurnState { session_id: session_id.into(), trusted })))
    }

    pub fn is_trusted(&self) -> bool {
        self.0.lock().unwrap().trusted
    }

    pub fn mark_untrusted(&self) {
        self.0.lock().unwrap().trusted = false;
    }

    pub fn set_session_id(&self, to: &str) {
        self.0.lock().unwrap().session_id = to.to_owned();
    }

    /// Names this turn among others while it lives: every page of one answer shares it.
    pub fn key(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }

    pub fn snapshot(&self) -> AnswerSnapshot {
        let g = self.0.lock().unwrap();
        AnswerSnapshot { session_id: g.session_id.clone(), trusted: g.trusted }
    }
}

#[derive(Default)]
struct Store {
    order: VecDeque<String>,
    map: HashMap<String, AnswerTurn>,
}

static ANSWERS: LazyLock<Mutex<Store>> = LazyLock::new(Default::default);

fn key(chat_id: &str, message_id: i64) -> String {
    format!("{chat_id}:{message_id}")
}

/// A message the turn renderer sent for `turn`.
pub fn record_answer_message(chat_id: &str, message_id: i64, turn: AnswerTurn) {
    let k = key(chat_id, message_id);
    let mut store = ANSWERS.lock().unwrap();
    if store.map.contains_key(&k) {
        if let Some(pos) = store.order.iter().position(|x| x == &k) {
            store.order.remove(pos);
        }
    }
    store.order.push_back(k.clone());
    store.map.insert(k, turn);
    while store.order.len() > OWN_ANSWERS_MAX {
        if let Some(oldest) = store.order.pop_front() {
            store.map.remove(&oldest);
        }
    }
}

/// The turn that wrote this message of this chat, when it is one of the Assistant's answers.
pub fn answer_message(chat_id: &str, message_id: i64) -> Option<AnswerSnapshot> {
    ANSWERS.lock().unwrap().map.get(&key(chat_id, message_id)).map(AnswerTurn::snapshot)
}

/// A session moved to a new id: its answers belong to the new one.
pub fn rename_answer_session(from: &str, to: &str) {
    let turns: Vec<AnswerTurn> = ANSWERS.lock().unwrap().map.values().cloned().collect();
    for turn in turns {
        let mut g = turn.0.lock().unwrap();
        if g.session_id == from {
            g.session_id = to.to_owned();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_turn_taints_earlier_pages_in_place_and_renames_cleanly() {
        let chat = "own-answers-test-chat";
        let turn = AnswerTurn::new("own-s1", true);
        record_answer_message(chat, 101, turn.clone());
        record_answer_message(chat, 102, turn.clone());
        assert_eq!(answer_message(chat, 101), Some(AnswerSnapshot { session_id: "own-s1".into(), trusted: true }));

        // Tainting the shared turn retroactively marks already-sent page 101 untrusted.
        turn.mark_untrusted();
        assert_eq!(answer_message(chat, 101), Some(AnswerSnapshot { session_id: "own-s1".into(), trusted: false }));
        assert_eq!(answer_message(chat, 102), Some(AnswerSnapshot { session_id: "own-s1".into(), trusted: false }));

        rename_answer_session("own-s1", "own-s2");
        assert_eq!(answer_message(chat, 101), Some(AnswerSnapshot { session_id: "own-s2".into(), trusted: false }));
        assert_eq!(answer_message(chat, 9999), None);
    }
}
