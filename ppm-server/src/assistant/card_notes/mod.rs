//! Silent news for the main PPM Assistant session: the cards the user answered themselves since its last turn (an OK, a
//! choice, their own words forwarded to a manager chat, Allow or Deny on a card asking to run a tool, a card they
//! dismissed) and the tasks they wrote about (`card-answer-notes.ts`). Nothing starts a turn for it; the entry rides on
//! the session's next turn, whoever starts it, so the Assistant knows which card the user means ("I pressed the wrong
//! one") and does not ask a manager about something the user already settled.
//!
//! Each answer is kept as what PPM saw happen (the card, the time, the channel, what was pressed or typed); the entry is
//! written when the turn starts, from the card as stored then (`text.rs`). Kept in memory: after a restart the cards
//! themselves still say who answered them, and `card_lookup` lists the latest answers from the store.
pub(crate) mod entry;
pub(crate) mod listener;
pub(crate) mod text;

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// What the user did on a card, as PPM recorded it when the answer left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NotedCardAnswer {
    /// OK on a needs-decision card; `draft_to` is the recipient of the draft it approved.
    Ok { draft_to: Option<String> },
    /// One of the card's choices, by the id and label the card offered.
    Choice { id: String, label: String },
    /// Their own words; `text` is the reply (a voice message's transcript when `voice`).
    Reply { text: String, voice: bool, images: usize },
    /// Allow (`approved`) or Deny pressed on a card asking to run a tool (`listener.rs`).
    Decision { approved: bool },
    /// The user dismissed the card.
    Dismissed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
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

fn notes() -> &'static Mutex<HashMap<String, Vec<CardAnswerNote>>> {
    static NOTES: OnceLock<Mutex<HashMap<String, Vec<CardAnswerNote>>>> = OnceLock::new();
    NOTES.get_or_init(Default::default)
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
    let mut all = notes().lock().unwrap();
    let list = all.entry(session_id.to_owned()).or_default();
    if list.iter().any(|n| same_answer(n, &note)) {
        return;
    }
    list.push(note);
    if list.len() > MAX_CARD_ANSWER_NOTES {
        list.drain(..list.len() - MAX_CARD_ANSWER_NOTES);
    }
}

/// The answers noted for this session since its last turn, oldest first, once; empty when none.
pub(crate) fn take_card_answer_notes(session_id: &str) -> Vec<CardAnswerNote> {
    notes().lock().unwrap().remove(session_id).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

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
