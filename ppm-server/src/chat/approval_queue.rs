//! Only the visible card goes in the reconnect snapshot. Provider requests take priority,
//! while PPM requests can still be settled by their HTTP brokers while waiting.
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch, Notify};

static NEXT_CLAIM_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Every resolution published per request id (lifecycle reason, approved), for tests: the lifecycle port is one global
/// that other tests replace, so a test reads what was published for its own request here.
#[cfg(test)]
pub(super) static RESOLVED_LOG: std::sync::LazyLock<Mutex<HashMap<String, Vec<(&'static str, bool)>>>> =
    std::sync::LazyLock::new(Default::default);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClaimPhase {
    /// Claimed by a caller (WS / HTTP / Telegram / extension timeout); queued for the actor and
    /// not yet dispatched to the provider. May be atomically cancelled by its owner before dispatch.
    Queued(u64),
    /// Actor verified the claim token and is actively writing to the provider (or answering a held
    /// card). Only the actor may move a request out of `Dispatching`.
    Dispatching(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ClaimOutcome {
    /// Caller exclusively claimed the open provider card under `token`.
    Claimed { card: Value, token: u64 },
    /// Card is still pending in `Cards`, but another caller's claim (`Queued` or `Dispatching`) is
    /// currently in flight. Callers must NOT treat this as definitive stale or close the DB card.
    Busy,
    /// Card is definitively absent (already finished/withdrawn/expired) or is a non-provider card
    /// (`ppm:*` or `origin == "endpoint"`).
    Missing,
}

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
    /// Epoch ms when the currently visible `state["pendingApproval"]` card took the slot (`approvalHeldAt`).
    shown_since: Option<i64>,
    /// Exclusive claim state for each in-flight provider approval request.
    claims: HashMap<String, ClaimPhase>,
    /// Decisions the provider took whose durable card write is not stored yet. Each has one writer, the task
    /// `hold_persist` was called for; anyone else only nudges it and watches for the write, so nothing a caller
    /// holds can be left behind when the caller is dropped. They outlive the turn: the mirrored card waits on them.
    persists: HashMap<String, PersistEntry>,
    /// Forced declines in flight (`DeclineGuard`): a superseded card whose decline is being written. Like a dispatch, its
    /// card is left to the decline's owner by `close`.
    declining: std::collections::HashSet<String>,
    /// Set once the chat is deleted (`close`), and never unset: no card is admitted any more (`offer` refuses, `claim`
    /// finds nothing to claim), nothing is shown, and the cards whose decision was in flight are left to their owners,
    /// which end them (this is what a dispatch or decline given back ends its card with).
    closing: Option<Closing>,
    /// The running turn is one TS runs outside the chat socket (`TurnOrigin::Internal`): its cards are shown in the chat
    /// only, and no lifecycle listener (watches, Telegram, attention) hears of them. The actor sets it per turn.
    pub(super) quiet: bool,
    /// The running turn's replay (TS `entry.turnEvents`): a provider's card is numbered and kept in it when shown.
    pub(super) replay: super::turn_replay::TurnReplay,
}

/// What ending a closed chat's card needs, kept by `close` for a dispatch that is given back afterwards.
#[derive(Clone)]
pub(super) struct Closing {
    pub(super) state: Arc<Mutex<Value>>,
    pub(super) events: broadcast::Sender<Value>,
    pub(super) reason: &'static str,
}

/// What callers see of a pending durable write: a nudge for its writer, and whether it has been stored.
struct PersistEntry {
    nudge: Arc<Notify>,
    written: watch::Receiver<bool>,
    /// The decision the provider took (`socket::decision_key`), so a caller can tell its own from another's.
    decision: Value,
}

/// The writer's side of a pending durable write (`Cards::hold_persist`).
pub(super) struct PersistWriter {
    pub(super) nudge: Arc<Notify>,
    pub(super) written: watch::Sender<bool>,
}

/// Owns a request's `Dispatching(token)` while the actor writes the decision to the provider and settles it. Dropped
/// at any point — the write failed, or the actor's future went away mid-await — it hands the request back
/// (`Dispatching(token) -> Open`), unless the decision already moved it on (finished, or a newer claim): the release
/// is checked against the token, so it never undoes anything but its own dispatch.
pub(super) struct DispatchGuard {
    cards: Arc<Mutex<Cards>>,
    id: String,
    token: u64,
}

impl DispatchGuard {
    /// `begin_dispatch`, owned by the returned guard; `None` when the claim is not `Queued(token)`.
    pub(super) fn begin(cards: &Arc<Mutex<Cards>>, id: &str, token: u64) -> Option<Self> {
        cards.lock().unwrap().begin_dispatch(id, token).then(|| Self { cards: cards.clone(), id: id.to_owned(), token })
    }
}

/// Owns a forced decline (a superseded card the provider is told to decline) while it is written: a chat closed
/// meanwhile leaves the card to it (`Cards::close`). The decline's task ends the card on success; dropped without that
/// (the write failed, or the task went away), the guard ends a card a close left as the close ends every card.
pub(super) struct DeclineGuard {
    cards: Arc<Mutex<Cards>>,
    id: String,
}

impl DeclineGuard {
    /// `None` once the chat is closed: the close ended the card, so no decline is to be written for it. The check and
    /// the ownership are one critical section, so a close either finds the card owned or the decline never begins.
    pub(super) fn begin(cards: &Arc<Mutex<Cards>>, id: &str) -> Option<Self> {
        let mut guard = cards.lock().unwrap();
        if guard.closing.is_some() {
            return None;
        }
        guard.declining.insert(id.to_owned());
        Some(Self { cards: cards.clone(), id: id.to_owned() })
    }
}

impl Drop for DeclineGuard {
    fn drop(&mut self) {
        let id = self.id.clone();
        give_back(&self.cards, &id, |cards| {
            cards.declining.remove(&id);
            true
        });
    }
}

/// An owner's give-back (`release`, which answers whether the card is now unowned) and, on a closed chat, the end of
/// the card it leaves, as one critical section taken state then cards: no cleanup can see the card unowned before the
/// close's reason is published for it, so it ends once, as the close ends every card (Hold 14). On an open chat the
/// give-back needs only the cards lock, and the check that the chat is open is under that same lock.
fn give_back(cards: &Arc<Mutex<Cards>>, id: &str, mut release: impl FnMut(&mut Cards) -> bool) {
    let closing = {
        let mut guard = cards.lock().unwrap();
        match guard.closing.clone() {
            None => {
                release(&mut guard);
                return;
            }
            Some(closing) => closing,
        }
    };
    // Still the owner here: whatever ends cards meanwhile leaves this one alone.
    let mut state = closing.state.lock().unwrap();
    let mut guard = cards.lock().unwrap();
    if release(&mut guard) && guard.has(&state, id) {
        guard.finish(&mut state, &closing.events, id, Some(ResolvedCard::ended(false, closing.reason, true)));
    }
}

impl std::fmt::Debug for DispatchGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DispatchGuard({}, {})", self.id, self.token)
    }
}

