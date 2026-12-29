//! Vault unlock card broker for chat cards (`POST /api/vault/cards/:requestId`,
//! `GET /api/vault/cards/:requestId/prefill`) and live production card requests
//! from `vault_read` / `vault_propose`.
use super::crypto::{zero_bytes, LockedTier};
use super::files::now_ms;
use super::grants::{VaultGrants, VAULT_WINDOW_MINUTES};
use super::service::{
    add_item, get_item_row, is_tier_enabled, is_vault_item_kind, is_vault_tier, list_items_json,
    read_locked, status_json, unlock_sync, UnlockFailure, UnlockResult, VaultError,
};
use crate::{storage, Server};
use axum::http::StatusCode;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};

/// Emitted when a vault card (`read-secure`, `read-sealed`, `propose`) is shown in a chat
/// (`onVaultCardShown` in `vault-unlock-broker.ts`).
#[derive(Clone, Debug)]
pub struct VaultCardShown {
    pub session_id: String,
    pub input: Value,
}

pub const VAULT_CARD_APPROVAL: &str = "ppm:vault";
pub const VAULT_CARD_WAIT_MS: u64 = 10 * 60_000;

/// A test's shorter wait for one chat's card, so its timeout can be driven without waiting ten minutes.
#[cfg(test)]
pub(crate) static TEST_WAIT_MS: std::sync::LazyLock<Mutex<HashMap<String, u64>>> = std::sync::LazyLock::new(Default::default);

/// How long a card of `session_id` waits for the user.
fn card_wait_ms(session_id: &str) -> u64 {
    #[cfg(test)]
    if let Some(ms) = TEST_WAIT_MS.lock().unwrap().get(session_id) {
        return *ms;
    }
    let _ = session_id;
    VAULT_CARD_WAIT_MS
}
const HOUR_MS: i64 = 3_600_000;

fn cards_per_hour(tier: LockedTier) -> usize {
    match tier {
        LockedTier::Secure => 10,
        LockedTier::Sealed => 3,
    }
}

fn is_unattended(origin: Option<&str>) -> bool {
    match origin {
        None => true,
        Some(o) => matches!(o, "watch" | "schedule" | "extension" | "delete"),
    }
}

#[derive(Clone, Debug)]
pub struct VaultRequestContext {
    pub origin: Option<String>,
    pub session_title: Option<String>,
    pub assistant: bool,
}

impl VaultRequestContext {
    fn requester_json(&self) -> Value {
        json!({
            "sessionTitle": self.session_title,
            "assistant": self.assistant,
            "fromTelegram": self.origin.as_deref() == Some("telegram"),
        })
    }
}

#[derive(Clone, Debug)]
pub struct CardItem {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Clone, Debug)]
pub enum CardKind {
    ReadSecure {
        items: Vec<CardItem>,
    },
    ReadSealed {
        item: CardItem,
        allow_give_to_ai: bool,
    },
    Propose {
        name: String,
        item_kind: String,
        suggested_tier: String,
    },
}

#[derive(Debug)]
pub enum CardOutcome {
    ReadItems {
        tier: LockedTier,
        items: Vec<Value>,
    },
    ShownToUser {
        #[allow(dead_code)]
        id: String,
        name: String,
    },
    Saved(Value),
    Declined(String),
    Cancelled(String),
    /// Withdrawn because the user wrote to the chat (`chat::card_withdrawal`): nothing was done, and the AI reads why.
    Withdrawn(String),
    Refused(String),
    TimedOut(String),
}

struct PendingCard {
    session_id: String,
    /// The card's input as shown (`chat::card_withdrawal` names a request by it).
    input: Value,
    kind: CardKind,
    prefill: Option<String>,
    answering: bool,
    tx: Option<oneshot::Sender<CardOutcome>>,
}

pub enum AnswerOutcome {
    Ok(Value),
    Err {
        status: StatusCode,
        error: String,
        attempts_left: Option<i64>,
        retry_after_ms: Option<i64>,
    },
}

impl AnswerOutcome {
    fn from_unlock_failure(f: UnlockFailure) -> Self {
        match f {
            UnlockFailure::LockedOut {
                retry_after_ms,
                message,
            } => Self::Err {
                status: StatusCode::LOCKED,
                error: message,
                attempts_left: None,
                retry_after_ms: Some(retry_after_ms),
            },
            UnlockFailure::WrongPassword {
                attempts_left,
                locked_for_ms,
                message,
            } => Self::Err {
                status: StatusCode::FORBIDDEN,
                error: message,
                attempts_left: Some(attempts_left),
                retry_after_ms: if locked_for_ms > 0 {
                    Some(locked_for_ms)
                } else {
                    None
                },
            },
            UnlockFailure::NotEnabled { message } => Self::Err {
                status: StatusCode::CONFLICT,
                error: message,
                attempts_left: None,
                retry_after_ms: None,
            },
        }
    }
}

struct CardCleanup<'a> {
    broker: &'a VaultUnlockBroker,
    server: &'a Server,
    project: &'a str,
    session_id: &'a str,
    request_id: String,
    /// How the card ended, recorded on its mirror; a call dropped before any answer ended it without one.
    end: crate::chat::card_withdrawal::CardEnd,
    announced: bool,
}

impl Drop for CardCleanup<'_> {
    fn drop(&mut self) {
        self.broker.pending.lock().unwrap().remove(&self.request_id);
        if self.announced {
            self.server.chats.finish_db_card(
                self.project,
                self.session_id,
                &self.request_id,
                self.end,
                false,
            );
        }
    }
}

pub struct VaultUnlockBroker {
    pending: Mutex<HashMap<String, PendingCard>>,
    shown_at: Mutex<HashMap<String, Vec<(LockedTier, i64)>>>,
    card_shown: broadcast::Sender<VaultCardShown>,
}

impl Default for VaultUnlockBroker {
    fn default() -> Self {
        Self {
            pending: Mutex::default(),
            shown_at: Mutex::default(),
            card_shown: broadcast::channel(64).0,
        }
    }
}

impl VaultUnlockBroker {
    pub fn subscribe_card_shown(&self) -> broadcast::Receiver<VaultCardShown> {
        self.card_shown.subscribe()
    }
    pub fn has(&self, request_id: &str) -> bool {
        self.pending.lock().unwrap().contains_key(request_id)
    }

    pub fn prefill(&self, request_id: &str) -> Option<String> {
        self.pending
            .lock()
            .unwrap()
            .get(request_id)
            .and_then(|p| p.prefill.clone())
    }

    /// Every card `session_id` waits on: (request id, input, whether the user's answer is being checked right now).
    pub fn pending_cards(&self, session_id: &str) -> Vec<(String, Value, bool)> {
        let map = self.pending.lock().unwrap();
        map.iter().filter(|(_, p)| p.session_id == session_id).map(|(id, p)| (id.clone(), p.input.clone(), p.answering)).collect()
    }

    /// Settles the waiting card `request_id` as cancelled with `message` for the AI. Never one whose answer is being
    /// checked: that would throw away an answer the user already gave.
    pub fn withdraw(&self, request_id: &str, message: &str) -> bool {
        let mut map = self.pending.lock().unwrap();
        if map.get(request_id).is_none_or(|p| p.answering) {
            return false;
        }
        let mut entry = map.remove(request_id).unwrap();
        entry.tx.take().is_some_and(|tx| tx.send(CardOutcome::Withdrawn(message.to_string())).is_ok())
    }

