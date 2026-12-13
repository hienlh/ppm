//! `/api/vault` — 18 HTTP routes for the three-tier secret vault (public, secure, sealed),
//! encrypted file attachments, Settings unlock grants, and chat unlock cards.
pub mod agy_store;
pub mod broker;
pub mod crypto;
pub mod files;
pub mod grants;
pub mod redactor;
pub mod scrubber;
pub mod service;
pub mod tools;

use crate::{api, storage, Server};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Request, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use broker::{AnswerOutcome, VaultUnlockBroker};
use crypto::{zero_bytes, LockedTier, KEY_BYTES, VAULT_KDF_PARAMS};
use grants::{settings_holder, VaultGrants};
use serde_json::{json, Map, Value};
use service::{
    add_file, add_item, change_password_sync, delete_item, delete_tier_sync, enable_tier_sync,
    get_attachment_row, get_item_row, is_vault_tier, list_items_json, move_item, read_file,
    read_locked, read_public, remove_file, rename_file, status_json, unlock_sync, update_item,
    UnlockFailure, UnlockResult, VaultError, VAULT_FILE_MAX_BYTES,
};
use std::sync::Arc;

const UPLOAD_OVERHEAD_BYTES: usize = 64 * 1024;

#[derive(Clone, Default)]
pub struct VaultState {
    pub kdf_lock: Arc<tokio::sync::Mutex<()>>,
    pub grants: Arc<VaultGrants>,
    pub broker: Arc<VaultUnlockBroker>,
    pub scrubber: scrubber::TurnSecretScrubber,
    pub redactor: redactor::TranscriptRedactor,
}

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/vault/status", get(get_status))
        .route("/api/vault/items", get(list_items).post(create_item))
        .route("/api/vault/tiers/{tier}/enable", post(enable_tier))
        .route("/api/vault/tiers/{tier}/password", post(change_password))
        .route("/api/vault/tiers/{tier}/delete", post(delete_tier))
        .route("/api/vault/tiers/{tier}/unlock", post(unlock_tier))
        .route("/api/vault/lock", post(lock_vault))
        .route("/api/vault/items/{id}", patch(patch_item))
        .route("/api/vault/items/{id}/delete", post(post_delete_item))
        .route("/api/vault/items/{id}/reveal", post(post_reveal_item))
        .route("/api/vault/items/{id}/move", post(post_move_item))
        .route(
            "/api/vault/items/{id}/files",
            post(post_upload_file)
                .layer(DefaultBodyLimit::max(VAULT_FILE_MAX_BYTES + UPLOAD_OVERHEAD_BYTES * 2)),
        )
        .route("/api/vault/files/{fileId}/content", post(post_file_content))
        .route("/api/vault/files/{fileId}", patch(patch_file))
        .route("/api/vault/files/{fileId}/delete", post(post_delete_file))
        .route("/api/vault/cards/{requestId}", post(post_answer_card))
        .route("/api/vault/cards/{requestId}/prefill", get(get_card_prefill))
}

fn parse_body(bytes: &[u8]) -> Map<String, Value> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn parse_optional_body(bytes: &[u8]) -> Option<Map<String, Value>> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|v| v.as_object().cloned())
}

fn err_resp(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "ok": false, "error": msg.into() }))).into_response()
}

fn fail_resp(e: VaultError) -> Response {
    err_resp(e.status, e.message)
}

fn unlock_failure_resp(f: UnlockFailure) -> Response {
    match f {
        UnlockFailure::LockedOut {
            retry_after_ms,
            message,
        } => (
            StatusCode::LOCKED,
            Json(json!({ "ok": false, "error": message, "retryAfterMs": retry_after_ms })),
        )
            .into_response(),
        UnlockFailure::WrongPassword {
            attempts_left,
            locked_for_ms,
            message,
        } => {
            let mut obj = Map::new();
            obj.insert("ok".into(), json!(false));
            obj.insert("error".into(), json!(message));
            obj.insert("attemptsLeft".into(), json!(attempts_left));
            if locked_for_ms > 0 {
                obj.insert("retryAfterMs".into(), json!(locked_for_ms));
            }
            (StatusCode::FORBIDDEN, Json(Value::Object(obj))).into_response()
        }
        UnlockFailure::NotEnabled { message } => err_resp(StatusCode::CONFLICT, message),
    }
}

fn open_db_for(s: &Server) -> Result<storage::Db, VaultError> {
    storage::open_known(&s.home, Some(s.db_id)).map_err(|_| {
        VaultError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    })
}

async fn run_db<T: Send + 'static>(
    s: &Server,
    f: impl FnOnce(&mut rusqlite::Connection) -> Result<T, VaultError> + Send + 'static,
) -> Result<T, VaultError> {
    let s = s.clone();
    tokio::task::spawn_blocking(move || {
        let mut conn = open_db_for(&s)?;
        f(&mut conn)
    })
    .await
    .map_err(|_| {
        VaultError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    })?
}

