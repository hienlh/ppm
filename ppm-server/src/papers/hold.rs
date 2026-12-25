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

/// One held paper per chat: presenting another replaces it.
#[derive(Clone, Default)]
pub(crate) struct Holds(Arc<Mutex<HashMap<String, Held>>>);

impl Holds {
    pub(crate) fn hold(&self, chat: &str, paper: &str, now: i64) {
        self.0.lock().unwrap().insert(chat.to_owned(), Held { paper: paper.to_owned(), at: now });
    }
    /// The paper held for any of the ids a chat goes by, and the id it is held under.
    pub(crate) fn held(&self, chats: &[String], now: i64) -> Option<(String, String)> {
        let mut map = self.0.lock().unwrap();
        map.retain(|_, h| now - h.at < HOLD_MS && h.at - now < 60_000);
        chats.iter().find_map(|c| map.get(c).map(|h| (c.clone(), h.paper.clone())))
    }
    /// Lets go of `paper` held under `chat` (spent: it stood for its one call).
    pub(crate) fn release(&self, chat: &str, paper: &str) {
        let mut map = self.0.lock().unwrap();
        if map.get(chat).is_some_and(|h| h.paper == paper) {
            map.remove(chat);
        }
    }
    /// The chat's turn ended: whatever it held is let go, so a paper never carries into a later turn.
    pub(crate) fn turn_ended(&self, chat: &str) {
        self.0.lock().unwrap().remove(chat);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_held_paper_belongs_to_its_chat_and_ends_with_the_turn() {
        let h = Holds::default();
        h.hold("chat-a", "P-1", 0);
        assert_eq!(h.held(&ids(&["chat-b"]), 1), None, "another chat holds nothing");
        assert_eq!(h.held(&ids(&["thread-x", "chat-a"]), 1), Some(("chat-a".into(), "P-1".into())), "found under either id");
        h.turn_ended("chat-a");
        assert_eq!(h.held(&ids(&["chat-a"]), 2), None, "never carried into a later turn");
    }

    #[test]
    fn a_hold_lapses_and_releasing_another_paper_keeps_it() {
        let h = Holds::default();
        h.hold("c", "P-1", 0);
        h.release("c", "P-2");
        assert!(h.held(&ids(&["c"]), 10).is_some(), "only the named paper is released");
        h.hold("c", "P-2", 20);
        assert_eq!(h.held(&ids(&["c"]), 21).map(|x| x.1), Some("P-2".into()), "presenting another replaces it");
        assert_eq!(h.held(&ids(&["c"]), 20 + HOLD_MS), None, "lapses after HOLD_MS");
    }
}
