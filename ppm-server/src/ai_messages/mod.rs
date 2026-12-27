//! Messages between AI chats (ppm/373): a project's manager chat writes to the PPM Assistant (`message_assistant`, or the
//! `needs` field of a blocked card), and the Assistant reads them in a turn PPM starts for it.
//!
//! What holds for every such message:
//! - It is an AI's text, never the user's: it is never encoded as `<ppm-user-words-v1>`, never answers a card, never
//!   spends a card-answer credit and never lifts the Assistant's send pause. The turn it starts is PPM's own (origin
//!   `watch`, provenance `started_by = ppm` with reason `news`), so the Assistant may only message manager chats in it.
//! - A project's manager chat sends one; any other chat only when PPM routes its message to the manager of the
//!   project it names (`collab::route`, `from_kind` `session`), or hands what could not reach there to the Assistant
//!   (`via route_failed`). The text passes `neutralize_ppm_tags`, so it can never open or close a block PPM writes.
//! - Each one passes `guard::check` (the user's level switch, the secret check, the duplicate drop, the hourly cap) and
//!   is kept in `ai_messages` (`store`), whatever the outcome, for the Assistant's history tool.
pub(crate) mod block;
pub(crate) mod blocked;
pub(crate) mod guard;
pub(crate) mod message_assistant;
pub(crate) mod pair_pause;
pub(crate) mod pairs;
pub(crate) mod read_tool;
pub(crate) mod store;
pub(crate) mod wake_source;

use rusqlite::{Connection, TransactionBehavior};
use serde_json::{json, Value};
use store::NewMessage;

/// What became of a message offered to [`enqueue`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outcome {
    Queued(String),
    /// The same text already went there within the hour: that message's id.
    Duplicate(String),
    Refused(String),
}

impl Outcome {
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Self::Queued(id) => json!({"state": "queued", "id": id}),
            Self::Duplicate(id) => json!({"state": "duplicate", "id": id}),
            Self::Refused(reason) => json!({"state": "refused", "reason": reason}),
        }
    }
}

/// Checks and stores `m` in one write transaction (two calls at once cannot both pass the hourly cap). A refused message
/// is kept as `refused` for the history; a duplicate writes nothing. Old rows are pruned on the way. A stored message
/// counts toward its pair's loop guard: the second value is true when it just paused the pair (file the card).
pub(crate) fn enqueue(db: &mut Connection, m: &NewMessage, now: i64) -> rusqlite::Result<(Outcome, bool)> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    store::prune(&tx, now)?;
    let mut paused_now = false;
    let out = match guard::check(&tx, m, now)? {
        guard::Verdict::Pass => {
            let id = store::insert(&tx, m, "queued", None, now)?;
            // Only two AIs answering each other count; PPM's own passes never do (`pairs::counts_via`).
            if pairs::counts_via(m.via) {
                let subject = pairs::subject(m.about.as_ref());
                paused_now = pairs::count(&tx, &m.from_session, &guard::pair_member(m), subject.as_deref(), now)?;
            }
            Outcome::Queued(id)
        }
        guard::Verdict::Duplicate(id) => Outcome::Duplicate(id),
        guard::Verdict::Refused(reason) => {
            store::insert(&tx, m, "refused", Some(&reason), now)?;
            // Refused because the pair is paused: the user reads it on the pause card, and its sender is told later.
            if reason == pairs::PAUSED_REFUSAL {
                pairs::hold(&tx, &m.from_session, &guard::pair_member(m), &m.from_session, &m.from_project, &m.from_title, &m.text, now)?;
            }
            Outcome::Refused(reason)
        }
        guard::Verdict::Secret(reason) => {
            let kept = NewMessage { text: "[withheld: it looked like it held a secret]".into(), ..m.clone() };
            store::insert(&tx, &kept, "refused", Some(&reason), now)?;
            Outcome::Refused(reason)
        }
    };
    tx.commit()?;
    Ok((out, paused_now))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT);").unwrap();
        db.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
        db
    }
    fn msg(text: &str) -> NewMessage {
        NewMessage {
            from_session: "m1".into(), from_project: "ppm".into(), from_title: "QL PPM".into(), from_kind: "manager",
            to_kind: "assistant", to_project: None, to_session: None, text: text.into(), about: None, urgent: false, via: "tool",
        }
    }

    #[test]
    fn queued_then_duplicate_then_refused_secret_is_withheld() {
        let mut db = db();
        let (Outcome::Queued(id), false) = enqueue(&mut db, &msg("Ask Nxsys to open the design chat"), 1).unwrap() else { panic!() };
        assert_eq!(enqueue(&mut db, &msg("Ask Nxsys to open the design chat"), 2).unwrap().0, Outcome::Duplicate(id));
        let secret = format!("use ghp_{}", "a".repeat(36));
        assert!(matches!(enqueue(&mut db, &msg(&secret), 3).unwrap().0, Outcome::Refused(_)));
        let all = store::list(&db, &store::Filter { limit: 10, ..Default::default() }).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].state, "refused");
        assert!(!all[0].text.contains("ghp_"), "a refused secret is never stored");
    }
}