fn build_status(db: &rusqlite::Connection, s: &Server) -> Result<Value, VaultError> {
    let grants_vec: Vec<Value> = s
        .vault
        .grants
        .list()
        .into_iter()
        .map(|g| {
            json!({
                "tier": g.tier.as_str(),
                "expiresAt": g.expires_at,
                "settings": g.settings,
            })
        })
        .collect();
    Ok(status_json(
        db,
        |t| s.vault.grants.settings_open_until(t),
        grants_vec,
    )?)
}

enum KeyOutcome {
    Ok([u8; KEY_BYTES]),
    NeedPassword,
    Failure(UnlockFailure),
    Err(VaultError),
}

async fn key_for(
    s: &Server,
    tier: LockedTier,
    password: Option<&Value>,
    handle: Option<&str>,
    require_password: bool,
) -> KeyOutcome {
    let holder = settings_holder(handle);
    if tier == LockedTier::Secure && !require_password {
        if let Some(ref h) = holder {
            if let Some(open) = s.vault.grants.key_for(LockedTier::Secure, h, None) {
                return KeyOutcome::Ok(open);
            }
        }
    }
    let has_pw = password.and_then(|v| v.as_str()).is_some_and(|p| !p.is_empty());
    if !has_pw {
        return KeyOutcome::NeedPassword;
    }
    let pw = password.cloned();
    let _guard = s.vault.kdf_lock.lock().await;
    let res = run_db(s, move |db| unlock_sync(db, tier, pw.as_ref())).await;
    match res {
        Ok(UnlockResult::Ok(dek)) => {
            if tier == LockedTier::Secure {
                if let Some(h) = holder {
                    let _ = s.vault.grants.open_settings(LockedTier::Secure, dek, h);
                }
            }
            KeyOutcome::Ok(dek)
        }
        Ok(UnlockResult::Err(f)) => KeyOutcome::Failure(f),
        Err(e) => KeyOutcome::Err(e),
    }
}

fn key_err_resp(outcome: KeyOutcome) -> Result<[u8; KEY_BYTES], Response> {
    match outcome {
        KeyOutcome::Ok(dek) => Ok(dek),
        KeyOutcome::NeedPassword => Err(err_resp(StatusCode::LOCKED, "Type the tier's password.")),
        KeyOutcome::Failure(f) => Err(unlock_failure_resp(f)),
        KeyOutcome::Err(e) => Err(fail_resp(e)),
    }
}

async fn get_status(State(s): State<Server>) -> Response {
    let s2 = s.clone();
    match run_db(&s, move |db| build_status(db, &s2)).await {
        Ok(v) => api::ok(v).into_response(),
        Err(e) => fail_resp(e),
    }
}

async fn list_items(State(s): State<Server>) -> Response {
    match run_db(&s, |db| list_items_json(db, None)).await {
        Ok(items) => api::ok(json!(items)).into_response(),
        Err(e) => fail_resp(e),
    }
}

async fn enable_tier(State(s): State<Server>, Path(tier): Path<String>, body: Bytes) -> Response {
    let Some(lt) = LockedTier::parse(&tier) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "Only the Secure and Sealed tiers have a password.",
        );
    };
    let b = parse_body(&body);
    let pw = b.get("password").cloned();
    let auth_token = s.token.get();
    let _guard = s.vault.kdf_lock.lock().await;
    let s2 = s.clone();
    let res = run_db(&s, move |db| {
        enable_tier_sync(db, lt, pw.as_ref(), &auth_token, VAULT_KDF_PARAMS)?;
        build_status(db, &s2)
    })
    .await;
    match res {
        Ok(st) => api::ok(st).into_response(),
        Err(e) => fail_resp(e),
    }
}

async fn change_password(
    State(s): State<Server>,
    Path(tier): Path<String>,
    body: Bytes,
) -> Response {
    let Some(lt) = LockedTier::parse(&tier) else {
        return err_resp(StatusCode::BAD_REQUEST, "Unknown tier.");
    };
    let b = parse_body(&body);
    let old_pw = b.get("oldPassword").cloned();
    let new_pw = b.get("newPassword").cloned();
    let auth_token = s.token.get();
    let _guard = s.vault.kdf_lock.lock().await;
    let res = run_db(&s, move |db| {
        change_password_sync(
            db,
            lt,
            old_pw.as_ref(),
            new_pw.as_ref(),
            &auth_token,
            VAULT_KDF_PARAMS,
        )
    })
    .await;
    match res {
        Ok(Ok(())) => {
            s.vault.grants.lock(Some(lt));
            let s2 = s.clone();
            match run_db(&s, move |db| build_status(db, &s2)).await {
                Ok(st) => api::ok(st).into_response(),
                Err(e) => fail_resp(e),
            }
        }
        Ok(Err(f)) => unlock_failure_resp(f),
        Err(e) => fail_resp(e),
    }
}

async fn delete_tier(State(s): State<Server>, Path(tier): Path<String>, body: Bytes) -> Response {
    let Some(lt) = LockedTier::parse(&tier) else {
        return err_resp(StatusCode::BAD_REQUEST, "Unknown tier.");
    };
    let b = parse_body(&body);
    let pw = b.get("password").cloned();
    let home = s.home.clone();
    let _guard = s.vault.kdf_lock.lock().await;
    let res = run_db(&s, move |db| delete_tier_sync(db, &home, lt, pw.as_ref())).await;
    match res {
        Ok(Ok(removed)) => {
            s.vault.grants.lock(Some(lt));
            let s2 = s.clone();
            match run_db(&s, move |db| build_status(db, &s2)).await {
                Ok(st) => api::ok(json!({ "removed": removed, "status": st })).into_response(),
                Err(e) => fail_resp(e),
            }
        }
        Ok(Err(f)) => unlock_failure_resp(f),
        Err(e) => fail_resp(e),
    }
}

