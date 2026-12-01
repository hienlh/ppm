//! Vault unlock card broker for chat cards (`POST /api/vault/cards/:requestId`,
//! `GET /api/vault/cards/:requestId/prefill`).
use super::crypto::{zero_bytes, LockedTier};
use super::grants::{VaultGrants, VAULT_WINDOW_MINUTES};
use super::service::{
    add_item, is_vault_item_kind, is_vault_tier, read_locked, unlock_sync, UnlockFailure,
    UnlockResult, VaultError,
};
use axum::http::StatusCode;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct CardItem {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[allow(dead_code)]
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

#[allow(dead_code)]
#[derive(Debug)]
pub enum CardOutcome {
    ReadItems {
        tier: LockedTier,
        items: Vec<Value>,
    },
    ShownToUser {
        id: String,
        name: String,
    },
    Saved(Value),
    Declined(String),
    Cancelled(String),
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

#[derive(Default)]
pub struct VaultUnlockBroker {
    pending: Mutex<HashMap<String, PendingCard>>,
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

    #[allow(dead_code)]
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