impl Drop for DispatchGuard {
    /// On a chat closed while this dispatch was in flight, a dispatch given back with no decision taken (the write
    /// failed, or nothing was written) ends its card as the close ended every other one, in the give-back's own
    /// critical section (`give_back`).
    fn drop(&mut self) {
        let (id, token) = (self.id.clone(), self.token);
        give_back(&self.cards, &id, |cards| cards.release_dispatch(&id, token) && !cards.persists.contains_key(&id));
    }
}

/// The kind of a card answered only with a password typed into PPM.
fn password_kind(card: &Value) -> Option<&'static str> {
    match card["tool"].as_str() {
        Some("ppm:db_execute") => Some("db_execute"),
        Some("ppm:vault") => Some("vault"),
        _ => None,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn is_ppm(card: &Value) -> bool {
    matches!(
        card["tool"].as_str(),
        Some("ppm:session_collab" | "ppm:db_execute" | "ppm:vault")
    )
}

impl Cards {
    /// TS `approvals.show`: a provider's card is numbered and kept for the turn's replay (`bufferAndBroadcast`); one of
    /// PPM's own is not (`isPpmApproval`: the tool call's card shows what it asks, `session_state` holds the card).
    fn publish_shown(
        quiet: bool,
        replay: &mut super::turn_replay::TurnReplay,
        state: &mut Value,
        events: &broadcast::Sender<Value>,
        mut card: Value,
    ) {
        use crate::assistant::telegram::ports::{self, Lifecycle};
        if let (false, Some(ports), Some(session), Some(request)) =
            (quiet, ports::get(), state["sessionId"].as_str(), card["requestId"].as_str())
        {
            // A `db_execute` or vault card takes a password typed into PPM: listeners only hear that the chat waits.
            let _ = ports.lifecycle.send(match password_kind(&card) {
                Some(kind) => Lifecycle::PpmOnlyCardShown { session_id: session.into(), request_id: request.into(), kind, title: None },
                None => Lifecycle::ApprovalShown { session_id: session.into(), request_id: request.into(), card: card.clone() },
            });
        }
        if !is_ppm(&card) {
            replay.number(state, &mut card);
        }
        let _ = events.send(card);
    }

    /// A card that waits behind another: listeners hear it now (a provider card, or a session tool's card; a password
    /// card says nothing until shown).
    fn publish_queued(quiet: bool, state: &Value, card: &Value) {
        use crate::assistant::telegram::ports::{self, Lifecycle};
        if quiet || password_kind(card).is_some() {
            return;
        }
        if let (Some(ports), Some(session)) = (ports::get(), state["sessionId"].as_str()) {
            let _ = ports.lifecycle.send(Lifecycle::ApprovalQueued { session_id: session.into(), card: card.clone() });
        }
    }

    fn publish_resolved(quiet: bool, state: &Value, events: &broadcast::Sender<Value>, request_id: &str, r: ResolvedCard) {
        use crate::assistant::telegram::ports::{self, Lifecycle};
        #[cfg(test)]
        RESOLVED_LOG.lock().unwrap().entry(request_id.to_owned()).or_default().push((r.reason, r.approved));
        let by = (r.reason == "answered").then_some(r.by).flatten();
        if let (false, Some(ports), Some(session)) = (quiet, ports::get(), state["sessionId"].as_str()) {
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

    pub(super) fn has(&self, state: &Value, id: &str) -> bool {
        state["pendingApproval"]["requestId"] == id
            || self.provider.iter().any(|c| c["requestId"] == id)
            || self.ppm.iter().any(|c| c["requestId"] == id)
    }

    pub(super) fn queued_count(&self) -> usize {
        self.provider.len() + self.ppm.len()
    }

    pub(super) fn shown_since(&self) -> Option<i64> {
        self.shown_since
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

    /// Atomically claims one waiting provider card (`Open -> Queued(token)`).
    /// Distinguishes an in-flight claim (`Busy`, card still exists so callers must NOT mark the DB
    /// card stale) from a definitively absent or non-provider card (`Missing`).
    pub(super) fn claim(&mut self, state: &Value, id: &str) -> ClaimOutcome {
        // The provider has decided; only the durable write is left, and only its writer writes it.
        if self.persists.contains_key(id) {
            return ClaimOutcome::Busy;
        }
        // A closed chat takes no answer: a card still here is its owner's.
        if self.closing.is_some() {
            return if self.find(state, id).is_some() { ClaimOutcome::Busy } else { ClaimOutcome::Missing };
        }
        let Some(card) = self.find(state, id) else {
            return ClaimOutcome::Missing;
        };
        if is_ppm(&card) || card["origin"] == "endpoint" {
            return ClaimOutcome::Missing;
        }
        if self.claims.contains_key(id) {
            return ClaimOutcome::Busy;
        }
        let token = NEXT_CLAIM_TOKEN.fetch_add(1, Ordering::Relaxed);
        self.claims.insert(id.to_owned(), ClaimPhase::Queued(token));
        ClaimOutcome::Claimed { card, token }
    }

    /// Atomically cancels an owned claim ONLY if it is still `Queued(token)` (not yet popped and
    /// dispatched by the actor). If the actor has already transitioned the claim to
    /// `Dispatching(token)`, ownership remains with the actor and this returns `false`.
    pub(super) fn cancel_queued(&mut self, id: &str, token: u64) -> bool {
        if self.claims.get(id) == Some(&ClaimPhase::Queued(token)) {
            self.claims.remove(id);
            return true;
        }
        false
    }

    /// Actor-only transition `Queued(token) -> Dispatching(token)`. Returns `false` if the claim
    /// was already cancelled before dispatch, belongs to a different token, or is already gone;
    /// the actor MUST NOT write to the provider when this returns `false`.
    pub(super) fn begin_dispatch(&mut self, id: &str, token: u64) -> bool {
        if let Some(phase) = self.claims.get_mut(id) {
            if *phase == ClaimPhase::Queued(token) {
                *phase = ClaimPhase::Dispatching(token);
                return true;
            }
        }
        false
    }

    /// Actor-only rollback `Dispatching(token) -> Open` when writing the decision to the provider
    /// fails, allowing a future caller to retry.
    pub(super) fn release_dispatch(&mut self, id: &str, token: u64) -> bool {
        if self.claims.get(id) == Some(&ClaimPhase::Dispatching(token)) {
            self.claims.remove(id);
            return true;
        }
        false
    }

    /// Records that the provider took a decision for `id` whose card is still to be written, before anything is
    /// written: from here every claim on `id` is busy (no second provider write) and the returned writer is the
    /// only one that writes it.
    pub(super) fn hold_persist(&mut self, id: &str, decision: Value) -> PersistWriter {
        let nudge = Arc::new(Notify::new());
        let (tx, rx) = watch::channel(false);
        self.persists.insert(id.to_owned(), PersistEntry { nudge: nudge.clone(), written: rx, decision });
        PersistWriter { nudge, written: tx }
    }

    /// A pending durable write's nudge, its outcome and the decision it stores, for a caller that wants it written
    /// now; nothing is held.
    pub(super) fn persist_watch(&self, id: &str) -> Option<(Arc<Notify>, watch::Receiver<bool>, Value)> {
        self.persists.get(id).map(|e| (e.nudge.clone(), e.written.clone(), e.decision.clone()))
    }

    /// The writer is done with `id`: stored, or given up.
    pub(super) fn end_persist(&mut self, id: &str) {
        self.persists.remove(id);
    }

    /// Whether a decision the provider took for `id` still waits for its durable write.
    pub(super) fn persist_waiting(&self, id: &str) -> bool {
        self.persists.contains_key(id)
    }

    #[cfg(test)]
    pub(super) fn claim_phase(&self, id: &str) -> Option<ClaimPhase> {
        self.claims.get(id).copied()
    }

    pub(super) fn is_ppm_card(card: &Value) -> bool {
        is_ppm(card)
    }

    pub(super) fn offer(
        &mut self,
        state: &mut Value,
        events: &broadcast::Sender<Value>,
        card: Value,
    ) -> Option<Value> {
        // Refused, with nothing published, once the chat is closed; callers that act before offering ask `is_closed`
        // first, under the same state lock.
        if self.closing.is_some() {
            return None;
        }
        let current = &mut state["pendingApproval"];
        if current.is_null() {
            *current = card.clone();
            self.shown_since = Some(now_ms());
        } else if is_ppm(&card) {
            Self::publish_queued(self.quiet, state, &card);
            self.ppm.push_back(card);
            return None;
        } else if is_ppm(current) {
            self.ppm
                .push_front(std::mem::replace(current, card.clone()));
            self.shown_since = Some(now_ms());
        } else {
            Self::publish_queued(self.quiet, state, &card);
            self.provider.push_back(card);
            return None;
        }
        Self::publish_shown(self.quiet, &mut self.replay, state, events, card.clone());
        Some(card)
    }

    pub(super) fn finish(
        &mut self,
        state: &mut Value,
        events: &broadcast::Sender<Value>,
        id: &str,
        resolved: Option<ResolvedCard>,
    ) -> Option<Value> {
        self.claims.remove(id);
        if state["pendingApproval"]["requestId"] != id {
            let before = self.ppm.len() + self.provider.len();
            self.ppm.retain(|card| card["requestId"] != id);
            self.provider.retain(|card| card["requestId"] != id);
            if self.ppm.len() + self.provider.len() < before {
                if let Some(mut r) = resolved {
                    // A card that was never shown on screen still emits lifecycle ApprovalResolved,
                    // without sending a spurious WS approval_resolved for a hidden card.
                    r.announce_ws = false;
                    Self::publish_resolved(self.quiet, state, events, id, r);
                }
            }
            return None;
        }
        if let Some(mut r) = resolved {
            // TS denies an extension's card nobody watches at once and keeps its end in the replay beside it
            // (`bufferAndBroadcast` of `approval_resolved`); every other end is only broadcast.
            let replayed = (r.announce_ws && state["pendingApproval"]["approved"] == false).then(|| {
                r.announce_ws = false;
                json!({"type":"approval_resolved","requestId":id,"approved":r.approved,"answers":r.answers})
            });
            Self::publish_resolved(self.quiet, state, events, id, r);
            if let Some(mut frame) = replayed {
                self.replay.number(state, &mut frame);
                let _ = events.send(frame);
            }
        }
        // A closed chat shows nothing more: what is left queued is in flight and ends on its own.
        let next = if self.closing.is_some() { None } else { self.provider.pop_front().or_else(|| self.ppm.pop_front()) };
        state["pendingApproval"] = next.clone().unwrap_or(Value::Null);
        self.shown_since = next.as_ref().map(|_| now_ms());
        if let Some(card) = &next {
            Self::publish_shown(self.quiet, &mut self.replay, state, events, card.clone());
        }
        next
    }

    /// Whether the chat is closed (`close`): checked under the chat's state lock before anything a card's admission does.
    pub(super) fn is_closed(&self) -> bool {
        self.closing.is_some()
    }

    /// A deleted chat's `clear_all`, except for the cards whose decision is in flight: a dispatch writing it to the
    /// provider (`Dispatching`), a decision the provider took whose writer still has to store it and end the card
    /// (`persists`), or a forced decline being written (`declining`). Those stay for their owner, which publishes how
    /// each really ended (the writer `answered`, a decline `superseded_by_message`, a dispatch or decline given back
    /// `closing.reason`), so every card ends once and a card the provider acted on is never announced as cancelled first.
    /// From here the chat is closed for good.
    pub(super) fn close(&mut self, state: &mut Value, events: &broadcast::Sender<Value>, closing: Closing) {
        let reason = closing.reason;
        self.closing = Some(closing);
        self.end_all(state, events, reason, true);
    }

    /// Clears the visible card and every queued card, emitting `Lifecycle::ApprovalResolved` for each. On a closed chat
    /// the cards whose owner still holds them stay for it, as `close` left them.
    pub(super) fn clear_all(
        &mut self,
        state: &mut Value,
        events: &broadcast::Sender<Value>,
        reason: &'static str,
        announce_ws: bool,
    ) {
        self.end_all(state, events, reason, announce_ws);
    }

    fn end_all(&mut self, state: &mut Value, events: &broadcast::Sender<Value>, reason: &'static str, announce_ws: bool) {
        let closed = self.closing.is_some();
        if closed {
            self.claims.retain(|_, phase| matches!(phase, ClaimPhase::Dispatching(_)));
        } else {
            self.claims.clear();
        }
        let (claims, persists, declining) = (&self.claims, &self.persists, &self.declining);
        let kept = |card: &Value| {
            closed
                && card["requestId"].as_str().is_some_and(|id| claims.contains_key(id) || persists.contains_key(id) || declining.contains(id))
        };
        if !state["pendingApproval"].is_null() && !kept(&state["pendingApproval"]) {
            let id = state["pendingApproval"]["requestId"].as_str().map(str::to_owned);
            state["pendingApproval"] = Value::Null;
            self.shown_since = None;
            if let Some(id) = id {
                Self::publish_resolved(self.quiet, state, events, &id, ResolvedCard::ended(false, reason, announce_ws));
            }
        }
        let mut ended = Vec::new();
        for queue in [&mut self.provider, &mut self.ppm] {
            queue.retain(|card| {
                let keep = kept(card);
                if !keep {
                    ended.extend(card["requestId"].as_str().map(str::to_owned));
                }
                keep
            });
        }
        for id in ended {
            Self::publish_resolved(self.quiet, state, events, &id, ResolvedCard::ended(false, reason, false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_provider_card_is_numbered_and_replayed_and_ppm_cards_and_ordinary_ends_are_not() {
        let (events, mut received) = broadcast::channel(12);
        let mut cards = Cards::default();
        let mut state = json!({"sessionId": "s1", "pendingApproval": null, "streamSeq": 7});
        cards.offer(&mut state, &events, json!({"type":"approval_request","requestId":"db","tool":"ppm:db_execute"}));
        assert!(received.try_recv().unwrap().get("streamSeq").is_none(), "PPM's own card is not numbered");
        // A provider card takes the slot from a PPM card, and is numbered as it is shown.
        cards.offer(&mut state, &events, json!({"type":"approval_request","requestId":"a","tool":"Bash"}));
        assert_eq!(received.try_recv().unwrap()["streamSeq"], 8);
        assert!(state["pendingApproval"].get("streamSeq").is_none(), "the slot keeps the card as it came");
        cards.finish(&mut state, &events, "a", Some(ResolvedCard::answered(false, Some("ws".into()), None)));
        assert!(received.try_recv().unwrap().get("streamSeq").is_none(), "an answered card's end is only broadcast");
        let back = received.try_recv().unwrap();
        assert_eq!((back["requestId"].as_str(), back.get("streamSeq")), (Some("db"), None), "the PPM card returns, unnumbered");
        cards.finish(&mut state, &events, "db", Some(ResolvedCard::answered(true, Some("ws".into()), None)));
        assert!(received.try_recv().unwrap().get("streamSeq").is_none());
        // An extension's turn nobody watches: the card comes marked denied, and its end is kept beside it.
        cards.offer(&mut state, &events, json!({"type":"approval_request","requestId":"x","tool":"Bash","approved":false}));
        assert_eq!(received.try_recv().unwrap()["streamSeq"], 9);
        cards.finish(&mut state, &events, "x", Some(ResolvedCard::answered(false, Some("extension".into()), None)));
        let end = received.try_recv().unwrap();
        assert_eq!((end["type"].as_str(), end["streamSeq"].as_u64()), (Some("approval_resolved"), Some(10)));
        let replay = cards.replay.frame(10).unwrap();
        let kinds: Vec<_> = replay["events"].as_array().unwrap().iter().map(|e| (e["type"].as_str().unwrap(), e["requestId"].as_str().unwrap())).collect();
        assert_eq!(kinds, [("approval_request", "a"), ("approval_request", "x"), ("approval_resolved", "x")]);
    }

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
    fn claim_state_machine_enforces_ownership_busy_cancel_and_dispatch() {
        let (events, _rx) = broadcast::channel(8);
        let mut cards = Cards::default();
        let mut state = json!({"pendingApproval": null});
        cards.offer(&mut state, &events, json!({"requestId":"v1","tool":"ppm:vault"}));
        cards.offer(&mut state, &events, json!({"requestId":"d1","tool":"ppm:db_execute"}));
        cards.offer(&mut state, &events, json!({"requestId":"c1","tool":"ppm:session_collab"}));
        cards.offer(&mut state, &events, json!({"requestId":"e1","tool":"Bash","origin":"endpoint"}));
        cards.offer(&mut state, &events, json!({"requestId":"p1","tool":"Bash","input":{"command":"echo hi"}}));
        assert!(cards.find(&state, "v1").is_some());
        assert!(cards.find(&state, "p1").is_some());
        assert_eq!(cards.claim(&state, "v1"), ClaimOutcome::Missing);
        assert_eq!(cards.claim(&state, "d1"), ClaimOutcome::Missing);
        assert_eq!(cards.claim(&state, "c1"), ClaimOutcome::Missing);
        assert_eq!(cards.claim(&state, "e1"), ClaimOutcome::Missing);
        assert_eq!(cards.claim(&state, "absent"), ClaimOutcome::Missing);

        // Open -> Queued(t1); competing caller sees Busy (not Missing).
        let t1 = match cards.claim(&state, "p1") {
            ClaimOutcome::Claimed { token, .. } => token,
            other => panic!("expected Claimed, got {other:?}"),
        };
        assert_eq!(cards.claim_phase("p1"), Some(ClaimPhase::Queued(t1)));
        assert_eq!(cards.claim(&state, "p1"), ClaimOutcome::Busy);

        // Wrong token cannot cancel or begin_dispatch.
        assert!(!cards.cancel_queued("p1", t1 + 999));
        assert!(!cards.begin_dispatch("p1", t1 + 999));
        assert_eq!(cards.claim_phase("p1"), Some(ClaimPhase::Queued(t1)));

        // Owner cancels while Queued(t1) -> Open; delayed actor with t1 is refused by begin_dispatch.
        assert!(cards.cancel_queued("p1", t1));
        assert_eq!(cards.claim_phase("p1"), None);
        assert!(!cards.begin_dispatch("p1", t1));

        // Retry claims Open -> Queued(t2); actor moves Queued(t2) -> Dispatching(t2).
        let t2 = match cards.claim(&state, "p1") {
            ClaimOutcome::Claimed { token, .. } => token,
            other => panic!("expected Claimed, got {other:?}"),
        };
        assert_ne!(t1, t2);
        assert!(cards.begin_dispatch("p1", t2));
        assert_eq!(cards.claim_phase("p1"), Some(ClaimPhase::Dispatching(t2)));
        assert_eq!(cards.claim(&state, "p1"), ClaimOutcome::Busy);

        // Once Dispatching(t2), caller timeout/cancel CANNOT release ownership and begin_dispatch cannot run twice.
        assert!(!cards.cancel_queued("p1", t2));
        assert!(!cards.begin_dispatch("p1", t2));
        assert_eq!(cards.claim_phase("p1"), Some(ClaimPhase::Dispatching(t2)));

        // Actor rollback on write failure: Dispatching(t2) -> Open.
        assert!(!cards.release_dispatch("p1", t1));
        assert!(cards.release_dispatch("p1", t2));
        assert_eq!(cards.claim_phase("p1"), None);

        // Final claim -> Dispatching(t3) -> finish -> Missing.
        let t3 = match cards.claim(&state, "p1") {
            ClaimOutcome::Claimed { token, .. } => token,
            other => panic!("expected Claimed, got {other:?}"),
        };
        assert!(cards.begin_dispatch("p1", t3));
        cards.finish(&mut state, &events, "p1", None);
        assert_eq!(cards.claim_phase("p1"), None);
        assert_eq!(cards.claim(&state, "p1"), ClaimOutcome::Missing);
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
        assert_eq!(cards.shown_since(), None);
    }

    #[test]
    fn shown_since_stays_stable_while_card_is_held_and_updates_on_promotion() {
        let (events, _rx) = broadcast::channel(8);
        let mut cards = Cards::default();
        let mut state = json!({"sessionId": "s1", "pendingApproval": null});
        assert_eq!(cards.shown_since(), None);
        cards.offer(&mut state, &events, json!({"requestId":"r1","tool":"Bash"}));
        let t1 = cards.shown_since().expect("timestamp recorded on offer");
        cards.offer(&mut state, &events, json!({"requestId":"r2","tool":"AskUserQuestion"}));
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(cards.shown_since(), Some(t1), "queued card and elapsed time must not move shown_since");
        cards.finish(&mut state, &events, "r1", Some(ResolvedCard::answered(true, Some("ws".into()), None)));
        let t2 = cards.shown_since().expect("timestamp recorded when next card promoted");
        assert!(t2 > t1, "promoted card gets a fresh shown_since ({t2} > {t1})");
        std::thread::sleep(std::time::Duration::from_millis(15));
        assert_eq!(cards.shown_since(), Some(t2));
        cards.finish(&mut state, &events, "r2", Some(ResolvedCard::answered(true, Some("ws".into()), None)));
        assert_eq!(cards.shown_since(), None);
    }
}