async fn unlock_tier(State(s): State<Server>, Path(tier): Path<String>, body: Bytes) -> Response {
    if tier != "secure" {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "Only the Secure tier stays open; the Sealed tier asks for its password at every action.",
        );
    }
    let b = parse_body(&body);
    let Some(holder) = settings_holder(b.get("handle").and_then(|v| v.as_str())) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "This page cannot hold an unlock; reload it.",
        );
    };
    let pw = b.get("password").cloned();
    let _guard = s.vault.kdf_lock.lock().await;
    let res = run_db(&s, move |db| unlock_sync(db, LockedTier::Secure, pw.as_ref())).await;
    match res {
        Ok(UnlockResult::Ok(dek)) => {
            match s.vault.grants.open_settings(LockedTier::Secure, dek, holder) {
                Ok(until) => api::ok(json!({ "openUntil": until })).into_response(),
                Err(_) => err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "The vault could not complete this.",
                ),
            }
        }
        Ok(UnlockResult::Err(f)) => unlock_failure_resp(f),
        Err(e) => fail_resp(e),
    }
}

async fn lock_vault(State(s): State<Server>, body: Bytes) -> Response {
    let b = parse_body(&body);
    let tier = b
        .get("tier")
        .and_then(|v| v.as_str())
        .and_then(LockedTier::parse);
    let closed = s.vault.grants.lock(tier);
    api::ok(json!({ "closed": closed })).into_response()
}

async fn create_item(State(s): State<Server>, body: Bytes) -> Response {
    let b = parse_body(&body);
    let Some(tier) = b
        .get("tier")
        .and_then(|v| v.as_str())
        .filter(|t| is_vault_tier(t))
        .map(|t| t.to_string())
    else {
        return err_resp(StatusCode::BAD_REQUEST, "Pick a tier.");
    };
    let name = b.get("name").cloned();
    let kind = b.get("kind").cloned();
    let value = b.get("value").cloned();
    let note = b.get("note").cloned();
    if tier == "public" {
        return match run_db(&s, move |db| {
            add_item(
                db,
                "public",
                name.as_ref(),
                kind.as_ref(),
                value.as_ref(),
                note.as_ref(),
                None,
            )
        })
        .await
        {
            Ok(meta) => api::ok(meta).into_response(),
            Err(e) => fail_resp(e),
        };
    }
    let lt = LockedTier::parse(&tier).unwrap();
    let handle = b.get("handle").and_then(|v| v.as_str());
    let mut dek = match key_err_resp(key_for(&s, lt, b.get("password"), handle, false).await) {
        Ok(k) => k,
        Err(r) => return r,
    };
    let res = run_db(&s, move |db| {
        let out = add_item(
            db,
            &tier,
            name.as_ref(),
            kind.as_ref(),
            value.as_ref(),
            note.as_ref(),
            Some(&dek),
        );
        zero_bytes(&mut dek);
        out
    })
    .await;
    match res {
        Ok(meta) => api::ok(meta).into_response(),
        Err(e) => fail_resp(e),
    }
}

async fn patch_item(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> Response {
    let id_lookup = id.clone();
    let meta = match run_db(&s, move |db| Ok(get_item_row(db, &id_lookup)?)).await {
        Ok(Some(row)) => row,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "No such vault item."),
        Err(e) => return fail_resp(e),
    };
    let b = parse_body(&body);
    let name = b.get("name").cloned();
    let kind = b.get("kind").cloned();
    let value = b.get("value").cloned();
    let note = b.get("note").cloned();
    if meta.tier == "public" {
        return match run_db(&s, move |db| {
            update_item(
                db,
                &id,
                name.as_ref(),
                kind.as_ref(),
                value.as_ref(),
                note.as_ref(),
                None,
            )
        })
        .await
        {
            Ok(updated) => api::ok(updated).into_response(),
            Err(e) => fail_resp(e),
        };
    }
    let Some(lt) = LockedTier::parse(&meta.tier) else {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "The vault could not complete this.");
    };
    let handle = b.get("handle").and_then(|v| v.as_str());
    let mut dek = match key_err_resp(key_for(&s, lt, b.get("password"), handle, false).await) {
        Ok(k) => k,
        Err(r) => return r,
    };
    let res = run_db(&s, move |db| {
        let out = update_item(
            db,
            &id,
            name.as_ref(),
            kind.as_ref(),
            value.as_ref(),
            note.as_ref(),
            Some(&dek),
        );
        zero_bytes(&mut dek);
        out
    })
    .await;
    match res {
        Ok(updated) => api::ok(updated).into_response(),
        Err(e) => fail_resp(e),
    }
}

