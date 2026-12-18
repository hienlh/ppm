//! Silent news for the main PPM Assistant session: the cards the user answered themselves since its last turn (an OK, a
//! choice, their own words forwarded to a manager chat, Allow or Deny on a card asking to run a tool, a card they
//! dismissed) and the tasks they wrote about (`card-answer-notes.ts`). Nothing starts a turn for it; the entry rides on
//! the session's next turn, whoever starts it (the user, or PPM with manager news, restart news, a wait or a schedule),
//! so the Assistant knows which card the user means ("I pressed the wrong one") and does not ask a manager about
//! something the user already settled. The notes leave the queue only once that turn has started
//! (`chat::shared_context::card_notes_pending`): a turn that fails before the model reads its prompt loses none.
//!
//! Each answer is kept as what PPM saw happen (the card, the time, the channel, what was pressed or typed); the entry is
//! written when the turn starts, from the card as stored then (`text.rs`).
//!
//! The notes outlive a restart: in production they are mirrored into the settings row `assistant_card_answer_notes`
//! (`install_store`, from `assistant/startup.rs`). An answer pressed just before a restart PPM itself started (an install
//! the user had just approved on a card) is exactly the one the next turn, the restart news, has to know of; kept only in
//! memory, the new process woke the Assistant with no idea what the user had just said.
pub(crate) mod entry;
pub(crate) mod listener;
pub(crate) mod text;

use crate::assistant::restart_news::RowStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// The settings row the notes are mirrored into.
pub(crate) const CARD_NOTES_ROW: &str = "assistant_card_answer_notes";

/// What the user did on a card, as PPM recorded it when the answer left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum NotedCardAnswer {
    /// OK on a needs-decision card; `draft_to` is the recipient of the draft it approved.
    Ok { draft_to: Option<String> },
    /// One of the card's choices, by the id and label the card offered.
    Choice { id: String, label: String },
    /// Their own words; `text` is the reply (a voice message's transcript when `voice`).
    Reply { text: String, voice: bool, images: usize },
    /// Allow (`approved`) or Deny pressed on a card asking to run a tool (`listener.rs`).
    Decision { approved: bool },
    /// A server-normalized outcome for rules, structured questions and other card kinds.
    Outcome { outcome: String },
    /// The user dismissed the card.
    Dismissed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum NoteChannel {
    Ppm,
    Telegram,
}

