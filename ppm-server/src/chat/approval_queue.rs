//! Only the visible card goes in the reconnect snapshot. Provider requests take priority,
//! while PPM requests can still be settled by their HTTP brokers while waiting.
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use tokio::sync::broadcast;

#[derive(Clone, Debug)]
pub(super) struct ResolvedCard {
    pub(super) approved: bool,
    pub(super) reason: &'static str,
    pub(super) by: Option<String>,
    pub(super) answers: Option<Value>,
    pub(super) announce_ws: bool,
}

impl ResolvedCard {
    pub(super) fn answered(approved: bool, by: Option<String>, answers: Option<Value>) -> Self {
        Self { approved, reason: "answered", by, answers, announce_ws: true }
    }
    pub(super) fn ended(approved: bool, reason: &'static str, announce_ws: bool) -> Self {
        Self { approved, reason, by: None, answers: None, announce_ws }
    }
}

#[derive(Default)]
pub(super) struct Cards {
    provider: VecDeque<Value>,
    ppm: VecDeque<Value>,
    claimed: HashSet<String>,
}

/// The kind of a card answered only with a password typed into PPM.
fn password_kind(card: &Value) -> Option<&'static str> {
    match card["tool"].as_str() {
        Some("ppm:db_execute") => Some("db_execute"),
        Some("ppm:vault") => Some("vault"),
        _ => None,
    }
}

fn is_ppm(card: &Value) -> bool {
    matches!(
        card["tool"].as_str(),
        Some("ppm:session_collab" | "ppm:db_execute" | "ppm:vault")
    )
}

impl Cards {
    fn publish_shown(state: &Value, events: &broadcast::Sender<Value>, card: Value) {
        use crate::assistant::telegram::ports::{self, Lifecycle};
        if let (Some(ports), Some(session), Some(request)) =
            (ports::get(), state["sessionId"].as_str(), card["requestId"].as_str())
        {
            // A `db_execute` or vault card takes a password typed into PPM: listeners only hear that the chat waits.
            let _ = ports.lifecycle.send(match password_kind(&card) {
                Some(kind) => Lifecycle::PpmOnlyCardShown { session_id: session.into(), request_id: request.into(), kind },
                None => Lifecycle::ApprovalShown { session_id: session.into(), request_id: request.into(), card: card.clone() },
            });
        }
        let _ = events.send(card);
    }

    /// A card that waits behind another: listeners hear it now (a provider card, or a session tool's card; a password
    /// card says nothing until shown).
    fn publish_queued(state: &Value, card: &Value) {
        use crate::assistant::telegram::ports::{self, Lifecycle};
        if password_kind(card).is_some() {
            return;
        }
        if let (Some(ports), Some(session)) = (ports::get(), state["sessionId"].as_str()) {
            let _ = ports.lifecycle.send(Lifecycle::ApprovalQueued { session_id: session.into(), card: card.clone() });
        }
    }

    fn publish_resolved(state: &Value, events: &broadcast::Sender<Value>, request_id: &str, r: ResolvedCard) {
        use crate::assistant::telegram::ports::{self, Lifecycle};
        let by = (r.reason == "answered").then_some(r.by).flatten();
        if let (Some(ports), Some(session)) = (ports::get(), state["sessionId"].as_str()) {
            let _ = ports.lifecycle.send(Lifecycle::ApprovalResolved {
                session_id: session.into(),
                request_id: request_id.into(),
                approved: r.approved,
                reason: r.reason.into(),
                by,
                answers: r.answers.clone(),
            });
        }
        if r.announce_ws {
            let _ = events.send(json!({
                "type": "approval_resolved",
                "requestId": request_id,
                "approved": r.approved,
                "answers": r.answers,
            }));
        }
    }

    #[cfg(test)]
    pub(super) fn has(&self, state: &Value, id: &str) -> bool {
        state["pendingApproval"]["requestId"] == id
            || self.provider.iter().any(|c| c["requestId"] == id)
            || self.ppm.iter().any(|c| c["requestId"] == id)
    }

    pub(super) fn queued_count(&self) -> usize {
        self.provider.len() + self.ppm.len()
    }

    pub(super) fn find(&self, state: &Value, id: &str) -> Option<Value> {
        if state["pendingApproval"]["requestId"] == id {
            return Some(state["pendingApproval"].clone());
        }
        self.provider
            .iter()
            .chain(self.ppm.iter())
            .find(|c| c["requestId"] == id)
            .cloned()
    }

    /// Claims one waiting non-password card for a single server-side settlement so two rapid
    /// presses (e.g. Telegram + Assistant mirror) cannot double-settle or double-tally the card.
    pub(super) fn claim(&mut self, state: &Value, id: &str) -> Option<Value> {
        if self.claimed.contains(id) {
            return None;
        }
        let card = self.find(state, id)?;
        if matches!(card["tool"].as_str(), Some("ppm:db_execute" | "ppm:vault")) {
            return None;
        }
        self.claimed.insert(id.to_owned());
        Some(card)
    }

    pub(super) fn unclaim(&mut self, id: &str) {
        self.claimed.remove(id);
    }

