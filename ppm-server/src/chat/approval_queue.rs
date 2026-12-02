//! Only the visible card goes in the reconnect snapshot. Provider requests take priority,
//! while PPM requests can still be settled by their HTTP brokers while waiting.
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use tokio::sync::broadcast;

#[derive(Default)]
pub(super) struct Cards {
    provider: VecDeque<Value>,
    ppm: VecDeque<Value>,
    /// Provider approval requests already accepted by `answer_approval` and queued for the actor loop.
    claimed: HashSet<String>,
}

fn is_ppm(card: &Value) -> bool {
    matches!(
        card["tool"].as_str(),
        Some("ppm:session_collab" | "ppm:db_execute" | "ppm:vault")
    )
}

impl Cards {
    fn publish(state: &Value, events: &broadcast::Sender<Value>, event: Value, shown: bool) {
        use crate::assistant::telegram::ports::{self, Lifecycle};
        if let (Some(ports), Some(session), Some(request)) =
            (ports::get(), state["sessionId"].as_str(), event["requestId"].as_str()) {
            let transition = if shown {
                Lifecycle::ApprovalShown { session_id: session.into(), request_id: request.into(), card: event.clone() }
            } else {
                Lifecycle::ApprovalResolved {
                    session_id: session.into(), request_id: request.into(), approved: event["approved"]==true,
                    reason: event["reason"].as_str().unwrap_or("answered").into(),
                    by: event["by"].as_str().map(str::to_owned),
                    answers: event.get("answers").filter(|v|!v.is_null()).cloned(),
                }
            };
            let _=ports.lifecycle.send(transition);
        }
        let _=events.send(event);
    }
    pub(super) fn offer(
        &mut self,
        state: &mut Value,
        events: &broadcast::Sender<Value>,
        card: Value,
    ) {
        let current = &mut state["pendingApproval"];
        if current.is_null() {
            *current = card.clone();
        } else if is_ppm(&card) {
            self.ppm.push_back(card);
            return;
        } else if is_ppm(current) {
            self.ppm
                .push_front(std::mem::replace(current, card.clone()));
        } else {
            self.provider.push_back(card);
            return;
        }
        Self::publish(state,events,card,true);
    }

    pub(super) fn find(&self, state: &Value, id: &str) -> Option<Value> {
        if state["pendingApproval"]["requestId"] == id {
            return Some(state["pendingApproval"].clone());
        }
        self.provider
            .iter()
            .chain(self.ppm.iter())
            .find(|card| card["requestId"] == id)
            .cloned()
    }

    pub(super) fn claim_provider(&mut self, state: &Value, id: &str) -> bool {
        if self.claimed.contains(id) {
            return false;
        }
        let Some(card) = self.find(state, id) else {
            return false;
        };
        if is_ppm(&card) {
            return false;
        }
        self.claimed.insert(id.to_owned())
    }

    pub(super) fn unclaim(&mut self, id: &str) {
        self.claimed.remove(id);
    }

    pub(super) fn finish(
        &mut self,
        state: &mut Value,
        events: &broadcast::Sender<Value>,
        id: &str,
        resolved: Option<Value>,
    ) {
        self.claimed.remove(id);
        if state["pendingApproval"]["requestId"] != id {
            self.ppm.retain(|card| card["requestId"] != id);
            self.provider.retain(|card| card["requestId"] != id);
            return;
        }
        if let Some(event) = resolved {
            Self::publish(state,events,event,false);
        }
        let next = self.provider.pop_front().or_else(|| self.ppm.pop_front());
        state["pendingApproval"] = next.clone().unwrap_or(Value::Null);
        if let Some(card) = next {
            Self::publish(state,events,card,true);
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
        let mut state = json!({"pendingApproval": null});
        for (id, tool) in [
            ("db", "ppm:db_execute"),
            ("a", "Bash"),
            ("b", "Read"),
            ("c", "ppm:session_collab"),
        ] {
            cards.offer(&mut state, &events, json!({"requestId":id,"tool":tool}));
        }
        assert_eq!(received.try_recv().unwrap()["requestId"], "db");
        assert_eq!(received.try_recv().unwrap()["requestId"], "a");
        assert!(received.try_recv().is_err());
        cards.finish(&mut state, &events, "c", None);
        for (id, next) in [("a", "b"), ("b", "db")] {
            cards.finish(&mut state, &events, id, None);
            assert_eq!(received.try_recv().unwrap()["requestId"], next);
            assert_eq!(state["pendingApproval"]["requestId"], next);
        }
        cards.finish(&mut state, &events, "db", None);
        assert!(state["pendingApproval"].is_null());
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn claim_provider_is_atomic_and_rejects_ppm_cards() {
        let (events, _rx) = broadcast::channel(8);
        let mut cards = Cards::default();
        let mut state = json!({"pendingApproval": null});
        cards.offer(&mut state, &events, json!({"requestId":"v1","tool":"ppm:vault"}));
        cards.offer(&mut state, &events, json!({"requestId":"d1","tool":"ppm:db_execute"}));
        cards.offer(&mut state, &events, json!({"requestId":"c1","tool":"ppm:session_collab"}));
        cards.offer(&mut state, &events, json!({"requestId":"p1","tool":"Bash","input":{"command":"echo hi"}}));
        assert!(cards.find(&state, "v1").is_some());
        assert!(cards.find(&state, "p1").is_some());
        assert!(!cards.claim_provider(&state, "v1"));
        assert!(!cards.claim_provider(&state, "d1"));
        assert!(!cards.claim_provider(&state, "c1"));
        assert!(cards.claim_provider(&state, "p1"));
        assert!(!cards.claim_provider(&state, "p1"));
        cards.unclaim("p1");
        assert!(cards.claim_provider(&state, "p1"));
        cards.finish(&mut state, &events, "p1", None);
        assert!(!cards.claim_provider(&state, "p1"));
    }
}
