use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
#[derive(Clone, Default)]
pub(crate) struct Unread(Arc<Mutex<VecDeque<(String, String, String)>>>, Arc<Mutex<VecDeque<String>>>);
impl Unread {
    pub(crate) fn add(&self, from: &str, to: &str, message: &str) {
        let mut entries = self.0.lock().unwrap();
        if entries.len() >= 5000 {
            entries.pop_front();
        }
        entries.push_back((from.to_owned(), to.to_owned(), message.to_owned()));
    }
    /// A turn took the message (or its delivery failed).
    pub(crate) fn taken(&self, message: &str) {
        self.0.lock().unwrap().retain(|(_, _, id)| id != message);
        let mut taken = self.1.lock().unwrap();
        if taken.len() >= 5000 {
            taken.pop_front();
        }
        taken.push_back(message.to_owned());
    }
    /// The person removed the message from the target's queue before any turn read it: no longer unread, and never taken.
    pub(crate) fn dropped(&self, message: &str) {
        self.0.lock().unwrap().retain(|(_, _, id)| id != message);
    }
    /// Whether a turn of the target has taken this message (the reference's wait `taken()`: its turn was named).
    pub(crate) fn was_taken(&self, message: &str) -> bool {
        self.1.lock().unwrap().iter().any(|id| id == message)
    }
    pub(crate) fn count(&self, from: &str, to: &str, consume: bool) -> usize {
        let mut entries = self.0.lock().unwrap();
        let mut count = 0;
        entries.retain(|(sender, recipient, _)| {
            if sender == from && recipient == to {
                count += 1;
                !consume
            } else {
                true
            }
        });
        count
    }
}