    pub fn cancel_session(&self, session_id: &str, message: &str) -> bool {
        let mut map = self.pending.lock().unwrap();
        Self::cancel_session_locked(&mut map, session_id, message)
    }

    /// Atomically cancel any waiting cards for `session_id` and revoke its window grants under
    /// the `pending` lock so a concurrent card approval can never publish a grant after deletion.
    /// Lock order is always `pending` -> `grants` (same as `answer_inner`), preventing deadlock.
    pub fn revoke_session(&self, grants: &VaultGrants, session_id: &str, message: &str) -> bool {
        let mut map = self.pending.lock().unwrap();
        let cancelled = Self::cancel_session_locked(&mut map, session_id, message);
        grants.lock_session(session_id);
        cancelled
    }

    fn cancel_session_locked(
        map: &mut HashMap<String, PendingCard>,
        session_id: &str,
        message: &str,
    ) -> bool {
        let keys: Vec<String> = map
            .iter()
            .filter(|(_, p)| p.session_id == session_id)
            .map(|(k, _)| k.clone())
            .collect();
        let mut cancelled = false;
        for key in keys {
            if let Some(mut entry) = map.remove(&key) {
                if let Some(tx) = entry.tx.take() {
                    let _ = tx.send(CardOutcome::Cancelled(message.to_string()));
                }
                cancelled = true;
            }
        }
        cancelled
    }

    fn over_limit(&self, session_id: &str, tier: LockedTier) -> bool {
        let cutoff = now_ms() - HOUR_MS;
        let mut shown = self.shown_at.lock().unwrap();
        let list = shown.entry(session_id.to_string()).or_default();
        list.retain(|(_, at)| *at > cutoff);
        list.iter().filter(|(t, _)| *t == tier).count() >= cards_per_hour(tier)
    }

    fn record_shown(&self, session_id: &str, tier: LockedTier) {
        let mut shown = self.shown_at.lock().unwrap();
        shown
            .entry(session_id.to_string())
            .or_default()
            .push((tier, now_ms()));
    }