async fn post_delete_item(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> Response {
    let id_lookup = id.clone();
    let meta = match run_db(&s, move |db| Ok(get_item_row(db, &id_lookup)?)).await {
        Ok(Some(row)) => row,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "No such vault item."),
        Err(e) => return fail_resp(e),
    };
    let b = parse_body(&body);
    let home = s.home.clone();
    if meta.tier == "public" {
        return match run_db(&s, move |db| delete_item(db, &home, &id, None)).await {
            Ok(()) => api::ok(json!({ "deleted": true })).into_response(),
            Err(e) => fail_resp(e),
        };
    }
    let Some(lt) = LockedTier::parse(&meta.tier) else {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "The vault could not complete this.");
    };
    let handle = b.get("handle").and_then(|v| v.as_str());
    let mut dek = match key_err_resp(key_for(&s, lt, b.get("password"), handle, false).await) {
        Ok(k) => k,
        Err(r) => return r,
    };
    let res = run_db(&s, move |db| {
        let out = delete_item(db, &home, &id, Some(&dek));
        zero_bytes(&mut dek);
        out
    })
    .await;
    match res {
        Ok(()) => api::ok(json!({ "deleted": true })).into_response(),
        Err(e) => fail_resp(e),
    }
}

async fn post_reveal_item(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> Response {
    let id_lookup = id.clone();
    let meta = match run_db(&s, move |db| Ok(get_item_row(db, &id_lookup)?)).await {
        Ok(Some(row)) => row,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "No such vault item."),
        Err(e) => return fail_resp(e),
    };
    let b = parse_body(&body);
    if meta.tier == "public" {
        return match run_db(&s, move |db| read_public(db, &id)).await {
            Ok(v) => api::ok(v).into_response(),
            Err(e) => fail_resp(e),
        };
    }
    let Some(lt) = LockedTier::parse(&meta.tier) else {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "The vault could not complete this.");
    };
    let handle = b.get("handle").and_then(|v| v.as_str());
    let mut dek = match key_err_resp(key_for(&s, lt, b.get("password"), handle, false).await) {
        Ok(k) => k,
        Err(r) => return r,
    };
    let res = run_db(&s, move |db| {
        let out = read_locked(db, lt, &id, &dek);
        zero_bytes(&mut dek);
        out
    })
    .await;
    match res {
        Ok(v) => api::ok(v).into_response(),
        Err(e) => fail_resp(e),
    }
}

async fn post_move_item(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> Response {
    let id_lookup = id.clone();
    let meta = match run_db(&s, move |db| Ok(get_item_row(db, &id_lookup)?)).await {
        Ok(Some(row)) => row,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "No such vault item."),
        Err(e) => return fail_resp(e),
    };
    let b = parse_body(&body);
    let Some(to) = b
        .get("to")
        .and_then(|v| v.as_str())
        .filter(|t| is_vault_tier(t))
        .map(|t| t.to_string())
    else {
        return err_resp(StatusCode::BAD_REQUEST, "Pick a tier.");
    };
    let passwords = b.get("passwords").and_then(|v| v.as_object());
    let handle = b.get("handle").and_then(|v| v.as_str());

    let mut from_dek = if let Some(from_lt) = LockedTier::parse(&meta.tier) {
        let pw = passwords.and_then(|p| p.get(from_lt.as_str()));
        let req_pw = to == "public";
        match key_err_resp(key_for(&s, from_lt, pw, handle, req_pw).await) {
            Ok(k) => Some(k),
            Err(r) => return r,
        }
    } else {
        None
    };

    let mut to_dek = if let Some(to_lt) = LockedTier::parse(&to) {
        let pw = passwords.and_then(|p| p.get(to_lt.as_str()));
        match key_err_resp(key_for(&s, to_lt, pw, handle, false).await) {
            Ok(k) => Some(k),
            Err(r) => {
                if let Some(ref mut k) = from_dek {
                    zero_bytes(k);
                }
                return r;
            }
        }
    } else {
        None
    };

    let home = s.home.clone();
    let res = run_db(&s, move |db| {
        let out = move_item(db, &home, &id, &to, from_dek.as_ref(), to_dek.as_ref());
        if let Some(ref mut k) = from_dek {
            zero_bytes(k);
        }
        if let Some(ref mut k) = to_dek {
            zero_bytes(k);
        }
        out
    })
    .await;
    match res {
        Ok(v) => api::ok(v).into_response(),
        Err(e) => fail_resp(e),
    }
}

