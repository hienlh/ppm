//! The wake queue's `ai-messages` source: messages managers wrote to the PPM Assistant (`message_assistant`, a card's
//! `needs`) start a turn of the Assistant's main session through the one door PPM starts its turns by (`wake.rs`), so they
//! share its hourly cap, quiet hours (an urgent message passes them), retries and batching with other news.
use super::store::{self, Row};
use crate::{
    assistant::wake::{WakeItem, WakeSource},
    Server,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) const SOURCE_NAME: &str = "ai-messages";
/// The opening line of a turn that carries only AI messages (other news keeps its own opener).
pub(crate) const OPENER: &str = "[PPM] Message from a manager chat — details are in the context.";

pub(crate) struct AiMessageSource {
    s: Server,
}

impl AiMessageSource {
    pub(crate) fn new(s: Server) -> Arc<Self> {
        Arc::new(Self { s })
    }
    fn db(&self) -> Option<crate::storage::Db> {
        crate::storage::open_known(&self.s.home, Some(self.s.db_id)).ok()
    }
    fn main(&self) -> Option<String> {
        crate::assistant::sessions::main_id(&*self.db()?).ok().flatten()
    }
    fn rows(&self) -> Vec<Row> {
        self.db().and_then(|db| store::pending_for_assistant(&db).ok()).unwrap_or_default()
    }
}

/// The notice a queued message becomes, as `wake_context` and the opener's block read it.
pub(crate) fn news_of(r: &Row) -> Value {
    json!({
        "kind": "ai_message", "key": r.id, "id": r.id, "project": r.from_project, "sessionId": r.from_session,
        "title": r.from_title, "at": r.created_at, "text": r.text, "about": r.about, "urgent": r.urgent, "via": r.via,
    })
}

/// The notice with what PPM found on the card it names (`about.card`), so the Assistant's turn says plainly which Settings
/// changes the user's press on that card allows, or why it allows none. Only a hint: `settings_set` checks the card again.
pub(crate) fn with_grant(db: &rusqlite::Connection, mut news: Value, now: i64) -> Value {
    if let Some(cited) = crate::assistant::card_grant::cited(std::slice::from_ref(&news)).into_iter().next() {
        news["grant"] = crate::assistant::card_grant::preview(db, &cited, now);
    }
    news
}

impl WakeSource for AiMessageSource {
    fn name(&self) -> &'static str {
        SOURCE_NAME
    }
    fn sessions(&self) -> Vec<String> {
        if self.rows().is_empty() {
            return vec![];
        }
        self.main().into_iter().collect()
    }
    fn pending(&self, session_id: &str) -> Vec<WakeItem> {
        let Some(main) = self.main() else { return vec![] };
        if self.s.chats.canonical_of(session_id) != self.s.chats.canonical_of(&main) {
            return vec![];
        }
        let db = self.db();
        let now = crate::assistant::startup::now_ms();
        self.rows()
            .iter()
            .map(|r| {
                let news = match &db {
                    Some(db) => with_grant(db, news_of(r), now),
                    None => news_of(r),
                };
                WakeItem { key: r.id.clone(), at: r.created_at, urgent: r.urgent, cap_exempt: false, watch: None, news: Some(news) }
            })
            .collect()
    }
    fn delivered(&self, _session_id: &str, items: &[WakeItem], _text: &str) {
        if let Some(db) = self.db() {
            let now = crate::assistant::startup::now_ms();
            for item in items {
                let _ = store::mark_delivered(&db, &item.key, now);
            }
        }
    }
    fn ended(&self, _session_id: &str, items: &[WakeItem], by: &str) {
        if let Some(db) = self.db() {
            let now = crate::assistant::startup::now_ms();
            for item in items {
                let _ = store::mark_ended(&db, &item.key, by, now);
            }
        }
    }
    fn failed(&self, _session_id: &str, items: &[WakeItem], why: &str) -> bool {
        let Some(db) = self.db() else { return true };
        let mut again = false;
        for item in items {
            match store::failed_attempt(&db, &item.key, why) {
                Ok(true) | Err(_) => again = true,
                Ok(false) => log_warn!("ai-messages", "message {}: the Assistant could not be woken after {} tries; given up", item.key, store::MAX_ATTEMPTS),
            }
        }
        again
    }
}

/// Wakes the Assistant's main session as soon as the queue lets it: a message was just queued for it.
pub(crate) fn schedule(s: &Server) {
    let Some(started) = crate::assistant::startup::started() else { return };
    let main = crate::storage::open_known(&s.home, Some(s.db_id)).ok().and_then(|db| crate::assistant::sessions::main_id(&db).ok().flatten());
    if let Some(main) = main {
        started.queue.schedule(&main);
    }
}