impl NoteChannel {
    /// Any channel but Telegram is PPM, as the actor of a forwarded answer names it.
    pub(crate) fn of(channel: &str) -> Self {
        if channel == "telegram" {
            Self::Telegram
        } else {
            Self::Ppm
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(crate) enum CardAnswerNote {
    Card {
        card_id: String,
        at: i64,
        channel: NoteChannel,
        answer: NotedCardAnswer,
        project_name: String,
        /// Where the words went: `true` for the (non-manager) chat the card came from, `false` for the project's
        /// manager chat.
        to_chat: bool,
    },
    Task {
        at: i64,
        channel: NoteChannel,
        task_ref: String,
        task_id: String,
        project_name: String,
        voice: bool,
        /// `true` for the chat the task was handed off to, `false` for the manager chat.
        to_child: bool,
    },
}

impl CardAnswerNote {
    pub(crate) fn at(&self) -> i64 {
        match self {
            Self::Card { at, .. } | Self::Task { at, .. } => *at,
        }
    }
}

/// Most answers kept per session between two of its turns; the oldest go first.
pub(crate) const MAX_CARD_ANSWER_NOTES: usize = 30;

type NotesBySession = HashMap<String, Vec<CardAnswerNote>>;

/// The notes waiting per session, and the row they are mirrored into once one is installed.
#[derive(Default)]
pub(crate) struct Notes {
    by_session: Mutex<NotesBySession>,
    store: Mutex<Option<Arc<dyn RowStore>>>,
}

/// What the row holds: version 1, the notes per session id.
#[derive(Serialize, Deserialize)]
struct StoredNotes {
    version: u32,
    sessions: NotesBySession,
}

/// The notes a row holds; nothing for a missing, unreadable or unknown row.
fn parse_stored(text: Option<&str>) -> NotesBySession {
    text.and_then(|t| serde_json::from_str::<StoredNotes>(t).ok())
        .filter(|s| s.version == 1)
        .map(|s| s.sessions)
        .unwrap_or_default()
}

impl Notes {
    /// Mirrors the notes into `store` from now on, after taking in what it held: the answers a previous run noted and
    /// no turn read. Notes this run already took are merged with them, each answer once.
    pub(crate) fn install_store(&self, store: Arc<dyn RowStore>) {
        let stored = parse_stored(store.load().as_deref());
        let mut all = self.by_session.lock().unwrap();
        for (session, list) in stored {
            for note in list {
                push_note(all.entry(session.clone()).or_default(), note);
            }
        }
        all.retain(|_, l| !l.is_empty());
        save(&store, &all);
        *self.store.lock().unwrap() = Some(store);
    }

    fn persist(&self, all: &NotesBySession) {
        if let Some(store) = self.store.lock().unwrap().as_ref() {
            save(store, all);
        }
    }

    pub(crate) fn note(&self, session_id: &str, note: CardAnswerNote) {
        let mut all = self.by_session.lock().unwrap();
        if push_note(all.entry(session_id.to_owned()).or_default(), note) {
            self.persist(&all);
        }
    }

    pub(crate) fn take(&self, session_id: &str) -> Vec<CardAnswerNote> {
        let mut all = self.by_session.lock().unwrap();
        let taken = all.remove(session_id).unwrap_or_default();
        if !taken.is_empty() {
            self.persist(&all);
        }
        taken
    }

    pub(crate) fn peek(&self, session_id: &str) -> Vec<CardAnswerNote> {
        self.by_session.lock().unwrap().get(session_id).cloned().unwrap_or_default()
    }

    pub(crate) fn acknowledge(&self, session_id: &str, delivered: &[CardAnswerNote]) {
        let mut all = self.by_session.lock().unwrap();
        if let Some(pending) = all.get_mut(session_id) {
            pending.retain(|note| !delivered.contains(note));
            if pending.is_empty() { all.remove(session_id); }
        }
        self.persist(&all);
    }
}

fn save(store: &Arc<dyn RowStore>, all: &NotesBySession) {
    match serde_json::to_string(&StoredNotes { version: 1, sessions: all.clone() }) {
        Ok(text) => store.save(&text),
        Err(e) => log_warn!("assistant-cards", "could not save the answered cards waiting for the next turn: {e}"),
    }
}

/// Adds `note` unless the same answer is already there, keeping the latest `MAX_CARD_ANSWER_NOTES`; whether it was added.
fn push_note(list: &mut Vec<CardAnswerNote>, note: CardAnswerNote) -> bool {
    if list.iter().any(|n| same_answer(n, &note)) {
        return false;
    }
    list.push(note);
    list.sort_by_key(CardAnswerNote::at);
    if list.len() > MAX_CARD_ANSWER_NOTES {
        list.drain(..list.len() - MAX_CARD_ANSWER_NOTES);
    }
    true
}

fn notes() -> &'static Notes {
    static NOTES: OnceLock<Notes> = OnceLock::new();
    NOTES.get_or_init(Notes::default)
}

/// Production only (`assistant/startup.rs`): the process-wide notes are mirrored into `store` from now on.
pub(crate) fn install_store(store: Arc<dyn RowStore>) {
    notes().install_store(store);
}

/// The same answer, noted twice (a change event heard again): it is told once.
fn same_answer(a: &CardAnswerNote, b: &CardAnswerNote) -> bool {
    match (a, b) {
        (
            CardAnswerNote::Card { card_id: ca, at: ta, answer: aa, .. },
            CardAnswerNote::Card { card_id: cb, at: tb, answer: ab, .. },
        ) => ca == cb && ta == tb && std::mem::discriminant(aa) == std::mem::discriminant(ab),
        _ => false,
    }
}

/// One answer for `session_id`'s next turn.
pub(crate) fn note_card_answered(session_id: &str, note: CardAnswerNote) {
    notes().note(session_id, note);
}

/// The answers noted for this session since its last turn, oldest first, once; empty when none.
pub(crate) fn take_card_answer_notes(session_id: &str) -> Vec<CardAnswerNote> {
    notes().take(session_id)
}

pub(crate) fn peek_card_answer_notes(session_id: &str) -> Vec<CardAnswerNote> {
    notes().peek(session_id)
}

pub(crate) fn acknowledge_card_answer_notes(session_id: &str, delivered: &[CardAnswerNote]) {
    notes().acknowledge(session_id, delivered);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_render_and_intervening_notes_do_not_lose_answers() {
        let notes = Notes::default();
        notes.note("main", choice("a", 1));
        let rendered = notes.peek("main");
        assert_eq!(notes.peek("main"), rendered, "reading for a failed render is not acknowledgement");
        notes.note("main", choice("b", 2));
        notes.acknowledge("main", &rendered);
        assert_eq!(notes.peek("main"), vec![choice("b", 2)]);
    }

    fn choice(id: &str, at: i64) -> CardAnswerNote {
        CardAnswerNote::Card {
            card_id: id.into(),
            at,
            channel: NoteChannel::Telegram,
            answer: NotedCardAnswer::Choice { id: "a".into(), label: "A".into() },
            project_name: "ppm".into(),
            to_chat: false,
        }
    }

    #[test]
    fn an_answer_heard_twice_is_told_once_and_taking_empties_the_list() {
        note_card_answered("notes-dup", choice("c1", 5));
        note_card_answered("notes-dup", choice("c1", 5));
        note_card_answered("notes-dup", choice("c1", 6));
        assert_eq!(take_card_answer_notes("notes-dup").len(), 2);
        assert!(take_card_answer_notes("notes-dup").is_empty());
    }

    /// The incident this guards: the user OKs a card, the install it approved restarts PPM, and the restart-news turn of
    /// the new process must still be told of the OK.
    #[test]
    fn notes_a_run_did_not_hand_to_a_turn_are_there_after_a_restart_and_taken_once() {
        use crate::assistant::restart_news::MemoryStore;
        let row = Arc::new(MemoryStore::default());
        let before = Notes::default();
        before.install_store(row.clone());
        before.note("main", choice("install", 10));
        before.note("main", choice("changelog", 11));
        before.note("other", choice("x", 12));
        assert!(before.take("other").len() == 1, "a turn of another session takes only its own");
        // The process ends here; a new one starts with an empty memory and the same row.
        let after = Notes::default();
        // Something noted in the new run before the store was installed is kept beside what the row held.
        after.note("main", choice("late", 13));
        after.install_store(row.clone());
        let got: Vec<String> = after
            .take("main")
            .into_iter()
            .map(|n| match n {
                CardAnswerNote::Card { card_id, .. } => card_id,
                CardAnswerNote::Task { task_id, .. } => task_id,
            })
            .collect();
        assert_eq!(got, ["install", "changelog", "late"]);
        assert!(after.take("main").is_empty());
        // Taken means gone from the row too: a third run tells nothing again.
        let third = Notes::default();
        third.install_store(row);
        assert!(third.take("main").is_empty() && third.take("other").is_empty());
    }

    #[test]
    fn every_kind_of_note_survives_the_row_and_an_unknown_row_is_ignored() {
        let all = vec![
            CardAnswerNote::Card { card_id: "a".into(), at: 1, channel: NoteChannel::Ppm, answer: NotedCardAnswer::Ok { draft_to: Some("manager".into()) }, project_name: "p".into(), to_chat: false },
            CardAnswerNote::Card { card_id: "b".into(), at: 2, channel: NoteChannel::Telegram, answer: NotedCardAnswer::Reply { text: "đợi đã".into(), voice: true, images: 2 }, project_name: "p".into(), to_chat: true },
            CardAnswerNote::Card { card_id: "c".into(), at: 3, channel: NoteChannel::Ppm, answer: NotedCardAnswer::Decision { approved: false }, project_name: "p".into(), to_chat: false },
            CardAnswerNote::Card { card_id: "d".into(), at: 4, channel: NoteChannel::Ppm, answer: NotedCardAnswer::Dismissed, project_name: "p".into(), to_chat: false },
            CardAnswerNote::Task { at: 5, channel: NoteChannel::Telegram, task_ref: "ppm/283".into(), task_id: "t".into(), project_name: "ppm".into(), voice: false, to_child: true },
        ];
        let mut sessions = NotesBySession::new();
        sessions.insert("s".into(), all.clone());
        let text = serde_json::to_string(&StoredNotes { version: 1, sessions }).unwrap();
        assert_eq!(parse_stored(Some(&text))["s"], all);
        assert!(parse_stored(Some(r#"{"version":2,"sessions":{"s":[]}}"#)).is_empty());
        assert!(parse_stored(Some("not json")).is_empty() && parse_stored(None).is_empty());
    }

    #[test]
    fn only_the_latest_thirty_are_kept() {
        for n in 0..(MAX_CARD_ANSWER_NOTES as i64 + 5) {
            note_card_answered("notes-cap", choice(&format!("c{n}"), n));
        }
        let got = take_card_answer_notes("notes-cap");
        assert_eq!(got.len(), MAX_CARD_ANSWER_NOTES);
        assert_eq!(got[0].at(), 5);
    }
}