async fn post_upload_file(
    State(s): State<Server>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let id_lookup = id.clone();
    let meta = match run_db(&s, move |db| Ok(get_item_row(db, &id_lookup)?)).await {
        Ok(Some(row)) => row,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "No such vault item."),
        Err(e) => return fail_resp(e),
    };
    let Some(lt) = LockedTier::parse(&meta.tier) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "Files can only be attached to Secure and Sealed items.",
        );
    };
    let declared = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(0.0);
    if !declared.is_finite() || declared <= 0.0 {
        return err_resp(
            StatusCode::LENGTH_REQUIRED,
            "The upload must declare its length.",
        );
    }
    if declared > (VAULT_FILE_MAX_BYTES + UPLOAD_OVERHEAD_BYTES) as f64 {
        return err_resp(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "A file may be at most {} MB.",
                VAULT_FILE_MAX_BYTES / (1024 * 1024)
            ),
        );
    }
    let mut multipart = match Multipart::from_request(req, &s).await {
        Ok(m) => m,
        Err(_) => return err_resp(StatusCode::BAD_REQUEST, "Choose a file."),
    };
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut file_name: Option<String> = None;
    let mut label: Option<Value> = None;
    let mut password: Option<Value> = None;
    let mut handle: Option<String> = None;

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                if let Some(fname) = field.file_name().map(|s| s.to_string()) {
                    match field.bytes().await {
                        Ok(b) => {
                            file_name = Some(fname);
                            file_bytes = Some(b.to_vec());
                        }
                        Err(_) => return err_resp(StatusCode::BAD_REQUEST, "Choose a file."),
                    }
                } else {
                    let _ = field.bytes().await;
                }
            }
            "label" => {
                if let Ok(t) = field.text().await {
                    label = Some(Value::String(t));
                }
            }
            "password" => {
                if let Ok(t) = field.text().await {
                    password = Some(Value::String(t));
                }
            }
            "handle" => {
                if let Ok(t) = field.text().await {
                    handle = Some(t);
                }
            }
            _ => {
                let _ = field.bytes().await;
            }
        }
    }

    let Some(mut bytes) = file_bytes else {
        return err_resp(StatusCode::BAD_REQUEST, "Choose a file.");
    };
    if bytes.len() > VAULT_FILE_MAX_BYTES {
        zero_bytes(&mut bytes);
        return err_resp(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "A file may be at most {} MB.",
                VAULT_FILE_MAX_BYTES / (1024 * 1024)
            ),
        );
    }

    let mut dek = match key_err_resp(key_for(&s, lt, password.as_ref(), handle.as_deref(), false).await) {
        Ok(k) => k,
        Err(r) => {
            zero_bytes(&mut bytes);
            return r;
        }
    };
    let home = s.home.clone();
    let res = run_db(&s, move |db| {
        let out = add_file(
            db,
            &home,
            &id,
            file_name.as_deref(),
            label.as_ref(),
            &bytes,
            &dek,
        );
        zero_bytes(&mut bytes);
        zero_bytes(&mut dek);
        out
    })
    .await;
    match res {
        Ok(meta) => api::ok(meta).into_response(),
        Err(e) => fail_resp(e),
    }
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if keep {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn lookup_attachment_tier(s: &Server, file_id: &str) -> Result<Option<LockedTier>, VaultError> {
    let fid = file_id.to_string();
    run_db(s, move |db| {
        let Some(att) = get_attachment_row(db, &fid)? else {
            return Ok(None);
        };
        let Some(item) = get_item_row(db, &att.item_id)? else {
            return Ok(None);
        };
        Ok(LockedTier::parse(&item.tier))
    })
    .await
}

async fn post_file_content(
    State(s): State<Server>,
    Path(file_id): Path<String>,
    body: Bytes,
) -> Response {
    let lt = match lookup_attachment_tier(&s, &file_id).await {
        Ok(Some(t)) => t,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "No such file."),
        Err(e) => return fail_resp(e),
    };
    let b = parse_body(&body);
    let handle = b.get("handle").and_then(|v| v.as_str());
    let download = b.get("download").and_then(|v| v.as_bool()) == Some(true);
    let mut dek = match key_err_resp(key_for(&s, lt, b.get("password"), handle, false).await) {
        Ok(k) => k,
        Err(r) => return r,
    };
    let home = s.home.clone();
    let res = run_db(&s, move |db| {
        let out = read_file(db, &home, &file_id, &dek);
        zero_bytes(&mut dek);
        out
    })
    .await;
    match res {
        Ok(content) => {
            let disp = format!(
                "{}; filename*=UTF-8''{}",
                if download { "attachment" } else { "inline" },
                encode_uri_component(&content.file_name)
            );
            let mut resp = Response::new(axum::body::Body::from(content.bytes.clone()));
            let h = resp.headers_mut();
            if let Ok(v) = HeaderValue::from_str(&content.mime) {
                h.insert(header::CONTENT_TYPE, v);
            }
            if let Ok(v) = HeaderValue::from_str(&content.bytes.len().to_string()) {
                h.insert(header::CONTENT_LENGTH, v);
            }
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            h.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            h.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; sandbox"),
            );
            if let Ok(v) = HeaderValue::from_str(&disp) {
                h.insert(header::CONTENT_DISPOSITION, v);
            }
            resp
        }
        Err(e) => fail_resp(e),
    }
}

async fn patch_file(
    State(s): State<Server>,
    Path(file_id): Path<String>,
    body: Bytes,
) -> Response {
    let lt = match lookup_attachment_tier(&s, &file_id).await {
        Ok(Some(t)) => t,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "No such file."),
        Err(e) => return fail_resp(e),
    };
    let b = parse_body(&body);
    let handle = b.get("handle").and_then(|v| v.as_str());
    let label = b.get("label").cloned();
    let mut dek = match key_err_resp(key_for(&s, lt, b.get("password"), handle, false).await) {
        Ok(k) => k,
        Err(r) => return r,
    };
    let res = run_db(&s, move |db| {
        let out = rename_file(db, &file_id, label.as_ref(), &dek);
        zero_bytes(&mut dek);
        out
    })
    .await;
    match res {
        Ok(meta) => api::ok(meta).into_response(),
        Err(e) => fail_resp(e),
    }
}