    #[allow(clippy::too_many_arguments)]
    async fn ask(
        &self,
        s: &Server,
        project: &str,
        session_id: &str,
        kind: CardKind,
        input: Value,
        prefill: Option<String>,
        rate_tier: Option<LockedTier>,
    ) -> CardOutcome {
        // TS `vault-unlock-broker.ts` (0136cd5d1): a turn PPM opened with nobody in it (a deferred card's outcome
        // as much as a watch report) asks nobody, ahead of the one-card-per-chat and rate checks.
        if s.chats.turn_origin(project, session_id).is_some_and(crate::assistant::full_mode::TurnOrigin::is_unattended) {
            return CardOutcome::Refused(crate::assistant::full_mode::UNATTENDED_REFUSAL.into());
        }
        if let Some(t) = rate_tier {
            if self.over_limit(session_id, t) {
                return CardOutcome::Refused(format!(
                    "This chat has asked to open the {} tier too often in the last hour; try again later.",
                    t.as_str()
                ));
            }
        }
        // An Antigravity caller's card gives up before agy ends the call after 3 minutes (`collab::ANSWER_BY`), so it
        // can never be answered after the tool has already returned; with no time left it is never shown.
        let full_wait = Duration::from_millis(card_wait_ms(session_id));
        let wait = crate::collab::capped_wait(full_wait);
        let caller_deadline = wait < full_wait;
        if wait.is_zero() {
            return CardOutcome::TimedOut(crate::collab::approvals::CALLER_DEADLINE_CARD_EXPIRED.into());
        }
        let request_id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.pending.lock().unwrap();
            if map.values().any(|p| p.session_id == session_id) {
                return CardOutcome::Refused(
                    "Another vault card is already waiting in this chat; wait for its answer, then call again."
                        .into(),
                );
            }
            map.insert(
                request_id.clone(),
                PendingCard {
                    session_id: session_id.to_string(),
                    input: input.clone(),
                    kind,
                    prefill,
                    answering: false,
                    tx: Some(tx),
                },
            );
        }
        let mut guard = CardCleanup {
            broker: self,
            server: s,
            project,
            session_id,
            request_id: request_id.clone(),
            end: crate::chat::card_withdrawal::CardEnd::Ended,
            announced: false,
        };
        let event = json!({
            "type": "approval_request",
            "requestId": request_id,
            "tool": VAULT_CARD_APPROVAL,
            "input": input.clone(),
            // PPM's own card says so (TS `ppmApprovalEvent`).
            "origin": "ppm",
        });
        if !s.chats.offer_card(project, session_id, event) {
            return CardOutcome::Refused(
                "This chat is not open in PPM, so the user cannot be asked to unlock the vault."
                    .into(),
            );
        }
        guard.announced = true;
        let _ = self.card_shown.send(VaultCardShown {
            session_id: session_id.to_owned(),
            input,
        });
        if let Some(t) = rate_tier {
            self.record_shown(session_id, t);
        }
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(outcome)) => {
                use crate::chat::card_withdrawal::CardEnd;
                guard.end = match outcome {
                    CardOutcome::ReadItems { .. } | CardOutcome::ShownToUser { .. } | CardOutcome::Saved(_) => {
                        CardEnd::Answered { approved: true }
                    }
                    CardOutcome::Declined(_) => CardEnd::Answered { approved: false },
                    CardOutcome::Withdrawn(_) => CardEnd::Withdrawn,
                    CardOutcome::TimedOut(_) => CardEnd::Expired,
                    // The chat was deleted, or the answer could not be carried out: nobody denied it.
                    CardOutcome::Cancelled(_) | CardOutcome::Refused(_) => CardEnd::Ended,
                };
                outcome
            }
            Ok(Err(_)) => {
                CardOutcome::Cancelled("The call was cancelled before the user answered.".into())
            }
            Err(_) if caller_deadline => {
                guard.end = crate::chat::card_withdrawal::CardEnd::Expired;
                CardOutcome::TimedOut(crate::collab::approvals::CALLER_DEADLINE_CARD_EXPIRED.into())
            }
            Err(_) => {
                guard.end = crate::chat::card_withdrawal::CardEnd::Expired;
                CardOutcome::TimedOut(format!("The user did not answer within {} minutes.", VAULT_CARD_WAIT_MS / 60_000))
            }
        }
    }

    fn refused_for(
        db: &Connection,
        ctx: &VaultRequestContext,
        tier: LockedTier,
    ) -> Option<CardOutcome> {
        if is_unattended(ctx.origin.as_deref()) {
            return Some(CardOutcome::Refused(
                "Nobody started this turn, so the vault's locked tiers cannot be opened in it."
                    .into(),
            ));
        }
        if tier == LockedTier::Secure && ctx.origin.as_deref() == Some("telegram") {
            return Some(CardOutcome::Refused(
                "This item can only be opened while the user is using PPM, not from Telegram."
                    .into(),
            ));
        }
        if !is_tier_enabled(db, tier).unwrap_or(false) {
            return Some(CardOutcome::Refused(format!(
                "The {} tier of the vault is not turned on.",
                tier.as_str()
            )));
        }
        None
    }

    pub async fn request_secure(
        &self,
        s: &Server,
        project: &str,
        session_id: &str,
        requested: Vec<String>,
        purpose: String,
        ctx: VaultRequestContext,
    ) -> CardOutcome {
        let s2 = s.clone();
        let prep = tokio::task::spawn_blocking(move || {
            let db = storage::open_known(&s2.home, Some(s2.db_id)).map_err(|_| ())?;
            if let Some(refused) = Self::refused_for(&db, &ctx, LockedTier::Secure) {
                return Ok(Err(refused));
            }
            let st = status_json(&db, |_| 0, vec![]).map_err(|_| ())?;
            let sec_st = &st["tiers"]["secure"];
            let raw_items = list_items_json(&db, Some("secure")).map_err(|_| ())?;
            let items: Vec<CardItem> = raw_items
                .iter()
                .map(|i| CardItem {
                    id: i["id"].as_str().unwrap_or("").to_string(),
                    name: i["name"].as_str().unwrap_or("").to_string(),
                    kind: i["kind"].as_str().unwrap_or("other").to_string(),
                })
                .collect();
            let items_json: Vec<Value> = items
                .iter()
                .map(|i| json!({ "id": i.id, "name": i.name, "kind": i.kind }))
                .collect();
            let input = json!({
                "kind": "read-secure",
                "requester": ctx.requester_json(),
                "purpose": purpose,
                "items": items_json,
                "requested": requested,
                "attemptsLeft": sec_st["attemptsLeft"],
                "lockedUntil": sec_st["lockedUntil"],
            });
            Ok::<_, ()>(Ok((items, input)))
        })
        .await;
        let (items, input) = match prep {
            Ok(Ok(Ok(v))) => v,
            Ok(Ok(Err(refused))) => return refused,
            _ => return CardOutcome::Refused("The vault could not complete this.".into()),
        };
        self.ask(
            s,
            project,
            session_id,
            CardKind::ReadSecure { items },
            input,
            None,
            Some(LockedTier::Secure),
        )
        .await
    }

    pub async fn request_sealed(
        &self,
        s: &Server,
        project: &str,
        session_id: &str,
        item_id: String,
        purpose: String,
        ctx: VaultRequestContext,
    ) -> CardOutcome {
        let s2 = s.clone();
        let prep = tokio::task::spawn_blocking(move || {
            let db = storage::open_known(&s2.home, Some(s2.db_id)).map_err(|_| ())?;
            if let Some(refused) = Self::refused_for(&db, &ctx, LockedTier::Sealed) {
                return Ok(Err(refused));
            }
            let Some(row) = get_item_row(&db, &item_id)
                .map_err(|_| ())?
                .filter(|r| r.tier == "sealed")
            else {
                return Ok(Err(CardOutcome::Refused("No such sealed item.".into())));
            };
            let st = status_json(&db, |_| 0, vec![]).map_err(|_| ())?;
            let seal_st = &st["tiers"]["sealed"];
            let allow_give_to_ai = ctx.origin.as_deref() != Some("telegram");
            let item = CardItem {
                id: row.id,
                name: row.name,
                kind: row.kind,
            };
            let input = json!({
                "kind": "read-sealed",
                "requester": ctx.requester_json(),
                "purpose": purpose,
                "item": { "id": item.id, "name": item.name, "kind": item.kind },
                "allowGiveToAi": allow_give_to_ai,
                "attemptsLeft": seal_st["attemptsLeft"],
                "lockedUntil": seal_st["lockedUntil"],
            });
            Ok::<_, ()>(Ok((item, allow_give_to_ai, input)))
        })
        .await;
        let (item, allow_give_to_ai, input) = match prep {
            Ok(Ok(Ok(v))) => v,
            Ok(Ok(Err(refused))) => return refused,
            _ => return CardOutcome::Refused("The vault could not complete this.".into()),
        };
        self.ask(
            s,
            project,
            session_id,
            CardKind::ReadSealed {
                item,
                allow_give_to_ai,
            },
            input,
            None,
            Some(LockedTier::Sealed),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn request_propose(
        &self,
        s: &Server,
        project: &str,
        session_id: &str,
        name: String,
        item_kind: String,
        suggested_tier: String,
        value: Option<String>,
        ctx: VaultRequestContext,
    ) -> CardOutcome {
        if is_unattended(ctx.origin.as_deref()) {
            return CardOutcome::Refused(
                "Nobody started this turn, so there is no one to confirm saving to the vault."
                    .into(),
            );
        }
        let s2 = s.clone();
        let enabled = tokio::task::spawn_blocking(move || {
            let db = storage::open_known(&s2.home, Some(s2.db_id)).map_err(|_| ())?;
            let sec = is_tier_enabled(&db, LockedTier::Secure).unwrap_or(false);
            let seal = is_tier_enabled(&db, LockedTier::Sealed).unwrap_or(false);
            Ok::<_, ()>((sec, seal))
        })
        .await;
        let (sec_on, seal_on) = match enabled {
            Ok(Ok(v)) => v,
            _ => return CardOutcome::Refused("The vault could not complete this.".into()),
        };
        let has_prefill = value.as_deref().is_some_and(|v| !v.is_empty());
        let input = json!({
            "kind": "propose",
            "requester": ctx.requester_json(),
            "name": name,
            "itemKind": item_kind,
            "suggestedTier": suggested_tier,
            "hasPrefill": has_prefill,
            "enabled": { "secure": sec_on, "sealed": seal_on },
        });
        self.ask(
            s,
            project,
            session_id,
            CardKind::Propose {
                name,
                item_kind,
                suggested_tier,
            },
            input,
            value.filter(|v| !v.is_empty()),
            None,
        )
        .await
    }

    #[cfg(test)]
    pub fn register_for_test(
        &self,
        request_id: String,
        session_id: String,
        kind: CardKind,
        prefill: Option<String>,
    ) -> oneshot::Receiver<CardOutcome> {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(
            request_id,
            PendingCard {
                session_id,
                input: Value::Null,
                kind,
                prefill,
                answering: false,
                tx: Some(tx),
            },
        );
        rx
    }

    /// A card with what it asks for, and whether the user is answering it this moment.
    #[cfg(test)]
    pub fn register_card_for_test(&self, request_id: &str, session_id: &str, input: Value, answering: bool) -> oneshot::Receiver<CardOutcome> {
        let rx = self.register_for_test(request_id.to_owned(), session_id.to_owned(), CardKind::Propose { name: "x".into(), item_kind: "secret".into(), suggested_tier: "secure".into() }, None);
        let mut map = self.pending.lock().unwrap();
        let card = map.get_mut(request_id).unwrap();
        card.input = input;
        card.answering = answering;
        rx
    }

    pub async fn answer(
        &self,
        request_id: &str,
        body: Option<Map<String, Value>>,
        kdf_lock: &Arc<tokio::sync::Mutex<()>>,
        grants: &Arc<VaultGrants>,
        open_db: impl Fn() -> Result<Connection, VaultError> + Send + Sync + 'static,
    ) -> AnswerOutcome {
        let (kind, session_id, prefill) = {
            let mut map = self.pending.lock().unwrap();
            let Some(entry) = map.get_mut(request_id) else {
                return AnswerOutcome::Err {
                    status: StatusCode::NOT_FOUND,
                    error: "This card is no longer waiting: it was answered, cancelled or timed out."
                        .into(),
                    attempts_left: None,
                    retry_after_ms: None,
                };
            };
            let Some(ref b) = body else {
                return AnswerOutcome::Err {
                    status: StatusCode::BAD_REQUEST,
                    error: "approved must be true or false".into(),
                    attempts_left: None,
                    retry_after_ms: None,
                };
            };
            let Some(approved) = b.get("approved").and_then(|v| v.as_bool()) else {
                return AnswerOutcome::Err {
                    status: StatusCode::BAD_REQUEST,
                    error: "approved must be true or false".into(),
                    attempts_left: None,
                    retry_after_ms: None,
                };
            };
            if !approved {
                if let Some(mut removed) = map.remove(request_id) {
                    if let Some(tx) = removed.tx.take() {
                        let _ = tx.send(CardOutcome::Declined("The user declined.".into()));
                    }
                }
                return AnswerOutcome::Ok(json!({ "approved": false }));
            }
            if entry.answering {
                return AnswerOutcome::Err {
                    status: StatusCode::CONFLICT,
                    error: "This card is already being answered.".into(),
                    attempts_left: None,
                    retry_after_ms: None,
                };
            }
            entry.answering = true;
            (entry.kind.clone(), entry.session_id.clone(), entry.prefill.clone())
        };

        let b = body.unwrap();
        let outcome = self
            .answer_inner(request_id, &session_id, kind, prefill, &b, kdf_lock, grants, open_db)
            .await;

        if let Some(entry) = self.pending.lock().unwrap().get_mut(request_id) {
            entry.answering = false;
        }
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    async fn answer_inner(
        &self,
        request_id: &str,
        session_id: &str,
        kind: CardKind,
        prefill: Option<String>,
        body: &Map<String, Value>,
        kdf_lock: &Arc<tokio::sync::Mutex<()>>,
        grants: &Arc<VaultGrants>,
        open_db: impl Fn() -> Result<Connection, VaultError> + Send + Sync + 'static,
    ) -> AnswerOutcome {
        match kind {
            CardKind::ReadSecure { items } => {
                let known: HashSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
                let mut ids = Vec::new();
                let mut seen = HashSet::new();
                if let Some(arr) = body.get("itemIds").and_then(|v| v.as_array()) {
                    for v in arr {
                        let Some(s) = v.as_str() else {
                            return AnswerOutcome::Err {
                                status: StatusCode::BAD_REQUEST,
                                error: "Tick at least one item of this tier.".into(),
                                attempts_left: None,
                                retry_after_ms: None,
                            };
                        };
                        if !known.contains(s) {
                            return AnswerOutcome::Err {
                                status: StatusCode::BAD_REQUEST,
                                error: "Tick at least one item of this tier.".into(),
                                attempts_left: None,
                                retry_after_ms: None,
                            };
                        }
                        if seen.insert(s.to_string()) {
                            ids.push(s.to_string());
                        }
                    }
                }
                if ids.is_empty() {
                    return AnswerOutcome::Err {
                        status: StatusCode::BAD_REQUEST,
                        error: "Tick at least one item of this tier.".into(),
                        attempts_left: None,
                        retry_after_ms: None,
                    };
                }
                let mode = match body.get("mode") {
                    None | Some(Value::Null) => "once",
                    Some(Value::String(s)) if s == "once" || s == "window" => s.as_str(),
                    _ => {
                        return AnswerOutcome::Err {
                            status: StatusCode::BAD_REQUEST,
                            error: "Pick once or a window.".into(),
                            attempts_left: None,
                            retry_after_ms: None,
                        };
                    }
                };
                let minutes = if mode == "window" {
                    let m = body
                        .get("minutes")
                        .and_then(|v| v.as_i64())
                        .filter(|m| VAULT_WINDOW_MINUTES.contains(m));
                    match m {
                        Some(v) => Some(v),
                        None => {
                            return AnswerOutcome::Err {
                                status: StatusCode::BAD_REQUEST,
                                error: "A window lasts 5, 10 or 15 minutes.".into(),
                                attempts_left: None,
                                retry_after_ms: None,
                            };
                        }
                    }
                } else {
                    None
                };
                let pw = body.get("password").cloned();
                let _guard = kdf_lock.lock().await;
                let unlock_res = tokio::task::spawn_blocking(move || {
                    let db = open_db()?;
                    let u = unlock_sync(&db, LockedTier::Secure, pw.as_ref())?;
                    Ok::<_, VaultError>((db, u))
                })
                .await;
                let (db, u) = match unlock_res {
                    Ok(Ok(v)) => v,
                    Ok(Err(e)) => return vault_err_to_answer(e),
                    Err(_) => return internal_answer_err(),
                };
                let mut dek = match u {
                    UnlockResult::Ok(d) => d,
                    UnlockResult::Err(f) => return AnswerOutcome::from_unlock_failure(f),
                };
                // Hold `pending` across the final check, decrypt, window grant publication, and
                // settlement so a concurrent session delete (`revoke_session`) is strictly
                // ordered either before this block (we abort with 404 and publish no grant) or
                // after this block (it revokes the grant we just published).
                let mut map = self.pending.lock().unwrap();
                if !map.contains_key(request_id) {
                    zero_bytes(&mut dek);
                    return AnswerOutcome::Err {
                        status: StatusCode::NOT_FOUND,
                        error: "This card is no longer waiting.".into(),
                        attempts_left: None,
                        retry_after_ms: None,
                    };
                }
                let mut out_items = Vec::with_capacity(ids.len());
                for id in &ids {
                    match read_locked(&db, LockedTier::Secure, id, &dek) {
                        Ok(v) => out_items.push(v),
                        Err(e) => {
                            zero_bytes(&mut dek);
                            return vault_err_to_answer(e);
                        }
                    }
                }
                if let Some(m) = minutes {
                    let _ = grants.open_window(LockedTier::Secure, session_id, &ids, m, dek);
                }
                zero_bytes(&mut dek);
                if let Some(mut entry) = map.remove(request_id) {
                    if let Some(tx) = entry.tx.take() {
                        let _ = tx.send(CardOutcome::ReadItems {
                            tier: LockedTier::Secure,
                            items: out_items,
                        });
                    }
                }
                drop(map);
                AnswerOutcome::Ok(json!({ "approved": true }))
            }
            CardKind::ReadSealed {
                item,
                allow_give_to_ai,
            } => {
                let give_to_ai = body.get("giveToAi").and_then(|v| v.as_bool()) == Some(true);
                if give_to_ai && !allow_give_to_ai {
                    return AnswerOutcome::Err {
                        status: StatusCode::BAD_REQUEST,
                        error: "From a Telegram turn the value can only be shown to you.".into(),
                        attempts_left: None,
                        retry_after_ms: None,
                    };
                }
                let pw = body.get("password").cloned();
                let _guard = kdf_lock.lock().await;
                let unlock_res = tokio::task::spawn_blocking(move || {
                    let db = open_db()?;
                    let u = unlock_sync(&db, LockedTier::Sealed, pw.as_ref())?;
                    Ok::<_, VaultError>((db, u))
                })
                .await;
                let (db, u) = match unlock_res {
                    Ok(Ok(v)) => v,
                    Ok(Err(e)) => return vault_err_to_answer(e),
                    Err(_) => return internal_answer_err(),
                };
                let mut dek = match u {
                    UnlockResult::Ok(d) => d,
                    UnlockResult::Err(f) => return AnswerOutcome::from_unlock_failure(f),
                };
                let mut map = self.pending.lock().unwrap();
                if !map.contains_key(request_id) {
                    zero_bytes(&mut dek);
                    return AnswerOutcome::Err {
                        status: StatusCode::NOT_FOUND,
                        error: "This card is no longer waiting.".into(),
                        attempts_left: None,
                        retry_after_ms: None,
                    };
                }
                let read = read_locked(&db, LockedTier::Sealed, &item.id, &dek);
                zero_bytes(&mut dek);
                let val = match read {
                    Ok(v) => v,
                    Err(e) => return vault_err_to_answer(e),
                };
                if give_to_ai {
                    if let Some(mut entry) = map.remove(request_id) {
                        if let Some(tx) = entry.tx.take() {
                            let _ = tx.send(CardOutcome::ReadItems {
                                tier: LockedTier::Sealed,
                                items: vec![val],
                            });
                        }
                    }
                    drop(map);
                    AnswerOutcome::Ok(json!({ "approved": true }))
                } else {
                    let name = val["name"].as_str().unwrap_or(&item.name).to_string();
                    let secret = val["value"].as_str().unwrap_or("").to_string();
                    let id = val["id"].as_str().unwrap_or(&item.id).to_string();
                    if let Some(mut entry) = map.remove(request_id) {
                        if let Some(tx) = entry.tx.take() {
                            let _ = tx.send(CardOutcome::ShownToUser { id, name: name.clone() });
                        }
                    }
                    drop(map);
                    AnswerOutcome::Ok(json!({ "approved": true, "shown": { "name": name, "value": secret } }))
                }
            }
            CardKind::Propose {
                name: default_name,
                item_kind: default_kind,
                suggested_tier,
            } => {
                let tier = body
                    .get("tier")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&suggested_tier)
                    .to_string();
                if !is_vault_tier(&tier) {
                    return AnswerOutcome::Err {
                        status: StatusCode::BAD_REQUEST,
                        error: "Pick a tier.".into(),
                        attempts_left: None,
                        retry_after_ms: None,
                    };
                }
                let item_kind = body
                    .get("itemKind")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&default_kind)
                    .to_string();
                if !is_vault_item_kind(&item_kind) {
                    return AnswerOutcome::Err {
                        status: StatusCode::BAD_REQUEST,
                        error: "Pick a kind.".into(),
                        attempts_left: None,
                        retry_after_ms: None,
                    };
                }
                let value = body
                    .get("value")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .or(prefill);
                let Some(value) = value else {
                    return AnswerOutcome::Err {
                        status: StatusCode::BAD_REQUEST,
                        error: "Type the value to save.".into(),
                        attempts_left: None,
                        retry_after_ms: None,
                    };
                };
                let final_name = body
                    .get("name")
                    .cloned()
                    .unwrap_or_else(|| json!(default_name));
                if tier == "public" {
                    let db_res = tokio::task::spawn_blocking(move || open_db()).await;
                    let db = match db_res {
                        Ok(Ok(d)) => d,
                        Ok(Err(e)) => return vault_err_to_answer(e),
                        Err(_) => return internal_answer_err(),
                    };
                    let mut map = self.pending.lock().unwrap();
                    if !map.contains_key(request_id) {
                        return AnswerOutcome::Err {
                            status: StatusCode::NOT_FOUND,
                            error: "This card is no longer waiting.".into(),
                            attempts_left: None,
                            retry_after_ms: None,
                        };
                    }
                    let saved = match add_item(
                        &db,
                        "public",
                        Some(&final_name),
                        Some(&json!(item_kind)),
                        Some(&json!(value)),
                        None,
                        None,
                    ) {
                        Ok(v) => v,
                        Err(e) => return vault_err_to_answer(e),
                    };
                    if let Some(mut entry) = map.remove(request_id) {
                        if let Some(tx) = entry.tx.take() {
                            let _ = tx.send(CardOutcome::Saved(saved));
                        }
                    }
                    drop(map);
                    return AnswerOutcome::Ok(json!({ "approved": true }));
                }
                let lt = LockedTier::parse(&tier).unwrap();
                let pw = body.get("password").cloned();
                let _guard = kdf_lock.lock().await;
                let unlock_res = tokio::task::spawn_blocking(move || {
                    let db = open_db()?;
                    let u = unlock_sync(&db, lt, pw.as_ref())?;
                    Ok::<_, VaultError>((db, u))
                })
                .await;
                let (db, u) = match unlock_res {
                    Ok(Ok(v)) => v,
                    Ok(Err(e)) => return vault_err_to_answer(e),
                    Err(_) => return internal_answer_err(),
                };
                let mut dek = match u {
                    UnlockResult::Ok(d) => d,
                    UnlockResult::Err(f) => return AnswerOutcome::from_unlock_failure(f),
                };
                let mut map = self.pending.lock().unwrap();
                if !map.contains_key(request_id) {
                    zero_bytes(&mut dek);
                    return AnswerOutcome::Err {
                        status: StatusCode::NOT_FOUND,
                        error: "This card is no longer waiting.".into(),
                        attempts_left: None,
                        retry_after_ms: None,
                    };
                }
                let saved = add_item(
                    &db,
                    &tier,
                    Some(&final_name),
                    Some(&json!(item_kind)),
                    Some(&json!(value)),
                    None,
                    Some(&dek),
                );
                zero_bytes(&mut dek);
                let saved = match saved {
                    Ok(v) => v,
                    Err(e) => return vault_err_to_answer(e),
                };
                if let Some(mut entry) = map.remove(request_id) {
                    if let Some(tx) = entry.tx.take() {
                        let _ = tx.send(CardOutcome::Saved(saved));
                    }
                }
                drop(map);
                AnswerOutcome::Ok(json!({ "approved": true }))
            }
        }
    }
}

