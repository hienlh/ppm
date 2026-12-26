//! The paper a chat presented in its running turn (`paper_use`), held in memory until the one call it stands for, the
//! turn's end, or [`HOLD_MS`], whichever comes first. A held paper is not spent: only [`super::gate::spend_for`] spends
//! it, at the place PPM would have asked.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// A presented paper is let go after this long even if PPM never saw its turn end.
pub(crate) const HOLD_MS: i64 = 30 * 60_000;

#[derive(Clone, Debug, PartialEq)]
struct Held {
    paper: String,
    at: i64,
}

#[derive(Default)]
struct Book {
    held: HashMap<String, Held>,
    /// When each chat's last turn ended, so a paper taken during that turn is not put back after it (a call still being
    /// checked when the turn ended would otherwise bring the paper back for up to [`HOLD_MS`]).
    ended: HashMap<String, i64>,
}

/// One held paper per chat: presenting another replaces it.
#[derive(Clone, Default)]
pub(crate) struct Holds(Arc<Mutex<Book>>);

impl Holds {
    /// Whether no chat holds a paper: then every place that asks goes on at once, as it did before papers.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.lock().unwrap().held.is_empty()
    }
    pub(crate) fn hold(&self, chat: &str, paper: &str, now: i64) {
        self.0.lock().unwrap().held.insert(chat.to_owned(), Held { paper: paper.to_owned(), at: now });
    }
    /// Takes the paper held for any of the ids a chat goes by: the id it was held under, the paper and when it was
    /// presented. Taken, not read: of two calls made at once on one presentation, only one gets it.
    pub(crate) fn take(&self, chats: &[String], now: i64) -> Option<(String, String, i64)> {
        let mut book = self.0.lock().unwrap();
        book.held.retain(|_, h| now - h.at < HOLD_MS && h.at - now < 60_000);
        let chat = chats.iter().find(|c| book.held.contains_key(*c))?.clone();
        book.held.remove(&chat).map(|h| (chat, h.paper, h.at))
    }
    /// The paper held for any of the ids a chat goes by, without taking it: the id it was held under and the paper.
    /// For writing in the book why a call was refused while the chat held one.
    pub(crate) fn peek(&self, chats: &[String], now: i64) -> Option<(String, String)> {
        let book = self.0.lock().unwrap();
        chats.iter().find_map(|c| book.held.get(c).filter(|h| now - h.at < HOLD_MS && h.at - now < 60_000).map(|h| (c.clone(), h.paper.clone())))
    }
    /// Puts back a paper taken for a call it did not stand for (keeping when it was presented), unless the chat
    /// presented another one meanwhile or the turn it was presented in has ended since.
    pub(crate) fn put_back(&self, chat: &str, paper: &str, at: i64) {
        let mut book = self.0.lock().unwrap();
        if book.ended.get(chat).is_some_and(|ended| *ended >= at) {
            return;
        }
        book.held.entry(chat.to_owned()).or_insert(Held { paper: paper.to_owned(), at });
    }
    /// The chat's turn ended: whatever it held is let go, so a paper never carries into a later turn.
    pub(crate) fn turn_ended(&self, chat: &str) {
        self.turn_ended_at(chat, crate::notifications::now_ms());
    }
    pub(crate) fn turn_ended_at(&self, chat: &str, now: i64) {
        let mut book = self.0.lock().unwrap();
        book.held.remove(chat);
        book.ended.retain(|_, at| now - *at < HOLD_MS);
        book.ended.insert(chat.to_owned(), now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_held_paper_belongs_to_its_chat_is_taken_once_and_ends_with_the_turn() {
        let h = Holds::default();
        h.hold("chat-a", "P-1", 0);
        assert_eq!(h.take(&ids(&["chat-b"]), 1), None, "another chat holds nothing");
        assert_eq!(h.peek(&ids(&["thread-x", "chat-a"]), 1), Some(("chat-a".into(), "P-1".into())), "peeking leaves it held");
        assert_eq!(h.peek(&ids(&["chat-a"]), HOLD_MS), None, "a lapsed hold is not seen");
        assert_eq!(h.take(&ids(&["thread-x", "chat-a"]), 1), Some(("chat-a".into(), "P-1".into(), 0)), "found under either id");
        assert_eq!(h.take(&ids(&["chat-a"]), 1), None, "a second call at once finds it taken");
        h.put_back("chat-a", "P-1", 0);
        assert!(h.take(&ids(&["chat-a"]), 2).is_some(), "put back after a call it did not stand for");
        h.hold("chat-a", "P-1", 3);
        h.turn_ended("chat-a");
        assert_eq!(h.take(&ids(&["chat-a"]), 4), None, "never carried into a later turn");
    }

    #[test]
    fn a_hold_lapses_and_a_newer_presentation_wins_over_a_put_back() {
        let h = Holds::default();
        h.hold("c", "P-1", 0);
        let (chat, paper, at) = h.take(&ids(&["c"]), 1).unwrap();
        h.hold("c", "P-2", 2);
        h.put_back(&chat, &paper, at);
        assert_eq!(h.take(&ids(&["c"]), 3).map(|x| x.1), Some("P-2".into()), "the newer presentation stays");
        h.hold("c", "P-3", 20);
        assert_eq!(h.take(&ids(&["c"]), 20 + HOLD_MS), None, "lapses after HOLD_MS");
    }

    #[test]
    fn a_paper_taken_before_the_turn_ended_is_not_put_back_after_it() {
        let h = Holds::default();
        h.hold("c", "P-1", 10);
        let (chat, paper, at) = h.take(&ids(&["c"]), 11).unwrap();
        h.turn_ended_at("c", 12);
        h.put_back(&chat, &paper, at);
        assert!(h.is_empty(), "the call was still being checked when the turn ended: the paper is let go");
        h.hold("c", "P-1", 13);
        let (chat, paper, at) = h.take(&ids(&["c"]), 14).unwrap();
        h.put_back(&chat, &paper, at);
        assert!(h.take(&ids(&["c"]), 15).is_some(), "presented again in the next turn: put back as usual");
    }
}