async fn post_delete_file(
    State(s): State<Server>,
    Path(file_id): Path<String>,
    body: Bytes,
) -> Response {
    let lt = match lookup_attachment_tier(&s, &file_id).await {
        Ok(Some(t)) => t,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "No such file."),
        Err(e) => return fail_resp(e),
    };
    let b = parse_body(&body);
    let handle = b.get("handle").and_then(|v| v.as_str());
    let mut dek = match key_err_resp(key_for(&s, lt, b.get("password"), handle, false).await) {
        Ok(k) => k,
        Err(r) => return r,
    };
    let home = s.home.clone();
    let res = run_db(&s, move |db| {
        let out = remove_file(db, &home, &file_id, &dek);
        zero_bytes(&mut dek);
        out
    })
    .await;
    match res {
        Ok(()) => api::ok(json!({ "deleted": true })).into_response(),
        Err(e) => fail_resp(e),
    }
}

async fn post_answer_card(
    State(s): State<Server>,
    Path(request_id): Path<String>,
    body: Bytes,
) -> Response {
    let b = parse_optional_body(&body);
    let s2 = s.clone();
    let outcome = s
        .vault
        .broker
        .answer(
            &request_id,
            b,
            &s.vault.kdf_lock,
            &s.vault.grants,
            move || open_db_for(&s2).map(storage::Db::detach),
        )
        .await;
    match outcome {
        AnswerOutcome::Ok(result) => api::ok(result).into_response(),
        AnswerOutcome::Err {
            status,
            error,
            attempts_left,
            retry_after_ms,
        } => {
            // A late press on a card withdrawn when a message reached its chat (409, naming the card that replaced it).
            if status == StatusCode::NOT_FOUND {
                if let Some(late) = crate::chat::card_withdrawal::late_press(&s, &request_id) {
                    return late;
                }
            }
            let mut obj = Map::new();
            obj.insert("ok".into(), json!(false));
            obj.insert("error".into(), json!(error));
            if let Some(a) = attempts_left {
                obj.insert("attemptsLeft".into(), json!(a));
            }
            if let Some(r) = retry_after_ms {
                obj.insert("retryAfterMs".into(), json!(r));
            }
            (status, Json(Value::Object(obj))).into_response()
        }
    }
}

async fn get_card_prefill(
    State(s): State<Server>,
    Path(request_id): Path<String>,
) -> Response {
    if !s.vault.broker.has(&request_id) {
        return err_resp(StatusCode::NOT_FOUND, "This card is no longer waiting.");
    }
    api::ok(json!({ "value": s.vault.broker.prefill(&request_id) })).into_response()
}

#[cfg(test)]
mod tests {
    use super::broker::{CardItem, CardKind, CardOutcome};
    use super::crypto::{
        decrypt_item, derive_kek, encrypt_item, new_dek, new_salt, parse_kdf_params, unwrap_dek,
        wrap_dek, KdfParams, LockedTier, VaultPayload,
    };
    use super::files::{clean_file_name, sniff_vault_file_type};
    use super::service::{
        add_file, add_item, change_password_sync, delete_item, delete_tier_sync, enable_tier_sync,
        move_item, read_file, read_locked, read_public, remove_file, rename_file, unlock_sync,
        update_item, UnlockFailure, UnlockResult,
    };
    use super::*;

    const FAST_KDF: KdfParams = KdfParams {
        n: 1 << 10,
        r: 8,
        p: 1,
    };

    fn scratch_db() -> (tempfile::TempDir, rusqlite::Connection) {
        let dir = tempfile::tempdir().unwrap();
        let db = storage::open(dir.path()).unwrap().detach();
        (dir, db)
    }