fn vault_err_to_answer(e: VaultError) -> AnswerOutcome {
    let status = match e.status {
        StatusCode::LOCKED => StatusCode::LOCKED,
        StatusCode::NOT_FOUND => StatusCode::NOT_FOUND,
        StatusCode::CONFLICT => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    };
    AnswerOutcome::Err {
        status,
        error: e.message,
        attempts_left: None,
        retry_after_ms: None,
    }
}

fn internal_answer_err() -> AnswerOutcome {
    AnswerOutcome::Err {
        status: StatusCode::CONFLICT,
        error: "The vault could not complete this; nothing was given to the AI.".into(),
        attempts_left: None,
        retry_after_ms: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::crypto::KdfParams;
    use crate::vault::service::enable_tier_sync;
    use std::path::PathBuf;
    use std::sync::Barrier;

    fn setup_vault_db() -> (PathBuf, String, String, String) {
        let dir = std::env::temp_dir().join(format!("ppm-vault-race-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("vault.db");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        let pw_sec = "synthetic-race-secure-pw-01".to_string();
        let pw_seal = "synthetic-race-sealed-pw-02".to_string();
        let fast_kdf = KdfParams { n: 1024, r: 8, p: 1 };
        enable_tier_sync(&db, LockedTier::Secure, Some(&json!(pw_sec)), "test-token", fast_kdf)
            .unwrap();
        enable_tier_sync(&db, LockedTier::Sealed, Some(&json!(pw_seal)), "test-token", fast_kdf)
            .unwrap();
        let sec_dek = match unlock_sync(&db, LockedTier::Secure, Some(&json!(pw_sec))).unwrap() {
            UnlockResult::Ok(d) => d,
            _ => panic!("unlock secure failed"),
        };
        let seal_dek = match unlock_sync(&db, LockedTier::Sealed, Some(&json!(pw_seal))).unwrap() {
            UnlockResult::Ok(d) => d,
            _ => panic!("unlock sealed failed"),
        };
        let sec_item = add_item(
            &db,
            "secure",
            Some(&json!("Race Secure Item")),
            Some(&json!("other")),
            Some(&json!("SYNTH-RACE-SEC")),
            None,
            Some(&sec_dek),
        )
        .unwrap();
        let seal_item = add_item(
            &db,
            "sealed",
            Some(&json!("Race Sealed Item")),
            Some(&json!("other")),
            Some(&json!("SYNTH-RACE-SEAL")),
            None,
            Some(&seal_dek),
        )
        .unwrap();
        (
            db_path,
            sec_item["id"].as_str().unwrap().to_string(),
            seal_item["id"].as_str().unwrap().to_string(),
            pw_sec,
        )
    }

    fn json_obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    /// A vault card asked for in a chat whose running turn `origin` opened, with a browser watching it; `ctx_origin`
    /// is what `vault::tools::request_context` names that turn.
    async fn propose_in(
        origin: crate::assistant::full_mode::TurnOrigin,
        ctx_origin: &str,
    ) -> (tokio::task::JoinHandle<CardOutcome>, tokio::sync::broadcast::Receiver<Value>, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        s.chats.set_test_origin("demo", "chat-1", Some(origin));
        let rx = s.chats.test_watch("demo", "chat-1");
        let ctx = VaultRequestContext { origin: Some(ctx_origin.into()), session_title: None, assistant: false };
        let task = tokio::spawn(async move {
            let broker = VaultUnlockBroker::default();
            broker.request_propose(&s, "demo", "chat-1", "API key".into(), "secret".into(), "secure".into(), None, ctx).await
        });
        (task, rx, tmp)
    }

    #[tokio::test]
    async fn a_turn_ppm_opened_with_nobody_in_it_asks_nobody_to_save_or_open_the_vault() {
        use crate::assistant::full_mode::{TurnOrigin, UNATTENDED_REFUSAL};
        // A deferred card's outcome reaches the vault as `ppm_ui`, which the origin check lets through.
        let (task, mut rx, _tmp) = propose_in(TurnOrigin::Unattended, "ppm_ui").await;
        let outcome = tokio::time::timeout(Duration::from_secs(5), task).await.expect("answered at once").unwrap();
        assert!(matches!(&outcome, CardOutcome::Refused(m) if m == UNATTENDED_REFUSAL), "{outcome:?}");
        assert!(rx.try_recv().is_err(), "no card was shown");
    }

    /// ppm/140: agy ends every MCP call after 3 minutes, so a vault card asked inside an Antigravity call
    /// (`ANSWER_BY` set) is withdrawn at that deadline instead of after 10 minutes, and the AI reads why;
    /// with no time left no card is shown. Any other caller keeps the 10-minute wait.
    #[tokio::test]
    async fn an_antigravity_callers_vault_card_is_withdrawn_at_its_deadline() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let broker = Arc::new(VaultUnlockBroker::default());
        let ctx = || VaultRequestContext { origin: Some("ws".into()), session_title: None, assistant: false };
        s.chats.set_test_origin("demo", "agy-1", Some(crate::assistant::full_mode::TurnOrigin::Ws));
        let mut rx = s.chats.test_watch("demo", "agy-1");

        // 1. A deadline 1.5 s away: the card is shown, then withdrawn at the deadline.
        let (b2, s2, c) = (broker.clone(), s.clone(), ctx());
        let by = tokio::time::Instant::now() + Duration::from_millis(1500);
        let started = tokio::time::Instant::now();
        let task = tokio::spawn(crate::collab::ANSWER_BY.scope(Some(by), async move {
            b2.request_propose(&s2, "demo", "agy-1", "API key".into(), "secret".into(), "secure".into(), None, c).await
        }));
        let card = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("a card").unwrap();
        let request_id = card["requestId"].as_str().unwrap().to_owned();
        assert!(broker.has(&request_id));
        let outcome = tokio::time::timeout(Duration::from_secs(5), task).await.expect("withdrawn at the deadline").unwrap();
        assert!(started.elapsed() < Duration::from_secs(4), "waited past the deadline: {:?}", started.elapsed());
        match &outcome {
            CardOutcome::TimedOut(m) => assert!(m.contains("Antigravity") && m.contains("not a refusal"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert!(!broker.has(&request_id), "the card is withdrawn");

        // 2. No time left: no card is shown at all.
        while rx.try_recv().is_ok() {}
        let outcome = crate::collab::ANSWER_BY
            .scope(Some(tokio::time::Instant::now()), broker.request_propose(&s, "demo", "agy-1", "API key".into(), "secret".into(), "secure".into(), None, ctx()))
            .await;
        assert!(matches!(outcome, CardOutcome::TimedOut(_)), "{outcome:?}");
        assert!(rx.try_recv().is_err(), "no card was shown");
    }

    #[tokio::test]
    async fn a_turn_the_user_or_ppm_opened_still_shows_the_vault_card() {
        use crate::assistant::full_mode::TurnOrigin;
        for (origin, ctx) in [(TurnOrigin::Ws, "ws"), (TurnOrigin::Telegram, "telegram"), (TurnOrigin::PpmUi, "ppm_ui")] {
            let (task, mut rx, _tmp) = propose_in(origin, ctx).await;
            let card = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("a card").unwrap();
            assert_eq!(card["type"], "approval_request", "{origin:?}");
            assert_eq!(card["tool"], VAULT_CARD_APPROVAL, "{origin:?}");
            assert!(!task.is_finished(), "{origin:?}: the call waits for the user's answer");
            task.abort();
        }
    }

    #[tokio::test]
    async fn delete_during_secure_window_unlock_publishes_no_grant() {
        let (db_path, sec_id, _, pw_sec) = setup_vault_db();
        let broker = Arc::new(VaultUnlockBroker::default());
        let grants = Arc::new(VaultGrants::default());
        let kdf_lock = Arc::new(tokio::sync::Mutex::new(()));
        let rx = broker.register_for_test(
            "req-sec-race".into(),
            "sess-race-1".into(),
            CardKind::ReadSecure {
                items: vec![CardItem {
                    id: sec_id.clone(),
                    name: "Race Secure Item".into(),
                    kind: "other".into(),
                }],
            },
            None,
        );
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let b2 = broker.clone();
        let g2 = grants.clone();
        let k2 = kdf_lock.clone();
        let p2 = db_path.clone();
        let e2 = entered.clone();
        let r2 = release.clone();
        let sid_item = sec_id.clone();
        let answer_task = tokio::spawn(async move {
            b2.answer(
                "req-sec-race",
                Some(json_obj(json!({
                    "approved": true,
                    "itemIds": [sid_item],
                    "mode": "window",
                    "minutes": 5,
                    "password": pw_sec,
                }))),
                &k2,
                &g2,
                move || {
                    // Pause deterministically mid-unlock while approval is in flight.
                    e2.wait();
                    r2.wait();
                    Connection::open(&p2).map_err(|e| VaultError::bad(e.to_string()))
                },
            )
            .await
        });

        // Wait until `answer` has passed the initial check and entered unlock.
        tokio::task::spawn_blocking(move || entered.wait()).await.unwrap();
        // Now delete the session while approval is mid-KDF.
        assert!(broker.revoke_session(&grants, "sess-race-1", "The chat was deleted."));
        assert!(matches!(rx.await.unwrap(), CardOutcome::Cancelled(_)));
        // Release unlock so `answer` reaches its final commit check.
        tokio::task::spawn_blocking(move || release.wait()).await.unwrap();

        match answer_task.await.unwrap() {
            AnswerOutcome::Err { status, .. } => assert_eq!(status, StatusCode::NOT_FOUND),
            AnswerOutcome::Ok(v) => panic!("expected 404 after concurrent delete, got Ok({v})"),
        }
        // No window grant may exist for the deleted session.
        assert!(grants.list().is_empty());
        assert!(grants
            .key_for(LockedTier::Secure, "sess-race-1", Some(&[sec_id]))
            .is_none());
        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }

    #[tokio::test]
    async fn delete_during_sealed_unlock_returns_not_found() {
        let (db_path, _, seal_id, _) = setup_vault_db();
        let pw_seal = "synthetic-race-sealed-pw-02".to_string();
        let broker = Arc::new(VaultUnlockBroker::default());
        let grants = Arc::new(VaultGrants::default());
        let kdf_lock = Arc::new(tokio::sync::Mutex::new(()));
        let rx = broker.register_for_test(
            "req-seal-race".into(),
            "sess-race-seal".into(),
            CardKind::ReadSealed {
                item: CardItem {
                    id: seal_id.clone(),
                    name: "Race Sealed Item".into(),
                    kind: "other".into(),
                },
                allow_give_to_ai: true,
            },
            None,
        );
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let b2 = broker.clone();
        let g2 = grants.clone();
        let k2 = kdf_lock.clone();
        let p2 = db_path.clone();
        let e2 = entered.clone();
        let r2 = release.clone();
        let answer_task = tokio::spawn(async move {
            b2.answer(
                "req-seal-race",
                Some(json_obj(json!({
                    "approved": true,
                    "giveToAi": false,
                    "password": pw_seal,
                }))),
                &k2,
                &g2,
                move || {
                    e2.wait();
                    r2.wait();
                    Connection::open(&p2).map_err(|e| VaultError::bad(e.to_string()))
                },
            )
            .await
        });

        tokio::task::spawn_blocking(move || entered.wait()).await.unwrap();
        assert!(broker.revoke_session(&grants, "sess-race-seal", "The chat was deleted."));
        assert!(matches!(rx.await.unwrap(), CardOutcome::Cancelled(_)));
        tokio::task::spawn_blocking(move || release.wait()).await.unwrap();

        match answer_task.await.unwrap() {
            AnswerOutcome::Err { status, .. } => assert_eq!(status, StatusCode::NOT_FOUND),
            AnswerOutcome::Ok(_) => panic!("expected 404 for cancelled sealed card"),
        }
        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }

    #[tokio::test]
    async fn delete_during_propose_public_and_locked_saves_no_item() {
        let (db_path, _, _, pw_sec) = setup_vault_db();
        let broker = Arc::new(VaultUnlockBroker::default());
        let grants = Arc::new(VaultGrants::default());
        let kdf_lock = Arc::new(tokio::sync::Mutex::new(()));

        for (req_id, tier, name) in [
            ("req-prop-pub", "public", "Cancelled Public Item"),
            ("req-prop-sec", "secure", "Cancelled Secure Item"),
        ] {
            let rx = broker.register_for_test(
                req_id.into(),
                "sess-race-prop".into(),
                CardKind::Propose {
                    name: name.into(),
                    item_kind: "other".into(),
                    suggested_tier: tier.into(),
                },
                Some("SYNTH-RACE-PROP".into()),
            );
            let entered = Arc::new(Barrier::new(2));
            let release = Arc::new(Barrier::new(2));
            let b2 = broker.clone();
            let g2 = grants.clone();
            let k2 = kdf_lock.clone();
            let p2 = db_path.clone();
            let e2 = entered.clone();
            let r2 = release.clone();
            let pw = pw_sec.clone();
            let tier_s = tier.to_string();
            let req_s = req_id.to_string();
            let answer_task = tokio::spawn(async move {
                b2.answer(
                    &req_s,
                    Some(json_obj(json!({
                        "approved": true,
                        "tier": tier_s,
                        "password": pw,
                    }))),
                    &k2,
                    &g2,
                    move || {
                        e2.wait();
                        r2.wait();
                        Connection::open(&p2).map_err(|e| VaultError::bad(e.to_string()))
                    },
                )
                .await
            });

            tokio::task::spawn_blocking(move || entered.wait()).await.unwrap();
            assert!(broker.revoke_session(&grants, "sess-race-prop", "The chat was deleted."));
            assert!(matches!(rx.await.unwrap(), CardOutcome::Cancelled(_)));
            tokio::task::spawn_blocking(move || release.wait()).await.unwrap();

            match answer_task.await.unwrap() {
                AnswerOutcome::Err { status, .. } => assert_eq!(status, StatusCode::NOT_FOUND),
                AnswerOutcome::Ok(_) => panic!("expected 404 for cancelled {tier} proposal"),
            }
            let db = Connection::open(&db_path).unwrap();
            let count: i64 = db
                .query_row("SELECT COUNT(*) FROM vault_items WHERE name = ?1", [name], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(count, 0, "{tier} proposal must not persist after concurrent cancel");
        }
        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }

    #[tokio::test]
    async fn concurrent_delete_vs_window_approval_never_leaves_grant() {
        let (db_path, sec_id, _, pw_sec) = setup_vault_db();
        let broker = Arc::new(VaultUnlockBroker::default());
        let grants = Arc::new(VaultGrants::default());
        let kdf_lock = Arc::new(tokio::sync::Mutex::new(()));

        for round in 0..8 {
            let req_id = format!("req-concurrent-{round}");
            let sess_id = format!("sess-concurrent-{round}");
            let _rx = broker.register_for_test(
                req_id.clone(),
                sess_id.clone(),
                CardKind::ReadSecure {
                    items: vec![CardItem {
                        id: sec_id.clone(),
                        name: "Race Secure Item".into(),
                        kind: "other".into(),
                    }],
                },
                None,
            );
            let gate = Arc::new(tokio::sync::Barrier::new(2));
            let b1 = broker.clone();
            let g1 = grants.clone();
            let k1 = kdf_lock.clone();
            let p1 = db_path.clone();
            let gate1 = gate.clone();
            let req1 = req_id.clone();
            let item1 = sec_id.clone();
            let pw1 = pw_sec.clone();
            let approve_fut = tokio::spawn(async move {
                gate1.wait().await;
                b1.answer(
                    &req1,
                    Some(json_obj(json!({
                        "approved": true,
                        "itemIds": [item1],
                        "mode": "window",
                        "minutes": 5,
                        "password": pw1,
                    }))),
                    &k1,
                    &g1,
                    move || Connection::open(&p1).map_err(|e| VaultError::bad(e.to_string())),
                )
                .await
            });
            let b2 = broker.clone();
            let g2 = grants.clone();
            let sess2 = sess_id.clone();
            let delete_fut = tokio::spawn(async move {
                gate.wait().await;
                // Slight staggered yield so some rounds race before unlock and some during commit.
                for _ in 0..(round % 4) {
                    tokio::task::yield_now().await;
                }
                b2.revoke_session(&g2, &sess2, "The chat was deleted.")
            });

            let (ans, _cancelled) = tokio::join!(approve_fut, delete_fut);
            let ans = ans.unwrap();
            assert!(
                matches!(
                    ans,
                    AnswerOutcome::Ok(_)
                        | AnswerOutcome::Err {
                            status: StatusCode::NOT_FOUND,
                            ..
                        }
                ),
                "unexpected outcome in round {round}"
            );
            assert!(
                grants.list().is_empty(),
                "round {round} left a lingering grant for deleted session"
            );
            assert!(!broker.has(&req_id));
        }
        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }

    #[tokio::test]
    async fn delete_right_after_window_approval_revokes_grant() {
        let (db_path, sec_id, _, pw_sec) = setup_vault_db();
        let broker = Arc::new(VaultUnlockBroker::default());
        let grants = Arc::new(VaultGrants::default());
        let kdf_lock = Arc::new(tokio::sync::Mutex::new(()));
        let rx = broker.register_for_test(
            "req-sec-win-first".into(),
            "sess-win-first".into(),
            CardKind::ReadSecure {
                items: vec![CardItem {
                    id: sec_id.clone(),
                    name: "Race Secure Item".into(),
                    kind: "other".into(),
                }],
            },
            None,
        );
        let p2 = db_path.clone();
        let ans = broker
            .answer(
                "req-sec-win-first",
                Some(json_obj(json!({
                    "approved": true,
                    "itemIds": [sec_id],
                    "mode": "window",
                    "minutes": 5,
                    "password": pw_sec,
                }))),
                &kdf_lock,
                &grants,
                move || Connection::open(&p2).map_err(|e| VaultError::bad(e.to_string())),
            )
            .await;
        assert!(matches!(ans, AnswerOutcome::Ok(_)));
        assert!(matches!(rx.await.unwrap(), CardOutcome::ReadItems { .. }));
        assert_eq!(grants.list().len(), 1);
        // Immediate session deletion revokes the published window grant.
        assert!(!broker.revoke_session(&grants, "sess-win-first", "The chat was deleted."));
        assert!(grants.list().is_empty());
        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }
}

#[cfg(test)]
mod card_end_tests {
    use super::*;
    use crate::chat::card_withdrawal::{resolved_for_test, By};

    async fn pending(s: &Server, session: &str) -> String {
        for _ in 0..500 {
            if let Some((id, _, _)) = s.vault.broker.pending_cards(session).into_iter().next() {
                return id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no vault card appeared for {session}");
    }

    /// A vault card that ends without the user's answer is recorded as what happened, never as the user's Deny; an AI's
    /// message waits behind it and only the user's own words withdraw it.
    #[tokio::test]
    async fn a_vault_card_ends_as_what_happened_never_as_the_users_deny() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let session = "vvvvvvvv-0000-4000-8000-000000000444";
        let _handle = s.chats.insert_test_handle(&s, "proj", proj.clone(), session, "thinking");
        let propose = || {
            let s2 = s.clone();
            tokio::spawn(async move {
                let kind = CardKind::Propose { name: "deploy key".into(), item_kind: "other".into(), suggested_tier: "secure".into() };
                s2.vault.broker.ask(&s2, "proj", session, kind, json!({"name": "deploy key"}), None, None).await
            })
        };

        // 1. The Assistant's message waits behind the card; the user's words withdraw it: recorded as withdrawn.
        let task = propose();
        let id = pending(&s, session).await;
        assert!(s.card_withdrawals.withdraw_for_message(&s, &[session], By::Assistant, false).withdrawn.is_empty());
        assert!(s.vault.broker.has(&id), "an AI's message leaves the card waiting");
        assert_eq!(s.card_withdrawals.withdraw_for_message(&s, &[session], By::User, false).withdrawn, vec![id.clone()]);
        let _ = task.await.unwrap();
        assert_eq!(resolved_for_test(&id), vec![("withdrawn", false)], "a withdrawn card is never the user's Deny");

        // 2. The chat is deleted while the card waits: no longer waiting, not denied.
        let task = propose();
        let id = pending(&s, session).await;
        assert!(s.vault.broker.cancel_session(session, "The chat was deleted."));
        let _ = task.await.unwrap();
        assert_eq!(resolved_for_test(&id), vec![("request_ended", false)]);

        // 3. Nobody answers within the card's wait (shortened for this chat): expired, never the user's Deny.
        TEST_WAIT_MS.lock().unwrap().insert(session.to_owned(), 300);
        let task = propose();
        let id = pending(&s, session).await;
        let outcome = task.await.unwrap();
        TEST_WAIT_MS.lock().unwrap().remove(session);
        assert!(matches!(outcome, CardOutcome::TimedOut(_)), "{outcome:?}");
        assert_eq!(resolved_for_test(&id), vec![("expired", false)]);

        // 4. The user declines it: that one is an answer, the user's Deny.
        let task = propose();
        let id = pending(&s, session).await;
        let no = json!({"approved": false}).as_object().cloned();
        let kdf = Arc::new(tokio::sync::Mutex::new(()));
        let grants = Arc::new(VaultGrants::default());
        let answered = s.vault.broker.answer(&id, no, &kdf, &grants, || Err(VaultError::bad("not opened for a decline"))).await;
        assert!(matches!(answered, AnswerOutcome::Ok(_)));
        assert!(matches!(task.await.unwrap(), CardOutcome::Declined(_)));
        assert_eq!(resolved_for_test(&id), vec![("answered", false)]);

        // 5. The user types a reply instead of answering: withdrawn, never "request ended".
        let task = propose();
        let id = pending(&s, session).await;
        assert_eq!(crate::chat::card_withdrawal::withdraw_for_typed_reply(&s, &[session]).withdrawn, vec![id.clone()]);
        assert!(matches!(task.await.unwrap(), CardOutcome::Withdrawn(_)));
        assert_eq!(resolved_for_test(&id), vec![("withdrawn", false)]);
    }
}