    pub(super) fn offer(
        &mut self,
        state: &mut Value,
        events: &broadcast::Sender<Value>,
        card: Value,
    ) -> Option<Value> {
        let current = &mut state["pendingApproval"];
        if current.is_null() {
            *current = card.clone();
        } else if is_ppm(&card) {
            Self::publish_queued(state, &card);
            self.ppm.push_back(card);
            return None;
        } else if is_ppm(current) {
            self.ppm
                .push_front(std::mem::replace(current, card.clone()));
        } else {
            Self::publish_queued(state, &card);
            self.provider.push_back(card);
            return None;
        }
        Self::publish_shown(state, events, card.clone());
        Some(card)
    }

    pub(super) fn finish(
        &mut self,
        state: &mut Value,
        events: &broadcast::Sender<Value>,
        id: &str,
        resolved: Option<ResolvedCard>,
    ) -> Option<Value> {
        self.claimed.remove(id);
        if state["pendingApproval"]["requestId"] != id {
            let before = self.ppm.len() + self.provider.len();
            self.ppm.retain(|card| card["requestId"] != id);
            self.provider.retain(|card| card["requestId"] != id);
            if self.ppm.len() + self.provider.len() < before {
                if let Some(mut r) = resolved {
                    // A card that was never shown on screen still emits lifecycle ApprovalResolved,
                    // without sending a spurious WS approval_resolved for a hidden card.
                    r.announce_ws = false;
                    Self::publish_resolved(state, events, id, r);
                }
            }
            return None;
        }
        if let Some(r) = resolved {
            Self::publish_resolved(state, events, id, r);
        }
        let next = self.provider.pop_front().or_else(|| self.ppm.pop_front());
        state["pendingApproval"] = next.clone().unwrap_or(Value::Null);
        if let Some(card) = &next {
            Self::publish_shown(state, events, card.clone());
        }
        next
    }

    /// Clears the visible card and every queued card, emitting `Lifecycle::ApprovalResolved` for each.
    pub(super) fn clear_all(
        &mut self,
        state: &mut Value,
        events: &broadcast::Sender<Value>,
        reason: &'static str,
        announce_ws: bool,
    ) {
        self.claimed.clear();
        let visible = state["pendingApproval"]["requestId"].as_str().map(str::to_owned);
        state["pendingApproval"] = Value::Null;
        let queued: Vec<String> = self
            .provider
            .drain(..)
            .chain(self.ppm.drain(..))
            .filter_map(|c| c["requestId"].as_str().map(str::to_owned))
            .collect();
        if let Some(id) = visible {
            Self::publish_resolved(state, events, &id, ResolvedCard::ended(false, reason, announce_ws));
        }
        for id in queued {
            Self::publish_resolved(state, events, &id, ResolvedCard::ended(false, reason, false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn provider_cards_take_priority_and_the_pending_db_card_returns() {
        let (events, mut received) = broadcast::channel(12);
        let mut cards = Cards::default();
        let mut state = json!({"sessionId": "s1", "pendingApproval": null});
        for (id, tool) in [
            ("db", "ppm:db_execute"),
            ("a", "Bash"),
            ("b", "Read"),
            ("c", "ppm:session_collab"),
        ] {
            cards.offer(&mut state, &events, json!({"requestId":id,"tool":tool}));
        }
        assert!(cards.has(&state, "a"));
        assert!(cards.has(&state, "b"));
        assert!(cards.has(&state, "db"));
        assert!(cards.has(&state, "c"));
        assert_eq!(received.try_recv().unwrap()["requestId"], "db");
        assert_eq!(received.try_recv().unwrap()["requestId"], "a");
        assert!(received.try_recv().is_err());
        cards.finish(&mut state, &events, "c", Some(ResolvedCard::ended(false, "request_ended", true)));
        assert!(!cards.has(&state, "c"));
        assert!(received.try_recv().is_err(), "queued card removal emits no WS frame");
        for (id, next) in [("a", "b"), ("b", "db")] {
            cards.finish(&mut state, &events, id, Some(ResolvedCard::answered(true, Some("ws".into()), None)));
            let resolved = received.try_recv().unwrap();
            assert_eq!(resolved, json!({"type":"approval_resolved","requestId":id,"approved":true,"answers":null}));
            assert_eq!(received.try_recv().unwrap()["requestId"], next);
            assert_eq!(state["pendingApproval"]["requestId"], next);
        }
        cards.finish(&mut state, &events, "db", Some(ResolvedCard::answered(false, Some("telegram".into()), None)));
        let resolved = received.try_recv().unwrap();
        assert_eq!(resolved, json!({"type":"approval_resolved","requestId":"db","approved":false,"answers":null}));
        assert!(state["pendingApproval"].is_null());
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn clear_all_drops_visible_and_queued_cards_cleanly() {
        let (events, mut received) = broadcast::channel(12);
        let mut cards = Cards::default();
        let mut state = json!({"sessionId": "s1", "pendingApproval": null});
        cards.offer(&mut state, &events, json!({"requestId":"a","tool":"Bash"}));
        cards.offer(&mut state, &events, json!({"requestId":"b","tool":"Read"}));
        let _ = received.try_recv();
        cards.clear_all(&mut state, &events, "cancelled", true);
        assert!(state["pendingApproval"].is_null());
        assert!(!cards.has(&state, "a"));
        assert!(!cards.has(&state, "b"));
        let resolved = received.try_recv().unwrap();
        assert_eq!(resolved, json!({"type":"approval_resolved","requestId":"a","approved":false,"answers":null}));
        assert!(received.try_recv().is_err());
    }
}