    #[test]
    fn crypto_roundtrip_and_aad_binding() {
        let salt = new_salt().unwrap();
        let dek = new_dek().unwrap();
        // NFC equivalence: e + combining acute vs precomposed é
        let kek_nfc = derive_kek("caf\u{00e9}-password-1234", &salt, FAST_KDF).unwrap();
        let kek_nfd = derive_kek("cafe\u{0301}-password-1234", &salt, FAST_KDF).unwrap();
        assert_eq!(kek_nfc, kek_nfd);

        let (nonce, wrapped) = wrap_dek(&kek_nfc, &dek, LockedTier::Secure).unwrap();
        assert_eq!(
            unwrap_dek(&kek_nfd, &nonce, &wrapped, LockedTier::Secure),
            Some(dek)
        );
        // Wrong tier AAD fails to unwrap.
        assert!(unwrap_dek(&kek_nfd, &nonce, &wrapped, LockedTier::Sealed).is_none());

        let payload = VaultPayload {
            value: "synthetic-secret-value".into(),
            note: Some("line1\nline2".into()),
        };
        let (inonce, ict) = encrypt_item(&dek, LockedTier::Secure, "item-1", &payload).unwrap();
        assert_eq!(
            decrypt_item(&dek, LockedTier::Secure, "item-1", &inonce, &ict),
            Some(payload)
        );
        assert!(decrypt_item(&dek, LockedTier::Secure, "item-2", &inonce, &ict).is_none());
        assert!(decrypt_item(&dek, LockedTier::Sealed, "item-1", &inonce, &ict).is_none());

        assert!(parse_kdf_params(r#"{"N":131072,"r":8,"p":1}"#).is_ok());
        assert!(parse_kdf_params(r#"{"N":1000,"r":8,"p":1}"#).is_err());
        assert!(parse_kdf_params(r#"{"N":1048576,"r":32,"p":1}"#).is_err());
    }

    #[test]
    fn service_tiers_items_move_and_files() {
        let (dir, mut db) = scratch_db();
        let auth_tok = "auth-token-0123456789abcdef";

        // Rejects auth token as password
        assert!(enable_tier_sync(
            &db,
            LockedTier::Secure,
            Some(&json!(auth_tok)),
            auth_tok,
            FAST_KDF
        )
        .is_err());
        // Enable secure + sealed with distinct synthetic passwords
        let sec_pw = "synthetic-secure-pass-1";
        let seal_pw = "synthetic-sealed-pass-2";
        enable_tier_sync(&db, LockedTier::Secure, Some(&json!(sec_pw)), auth_tok, FAST_KDF)
            .unwrap();
        // Same password on sealed rejected
        assert!(enable_tier_sync(
            &db,
            LockedTier::Sealed,
            Some(&json!(sec_pw)),
            auth_tok,
            FAST_KDF
        )
        .is_err());
        enable_tier_sync(&db, LockedTier::Sealed, Some(&json!(seal_pw)), auth_tok, FAST_KDF)
            .unwrap();

        let UnlockResult::Ok(sec_dek) =
            unlock_sync(&db, LockedTier::Secure, Some(&json!(sec_pw))).unwrap()
        else {
            panic!("expected secure unlock");
        };
        let UnlockResult::Ok(seal_dek) =
            unlock_sync(&db, LockedTier::Sealed, Some(&json!(seal_pw))).unwrap()
        else {
            panic!("expected sealed unlock");
        };

        // Add public & secure items
        let pub_item = add_item(
            &db,
            "public",
            Some(&json!("Home")),
            Some(&json!("address")),
            Some(&json!("1 High St\r\nLondon")),
            None,
            None,
        )
        .unwrap();
        let pub_id = pub_item["id"].as_str().unwrap();
        assert_eq!(
            read_public(&db, pub_id).unwrap()["value"],
            json!("1 High St\nLondon")
        );

        let sec_item = add_item(
            &db,
            "secure",
            Some(&json!("ID Card")),
            Some(&json!("other")),
            Some(&json!("SYNTH-VAL-1")),
            Some(&json!("my note")),
            Some(&sec_dek),
        )
        .unwrap();
        let sec_id = sec_item["id"].as_str().unwrap().to_string();
        let revealed = read_locked(&db, LockedTier::Secure, &sec_id, &sec_dek).unwrap();
        assert_eq!(revealed["value"], json!("SYNTH-VAL-1"));
        assert_eq!(revealed["note"], json!("my note"));

        // Attach PNG file
        let png = b"\x89PNG\r\n\x1a\nfake-png-body";
        assert_eq!(sniff_vault_file_type(png), Some("image/png"));
        assert_eq!(clean_file_name(Some("../foo/bar.png"), "image/png"), "bar.png");
        let att = add_file(
            &db,
            dir.path(),
            &sec_id,
            Some("scan.png"),
            None,
            png,
            &sec_dek,
        )
        .unwrap();
        let att_id = att["id"].as_str().unwrap().to_string();
        assert_eq!(att["label"], json!("Photo 1"));

        let renamed = rename_file(&db, &att_id, Some(&json!("Front side")), &sec_dek).unwrap();
        assert_eq!(renamed["label"], json!("Front side"));

        // Move secure -> public refused while file attached
        assert!(move_item(
            &mut db,
            dir.path(),
            &sec_id,
            "public",
            Some(&sec_dek),
            None
        )
        .is_err());

        // Move secure -> sealed re-encrypts item and attachment
        let moved = move_item(
            &mut db,
            dir.path(),
            &sec_id,
            "sealed",
            Some(&sec_dek),
            Some(&seal_dek),
        )
        .unwrap();
        assert_eq!(moved["tier"], json!("sealed"));
        assert_eq!(moved["attachments"].as_array().unwrap().len(), 1);
        let content = read_file(&db, dir.path(), &att_id, &seal_dek).unwrap();
        assert_eq!(content.bytes, png);
        assert_eq!(content.file_name, "scan.png");

        // Update, delete file, delete item, change password, delete tier
        let upd = update_item(
            &db,
            &sec_id,
            Some(&json!("ID Card 2")),
            None,
            Some(&json!("SYNTH-VAL-2")),
            Some(&Value::Null),
            Some(&seal_dek),
        )
        .unwrap();
        assert_eq!(upd["name"], json!("ID Card 2"));
        let rev2 = read_locked(&db, LockedTier::Sealed, &sec_id, &seal_dek).unwrap();
        assert_eq!(rev2["value"], json!("SYNTH-VAL-2"));
        assert!(rev2.get("note").is_none());

        remove_file(&db, dir.path(), &att_id, &seal_dek).unwrap();
        delete_item(&mut db, dir.path(), &sec_id, Some(&seal_dek)).unwrap();

        let new_seal_pw = "synthetic-sealed-pass-3-new";
        assert!(change_password_sync(
            &db,
            LockedTier::Sealed,
            Some(&json!(seal_pw)),
            Some(&json!(new_seal_pw)),
            auth_tok,
            FAST_KDF
        )
        .unwrap()
        .is_ok());

        // Wrong password increments lockout counter
        for _ in 0..3 {
            let UnlockResult::Err(UnlockFailure::WrongPassword { .. }) =
                unlock_sync(&db, LockedTier::Sealed, Some(&json!("wrong-password-1234"))).unwrap()
            else {
                panic!("expected wrong password");
            };
        }
        let UnlockResult::Err(UnlockFailure::LockedOut { .. }) =
            unlock_sync(&db, LockedTier::Sealed, Some(&json!(new_seal_pw))).unwrap()
        else {
            panic!("expected lockout after 3 failures on sealed");
        };

        let removed = delete_tier_sync(&mut db, dir.path(), LockedTier::Secure, Some(&json!(sec_pw)))
            .unwrap()
            .unwrap();
        assert_eq!(removed, 0);
    }

    #[tokio::test]
    async fn broker_answers_read_and_propose_cards() {
        let (dir, db) = scratch_db();
        let home = dir.path().to_path_buf();
        let sec_pw = "synthetic-secure-pass-1";
        let seal_pw = "synthetic-sealed-pass-2";
        enable_tier_sync(&db, LockedTier::Secure, Some(&json!(sec_pw)), "tok", FAST_KDF).unwrap();
        enable_tier_sync(&db, LockedTier::Sealed, Some(&json!(seal_pw)), "tok", FAST_KDF).unwrap();
        let UnlockResult::Ok(seal_dek) =
            unlock_sync(&db, LockedTier::Sealed, Some(&json!(seal_pw))).unwrap()
        else {
            panic!();
        };
        let item = add_item(
            &db,
            "sealed",
            Some(&json!("Passport")),
            Some(&json!("passport")),
            Some(&json!("SYNTH-PASS-99")),
            None,
            Some(&seal_dek),
        )
        .unwrap();
        let item_id = item["id"].as_str().unwrap().to_string();
        drop(db);

        let broker = VaultUnlockBroker::default();
        let grants = Arc::new(VaultGrants::default());
        let kdf_lock = Arc::new(tokio::sync::Mutex::new(()));

        // Propose card with prefill
        let rx = broker.register_for_test(
            "req-1".into(),
            "sess-1".into(),
            CardKind::Propose {
                name: "City".into(),
                item_kind: "address".into(),
                suggested_tier: "public".into(),
            },
            Some("Synthetic City".into()),
        );
        assert!(broker.has("req-1"));
        assert_eq!(broker.prefill("req-1").as_deref(), Some("Synthetic City"));
        let h1 = home.clone();
        let out = broker
            .answer(
                "req-1",
                serde_json::from_value(json!({ "approved": true })).ok(),
                &kdf_lock,
                &grants,
                move || Ok(storage::open(&h1).unwrap().detach()),
            )
            .await;
        assert!(matches!(out, AnswerOutcome::Ok(_)));
        assert!(matches!(rx.await.unwrap(), CardOutcome::Saved(_)));

        // Sealed card shown to user only
        let rx2 = broker.register_for_test(
            "req-2".into(),
            "sess-1".into(),
            CardKind::ReadSealed {
                item: CardItem {
                    id: item_id,
                    name: "Passport".into(),
                    kind: "passport".into(),
                },
                allow_give_to_ai: false,
            },
            None,
        );
        let h2 = home.clone();
        // Telegram turn rejects giveToAi: true
        let rejected = broker
            .answer(
                "req-2",
                serde_json::from_value(json!({ "approved": true, "giveToAi": true, "password": seal_pw })).ok(),
                &kdf_lock,
                &grants,
                move || Ok(storage::open(&h2).unwrap().detach()),
            )
            .await;
        assert!(matches!(
            rejected,
            AnswerOutcome::Err {
                status: StatusCode::BAD_REQUEST,
                ..
            }
        ));
        let h3 = home.clone();
        let ok_shown = broker
            .answer(
                "req-2",
                serde_json::from_value(json!({ "approved": true, "password": seal_pw })).ok(),
                &kdf_lock,
                &grants,
                move || Ok(storage::open(&h3).unwrap().detach()),
            )
            .await;
        let AnswerOutcome::Ok(v) = ok_shown else {
            panic!("expected shown");
        };
        assert_eq!(v["shown"]["value"], json!("SYNTH-PASS-99"));
        assert!(matches!(rx2.await.unwrap(), CardOutcome::ShownToUser { .. }));
    }
}
