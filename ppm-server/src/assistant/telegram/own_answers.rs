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
    /// When the turn's renderer first needed it (ms).
    created_at: i64,
    /// This turn's newest message per chat: what its voice reply is sent as a reply to.
    newest: HashMap<String, i64>,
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
        Self(Arc::new(Mutex::new(TurnState {
            session_id: session_id.into(),
            trusted,
            created_at: jiff::Timestamp::now().as_millisecond(),
            newest: HashMap::new(),
        })))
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
/// Each session's newest answer turn, from the moment its renderer starts (oldest forgotten first).
static LATEST: LazyLock<Mutex<VecDeque<(String, AnswerTurn)>>> = LazyLock::new(Default::default);
/// Answer turns named by a voice reply's anchor, oldest forgotten first.
static ANCHORS: LazyLock<Mutex<(u64, VecDeque<(String, AnswerTurn)>)>> = LazyLock::new(Default::default);
const ANCHORS_MAX: usize = 500;

/// A new answer turn of its session has started.
pub fn note_answer_turn(turn: &AnswerTurn) {
    let session_id = turn.snapshot().session_id;
    let mut latest = LATEST.lock().unwrap();
    latest.retain(|(id, _)| id != &session_id);
    latest.push_back((session_id, turn.clone()));
    while latest.len() > OWN_ANSWERS_MAX {
        latest.pop_front();
    }
}

/// Names the session's answer turn as its turn ends, for the voice reply that follows seconds later, when the user's
/// next message may already have an answer of its own. None when the newest answer turn began before the message that
/// opened this turn (`since_ms`, with a little slack: both are noted in the same delivery of that message).
pub fn anchor_answer_turn(session_id: &str, since_ms: i64) -> Option<String> {
    let turn = LATEST.lock().unwrap().iter().find(|(id, _)| id == session_id).map(|(_, t)| t.clone())?;
    if turn.0.lock().unwrap().created_at < since_ms - 2000 {
        return None;
    }
    let mut anchors = ANCHORS.lock().unwrap();
    anchors.0 += 1;
    let id = format!("a{}", anchors.0);
    anchors.1.push_back((id.clone(), turn));
    while anchors.1.len() > ANCHORS_MAX {
        anchors.1.pop_front();
    }
    Some(id)
}

/// The newest message of the anchored answer turn in this chat; None when it sent none there or is forgotten.
pub fn anchored_answer_message(chat_id: &str, anchor: Option<&str>) -> Option<i64> {
    let anchor = anchor?;
    let turn = ANCHORS.lock().unwrap().1.iter().find(|(id, _)| id == anchor).map(|(_, t)| t.clone())?;
    let newest = turn.0.lock().unwrap().newest.get(chat_id).copied();
    newest
}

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
    {
        let mut g = turn.0.lock().unwrap();
        let newest = g.newest.entry(chat_id.to_owned()).or_insert(0);
        *newest = (*newest).max(message_id);
    }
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
    let mut latest = LATEST.lock().unwrap();
    if let Some(at) = latest.iter().position(|(id, _)| id == from) {
        let (_, turn) = latest.remove(at).unwrap();
        turn.set_session_id(to);
        latest.retain(|(id, _)| id != to);
        latest.push_back((to.to_owned(), turn));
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

    #[test]
    fn a_voice_reply_is_anchored_to_the_answer_of_its_own_turn() {
        let chat = "own-answers-anchor-chat";
        let first = AnswerTurn::new("own-anchor-s", true);
        note_answer_turn(&first);
        record_answer_message(chat, 10, first.clone());
        record_answer_message(chat, 12, first.clone());
        let started = jiff::Timestamp::now().as_millisecond();
        let anchor = anchor_answer_turn("own-anchor-s", started).expect("anchored");
        // The user's next message gets an answer of its own before the audio is ready.
        let next = AnswerTurn::new("own-anchor-s", true);
        note_answer_turn(&next);
        record_answer_message(chat, 20, next);
        assert_eq!(anchored_answer_message(chat, Some(&anchor)), Some(12));
        assert_eq!(anchored_answer_message("other-chat", Some(&anchor)), None);
        assert_eq!(anchored_answer_message(chat, None), None);
        // An answer turn older than the message that opened the turn is not that turn's answer.
        assert_eq!(anchor_answer_turn("own-anchor-s", started + 60_000), None);
        assert_eq!(anchor_answer_turn("own-anchor-none", 0), None);
        rename_answer_session("own-anchor-s", "own-anchor-s2");
        assert!(anchor_answer_turn("own-anchor-s2", started).is_some());
    }
}
