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
use tokio::sync::oneshot;

pub const VAULT_CARD_APPROVAL: &str = "ppm:vault";
pub const VAULT_CARD_WAIT_MS: u64 = 10 * 60_000;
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
    Refused(String),
    TimedOut(String),
}

struct PendingCard {
    session_id: String,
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
    approved: bool,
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
                self.approved,
            );
        }
    }
}

#[derive(Default)]
pub struct VaultUnlockBroker {
    pending: Mutex<HashMap<String, PendingCard>>,
    shown_at: Mutex<HashMap<String, Vec<(LockedTier, i64)>>>,
}

impl VaultUnlockBroker {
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

    pub fn cancel_session(&self, session_id: &str, message: &str) -> bool {
        let mut map = self.pending.lock().unwrap();
        let key = map
            .iter()
            .find(|(_, p)| p.session_id == session_id)
            .map(|(k, _)| k.clone());
        if let Some(k) = key {
            if let Some(mut entry) = map.remove(&k) {
                if let Some(tx) = entry.tx.take() {
                    let _ = tx.send(CardOutcome::Cancelled(message.to_string()));
                }
                return true;
            }
        }
        false
    }

    fn settle(&self, request_id: &str, outcome: CardOutcome) -> bool {
        let mut map = self.pending.lock().unwrap();
        if let Some(mut entry) = map.remove(request_id) {
            if let Some(tx) = entry.tx.take() {
                let _ = tx.send(outcome);
            }
            return true;
        }
        false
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
        if let Some(t) = rate_tier {
            if self.over_limit(session_id, t) {
                return CardOutcome::Refused(format!(
                    "This chat has asked to open the {} tier too often in the last hour; try again later.",
                    t.as_str()
                ));
            }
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
            approved: false,
            announced: false,
        };
        let event = json!({
            "type": "approval_request",
            "requestId": request_id,
            "tool": VAULT_CARD_APPROVAL,
            "input": input,
        });
        if !s.chats.offer_card(project, session_id, event) {
            return CardOutcome::Refused(
                "This chat is not open in PPM, so the user cannot be asked to unlock the vault."
                    .into(),
            );
        }
        guard.announced = true;
        if let Some(t) = rate_tier {
            self.record_shown(session_id, t);
        }
        match tokio::time::timeout(Duration::from_millis(VAULT_CARD_WAIT_MS), rx).await {
            Ok(Ok(outcome)) => {
                guard.approved = matches!(
                    outcome,
                    CardOutcome::ReadItems { .. }
                        | CardOutcome::ShownToUser { .. }
                        | CardOutcome::Saved(_)
                );
                outcome
            }
            Ok(Err(_)) => {
                CardOutcome::Cancelled("The call was cancelled before the user answered.".into())
            }
            Err(_) => CardOutcome::TimedOut(format!(
                "The user did not answer within {} minutes.",
                VAULT_CARD_WAIT_MS / 60_000
            )),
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
                kind,
                prefill,
                answering: false,
                tx: Some(tx),
            },
        );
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
                if !self.has(request_id) {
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
                self.settle(
                    request_id,
                    CardOutcome::ReadItems {
                        tier: LockedTier::Secure,
                        items: out_items,
                    },
                );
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
                if !self.has(request_id) {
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
                    self.settle(
                        request_id,
                        CardOutcome::ReadItems {
                            tier: LockedTier::Sealed,
                            items: vec![val],
                        },
                    );
                    AnswerOutcome::Ok(json!({ "approved": true }))
                } else {
                    let name = val["name"].as_str().unwrap_or(&item.name).to_string();
                    let secret = val["value"].as_str().unwrap_or("").to_string();
                    let id = val["id"].as_str().unwrap_or(&item.id).to_string();
                    self.settle(request_id, CardOutcome::ShownToUser { id, name: name.clone() });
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
                    let res = tokio::task::spawn_blocking(move || {
                        let db = open_db()?;
                        add_item(
                            &db,
                            "public",
                            Some(&final_name),
                            Some(&json!(item_kind)),
                            Some(&json!(value)),
                            None,
                            None,
                        )
                    })
                    .await;
                    let saved = match res {
                        Ok(Ok(v)) => v,
                        Ok(Err(e)) => return vault_err_to_answer(e),
                        Err(_) => return internal_answer_err(),
                    };
                    self.settle(request_id, CardOutcome::Saved(saved));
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
                if !self.has(request_id) {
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
                self.settle(request_id, CardOutcome::Saved(saved));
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
