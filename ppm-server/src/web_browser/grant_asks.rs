//! One browser card per chat at a time. A chat's AI often fires several `browser_*` calls close together; each
//! one that finds no grant would ask on its own card (and all but the first would be refused as "busy"). Instead the
//! first call asks and every call that arrives while its card waits shares that one answer: all proceed on an Allow,
//! all are refused on anything else.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

/// What the shared card ended with: `Ok` when the chat may use the browser, else what the AI reads.
pub type AskOutcome = Result<(), String>;

#[derive(Default)]
pub struct GrantAsks {
    open: Mutex<HashMap<String, watch::Receiver<Option<AskOutcome>>>>,
}

/// The call that asks. Dropping it (answered or not) closes the card's slot for its chat.
pub struct Asker {
    asks: Arc<GrantAsks>,
    session: String,
    tx: watch::Sender<Option<AskOutcome>>,
}

pub enum Place {
    /// Nobody is asking for this chat: this call asks.
    Asker(Asker),
    /// A card for this chat already waits: wait for its outcome with [`wait_for_outcome`].
    Waiter(watch::Receiver<Option<AskOutcome>>),
}

impl GrantAsks {
    pub fn join(self: &Arc<Self>, session: &str) -> Place {
        let mut open = self.open.lock().unwrap();
        if let Some(rx) = open.get(session) {
            return Place::Waiter(rx.clone());
        }
        let (tx, rx) = watch::channel(None);
        open.insert(session.to_owned(), rx);
        Place::Asker(Asker { asks: self.clone(), session: session.to_owned(), tx })
    }

    #[cfg(test)]
    pub fn is_asking(&self, session: &str) -> bool {
        self.open.lock().unwrap().contains_key(session)
    }
}

impl Asker {
    /// Hands the outcome to every call waiting on this card.
    pub fn finish(self, outcome: AskOutcome) {
        let _ = self.tx.send(Some(outcome));
    }
}

impl Drop for Asker {
    fn drop(&mut self) {
        self.asks.open.lock().unwrap().remove(&self.session);
    }
}

/// The card's outcome; `None` when its asker went away without one (its call was cancelled), so the caller looks again.
pub async fn wait_for_outcome(mut rx: watch::Receiver<Option<AskOutcome>>) -> Option<AskOutcome> {
    rx.wait_for(|v| v.is_some()).await.ok().and_then(|v| v.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn calls_that_arrive_while_a_card_waits_share_its_outcome() {
        let asks = Arc::new(GrantAsks::default());
        let Place::Asker(asker) = asks.join("chat-1") else { panic!("first call asks") };
        let Place::Waiter(w1) = asks.join("chat-1") else { panic!("second call waits") };
        let Place::Waiter(w2) = asks.join("chat-1") else { panic!("third call waits") };
        assert!(matches!(asks.join("chat-2"), Place::Asker(_)), "another chat asks on its own card");
        let (a, b) = (tokio::spawn(wait_for_outcome(w1)), tokio::spawn(wait_for_outcome(w2)));
        asker.finish(Ok(()));
        assert_eq!(a.await.unwrap(), Some(Ok(())));
        assert_eq!(b.await.unwrap(), Some(Ok(())));
        assert!(!asks.is_asking("chat-1"), "the slot closes with the card");
        assert!(matches!(asks.join("chat-1"), Place::Asker(_)), "a later call asks again");
    }

    #[tokio::test]
    async fn a_refusal_reaches_every_waiting_call() {
        let asks = Arc::new(GrantAsks::default());
        let Place::Asker(asker) = asks.join("c") else { panic!() };
        let Place::Waiter(w) = asks.join("c") else { panic!() };
        let waiting = tokio::spawn(wait_for_outcome(w));
        asker.finish(Err("The user said no".into()));
        assert_eq!(waiting.await.unwrap(), Some(Err("The user said no".into())));
    }

    #[tokio::test]
    async fn waiters_look_again_when_the_asking_call_goes_away() {
        let asks = Arc::new(GrantAsks::default());
        let Place::Asker(asker) = asks.join("c") else { panic!() };
        let Place::Waiter(w) = asks.join("c") else { panic!() };
        let waiting = tokio::spawn(wait_for_outcome(w));
        drop(asker);
        assert_eq!(waiting.await.unwrap(), None);
        assert!(matches!(asks.join("c"), Place::Asker(_)));
    }
}
