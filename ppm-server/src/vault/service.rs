//! Vault business logic, DB persistence, attempt/lockout tracking, and attachment operations.
use super::crypto::{
    decrypt_file_part, decrypt_item, derive_kek, encrypt_file_part, encrypt_item, new_dek,
    new_salt, parse_kdf_params, parse_vault_file_bytes, unwrap_dek, vault_file_bytes, wrap_dek,
    zero_bytes, FilePart, KdfParams, LockedTier, VaultPayload, KEY_BYTES, VAULT_KDF_PARAMS,
};
use super::files::{
    clean_file_name, new_vault_file_id, now_ms, purge_retired, read_vault_file,
    retire_unreferenced, retire_vault_file, sniff_vault_file_type, vault_files_dir,
    write_vault_file,
};
use axum::http::StatusCode;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub const VAULT_MAX_PASSWORD_LENGTH: usize = 1_000;
pub const VAULT_MAX_NAME_LENGTH: usize = 120;
pub const VAULT_MAX_VALUE_LENGTH: usize = 8_000;
pub const VAULT_FILE_MAX_BYTES: usize = 10 * 1024 * 1024;
pub const VAULT_FILES_PER_ITEM: usize = 10;
pub const VAULT_FILES_TOTAL_BYTES: usize = 200 * 1024 * 1024;
pub const VAULT_MAX_LABEL_LENGTH: usize = 120;

#[derive(Debug, Clone)]
pub struct VaultError {
    pub status: StatusCode,
    pub message: String,
}

impl VaultError {
    pub fn bad(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: msg.into(),
        }
    }
    pub fn with_status(status: StatusCode, msg: impl Into<String>) -> Self {
        Self {
            status,
            message: msg.into(),
        }
    }
}

impl From<rusqlite::Error> for VaultError {
    fn from(_: rusqlite::Error) -> Self {
        Self::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    }
}

#[derive(Debug)]
pub enum UnlockFailure {
    NotEnabled {
        message: String,
    },
    LockedOut {
        retry_after_ms: i64,
        message: String,
    },
    WrongPassword {
        attempts_left: i64,
        locked_for_ms: i64,
        message: String,
    },
}

pub enum UnlockResult {
    Ok([u8; KEY_BYTES]),
    Err(UnlockFailure),
}

#[derive(Clone, Copy)]
pub struct AttemptPolicy {
    pub free: i64,
    pub base_ms: i64,
    pub max_ms: i64,
}

pub fn attempt_policy(tier: LockedTier) -> AttemptPolicy {
    match tier {
        LockedTier::Secure => AttemptPolicy {
            free: 5,
            base_ms: 30_000,
            max_ms: 15 * 60_000,
        },
        LockedTier::Sealed => AttemptPolicy {
            free: 3,
            base_ms: 60_000,
            max_ms: 60 * 60_000,
        },
    }
}

pub fn lockout_ms(policy: AttemptPolicy, failed: i64) -> i64 {
    if failed < policy.free {
        return 0;
    }
    let exp = (failed - policy.free).min(30) as u32;
    let mult = 1i64.checked_shl(exp).unwrap_or(i64::MAX);
    policy
        .base_ms
        .saturating_mul(mult)
        .min(policy.max_ms)
}

pub fn min_password_length(tier: LockedTier) -> usize {
    match tier {
        LockedTier::Secure => 12,
        LockedTier::Sealed => 16,
    }
}

pub fn is_vault_tier(v: &str) -> bool {
    matches!(v, "public" | "secure" | "sealed")
}

pub fn is_vault_item_kind(v: &str) -> bool {
    matches!(v, "ni_number" | "address" | "passport" | "other")
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn one_line_ending(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn is_auth_token(password: &str, auth_token: &str) -> bool {
    use subtle::ConstantTimeEq;
    if auth_token.is_empty() {
        return false;
    }
    let a = Sha256::digest(password.as_bytes());
    let b = Sha256::digest(auth_token.as_bytes());
    bool::from(a.as_slice().ct_eq(b.as_slice()))
}

pub fn check_password_shape(
    tier: LockedTier,
    password: Option<&Value>,
    auth_token: &str,
) -> Result<String, VaultError> {
    let pw = password
        .and_then(|v| v.as_str())
        .ok_or_else(|| VaultError::bad("A password is required."))?;
    let min = min_password_length(tier);
    if pw.chars().count() < min {
        return Err(VaultError::bad(format!(
            "The password needs at least {min} characters."
        )));
    }
    if utf16_len(pw) > VAULT_MAX_PASSWORD_LENGTH {
        return Err(VaultError::bad("The password is too long."));
    }
    if is_auth_token(pw, auth_token) {
        return Err(VaultError::bad(
            "The vault password must not be PPM's own password.",
        ));
    }
    Ok(pw.to_string())
}

pub fn clean_name(name: Option<&Value>) -> Result<String, VaultError> {
    let raw = name
        .and_then(|v| v.as_str())
        .ok_or_else(|| VaultError::bad("A name is required."))?;
    let n = raw.trim();
    if n.is_empty() {
        return Err(VaultError::bad("A name is required."));
    }
    if utf16_len(n) > VAULT_MAX_NAME_LENGTH {
        return Err(VaultError::bad(format!(
            "A name may have at most {VAULT_MAX_NAME_LENGTH} characters."
        )));
    }
    if n.contains(['\r', '\n', '\0']) {
        return Err(VaultError::bad("A name must be one line."));
    }
    Ok(n.to_string())
}

pub fn clean_value(value: Option<&Value>) -> Result<String, VaultError> {
    let raw = value
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| VaultError::bad("A value is required."))?;
    let v = one_line_ending(raw);
    if utf16_len(&v) > VAULT_MAX_VALUE_LENGTH {
        return Err(VaultError::bad(format!(
            "A value may have at most {VAULT_MAX_VALUE_LENGTH} characters."
        )));
    }
    Ok(v)
}

pub fn clean_note(note: Option<&Value>) -> Result<Option<String>, VaultError> {
    match note {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) => {
            let n = one_line_ending(s);
            if utf16_len(&n) > VAULT_MAX_VALUE_LENGTH {
                return Err(VaultError::bad("The note is too long."));
            }
            Ok(Some(n))
        }
        _ => Err(VaultError::bad("The note is too long.")),
    }
}

pub fn clean_kind(kind: Option<&Value>) -> Result<String, VaultError> {
    let k = kind
        .and_then(|v| v.as_str())
        .filter(|s| is_vault_item_kind(s))
        .ok_or_else(|| VaultError::bad("Unknown item kind."))?;
    Ok(k.to_string())
}

fn clean_label(label: Option<&Value>, fallback: &str) -> Result<String, VaultError> {
    let cleaned = label
        .and_then(|v| v.as_str())
        .map(|s| {
            s.chars()
                .map(|c| if matches!(c, '\r' | '\n' | '\0') { ' ' } else { c })
                .collect::<String>()
                .trim()
                .to_string()
        })
        .unwrap_or_default();
    let out = if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    };
    if utf16_len(&out) > VAULT_MAX_LABEL_LENGTH {
        return Err(VaultError::bad(format!(
            "A label may have at most {VAULT_MAX_LABEL_LENGTH} characters."
        )));
    }
    Ok(out)
}

#[derive(Clone)]
pub struct VaultKeyRow {
    pub kdf_params: String,
    pub salt: Vec<u8>,
    pub dek_nonce: Vec<u8>,
    pub wrapped_dek: Vec<u8>,
    pub failed_attempts: i64,
    pub locked_until: i64,
}

#[derive(Clone)]
pub struct VaultItemRow {
    pub id: String,
    pub tier: String,
    pub name: String,
    pub kind: String,
    pub value_plain: Option<String>,
    pub ciphertext: Option<Vec<u8>>,
    pub nonce: Option<Vec<u8>>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone)]
pub struct VaultAttachmentRow {
    pub id: String,
    pub item_id: String,
    pub tier: LockedTier,
    pub label: String,
    pub mime: String,
    pub size: i64,
    pub file_id: String,
    pub meta_nonce: Vec<u8>,
    pub meta_ciphertext: Vec<u8>,
    pub created_at: i64,
    pub updated_at: i64,
}

pub fn get_key_row(db: &Connection, tier: LockedTier) -> rusqlite::Result<Option<VaultKeyRow>> {
    db.query_row(
        "SELECT kdf_params, salt, dek_nonce, wrapped_dek, failed_attempts, locked_until FROM vault_keys WHERE tier = ?1",
        [tier.as_str()],
        |r| {
            Ok(VaultKeyRow {
                kdf_params: r.get(0)?,
                salt: r.get(1)?,
                dek_nonce: r.get(2)?,
                wrapped_dek: r.get(3)?,
                failed_attempts: r.get(4)?,
                locked_until: r.get(5)?,
            })
        },
    )
    .optional()
}

#[allow(dead_code)]
pub fn is_tier_enabled(db: &Connection, tier: LockedTier) -> rusqlite::Result<bool> {
    Ok(get_key_row(db, tier)?.is_some())
}

fn set_attempts(db: &Connection, tier: LockedTier, failed: i64, locked_until: i64) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE vault_keys SET failed_attempts = ?1, locked_until = ?2 WHERE tier = ?3",
        params![failed, locked_until, tier.as_str()],
    )?;
    Ok(())
}

pub fn attempts_left(db: &Connection, tier: LockedTier) -> rusqlite::Result<i64> {
    let policy = attempt_policy(tier);
    match get_key_row(db, tier)? {
        None => Ok(policy.free),
        Some(row) => Ok((policy.free - row.failed_attempts).max(0)),
    }
}

fn gate(db: &Connection, tier: LockedTier, now: i64) -> rusqlite::Result<Result<(), i64>> {
    let Some(row) = get_key_row(db, tier)? else {
        return Ok(Ok(()));
    };
    let wait = row.locked_until - now;
    if wait > 0 {
        Ok(Err(wait))
    } else {
        Ok(Ok(()))
    }
}

fn record_failure(db: &Connection, tier: LockedTier, now: i64) -> rusqlite::Result<(i64, i64)> {
    let Some(row) = get_key_row(db, tier)? else {
        return Ok((0, 0));
    };
    let policy = attempt_policy(tier);
    let failed = row.failed_attempts + 1;
    let locked_for_ms = lockout_ms(policy, failed);
    let locked_until = if locked_for_ms > 0 {
        now + locked_for_ms
    } else {
        0
    };
    set_attempts(db, tier, failed, locked_until)?;
    Ok(((policy.free - failed).max(0), locked_for_ms))
}

fn record_success(db: &Connection, tier: LockedTier) -> rusqlite::Result<()> {
    if let Some(row) = get_key_row(db, tier)? {
        if row.failed_attempts != 0 || row.locked_until != 0 {
            set_attempts(db, tier, 0, 0)?;
        }
    }
    Ok(())
}

pub fn count_items(db: &Connection, tier: &str) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT COUNT(*) FROM vault_items WHERE tier = ?1",
        [tier],
        |r| r.get(0),
    )
}

pub fn to_item_meta(r: &VaultItemRow) -> Value {
    json!({
        "id": r.id,
        "tier": r.tier,
        "name": r.name,
        "kind": r.kind,
        "createdAt": r.created_at,
        "updatedAt": r.updated_at,
    })
}

pub fn to_attachment_meta(r: &VaultAttachmentRow) -> Value {
    json!({
        "id": r.id,
        "itemId": r.item_id,
        "label": r.label,
        "type": r.mime,
        "size": r.size,
        "createdAt": r.created_at,
        "updatedAt": r.updated_at,
    })
}

pub fn get_item_row(db: &Connection, id: &str) -> rusqlite::Result<Option<VaultItemRow>> {
    db.query_row(
        "SELECT id, tier, name, kind, value_plain, ciphertext, nonce, created_at, updated_at FROM vault_items WHERE id = ?1",
        [id],
        |r| {
            Ok(VaultItemRow {
                id: r.get(0)?,
                tier: r.get(1)?,
                name: r.get(2)?,
                kind: r.get(3)?,
                value_plain: r.get(4)?,
                ciphertext: r.get(5)?,
                nonce: r.get(6)?,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
            })
        },
    )
    .optional()
}

pub fn list_item_rows(db: &Connection, tier: Option<&str>) -> rusqlite::Result<Vec<VaultItemRow>> {
    let mut rows = Vec::new();
    if let Some(t) = tier {
        let mut st = db.prepare(
            "SELECT id, tier, name, kind, value_plain, ciphertext, nonce, created_at, updated_at FROM vault_items WHERE tier = ?1 ORDER BY name COLLATE NOCASE, id",
        )?;
        let iter = st.query_map([t], |r| {
            Ok(VaultItemRow {
                id: r.get(0)?,
                tier: r.get(1)?,
                name: r.get(2)?,
                kind: r.get(3)?,
                value_plain: r.get(4)?,
                ciphertext: r.get(5)?,
                nonce: r.get(6)?,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
            })
        })?;
        for r in iter {
            rows.push(r?);
        }
    } else {
        let mut st = db.prepare(
            "SELECT id, tier, name, kind, value_plain, ciphertext, nonce, created_at, updated_at FROM vault_items ORDER BY tier, name COLLATE NOCASE, id",
        )?;
        let iter = st.query_map([], |r| {
            Ok(VaultItemRow {
                id: r.get(0)?,
                tier: r.get(1)?,
                name: r.get(2)?,
                kind: r.get(3)?,
                value_plain: r.get(4)?,
                ciphertext: r.get(5)?,
                nonce: r.get(6)?,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
            })
        })?;
        for r in iter {
            rows.push(r?);
        }
    }
    Ok(rows)
}

pub fn list_attachment_rows(db: &Connection, item_id: Option<&str>) -> rusqlite::Result<Vec<VaultAttachmentRow>> {
    let mut rows = Vec::new();
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<VaultAttachmentRow> {
        let tier_str: String = r.get(2)?;
        let tier = LockedTier::parse(&tier_str).unwrap_or(LockedTier::Secure);
        Ok(VaultAttachmentRow {
            id: r.get(0)?,
            item_id: r.get(1)?,
            tier,
            label: r.get(3)?,
            mime: r.get(4)?,
            size: r.get(5)?,
            file_id: r.get(6)?,
            meta_nonce: r.get(7)?,
            meta_ciphertext: r.get(8)?,
            created_at: r.get(9)?,
            updated_at: r.get(10)?,
        })
    };
    if let Some(iid) = item_id {
        let mut st = db.prepare(
            "SELECT id, item_id, tier, label, mime, size, file_id, meta_nonce, meta_ciphertext, created_at, updated_at FROM vault_attachments WHERE item_id = ?1 ORDER BY created_at, id",
        )?;
        for r in st.query_map([iid], map_row)? {
            rows.push(r?);
        }
    } else {
        let mut st = db.prepare(
            "SELECT id, item_id, tier, label, mime, size, file_id, meta_nonce, meta_ciphertext, created_at, updated_at FROM vault_attachments ORDER BY item_id, created_at, id",
        )?;
        for r in st.query_map([], map_row)? {
            rows.push(r?);
        }
    }
    Ok(rows)
}

pub fn get_attachment_row(db: &Connection, id: &str) -> rusqlite::Result<Option<VaultAttachmentRow>> {
    db.query_row(
        "SELECT id, item_id, tier, label, mime, size, file_id, meta_nonce, meta_ciphertext, created_at, updated_at FROM vault_attachments WHERE id = ?1",
        [id],
        |r| {
            let tier_str: String = r.get(2)?;
            let tier = LockedTier::parse(&tier_str).unwrap_or(LockedTier::Secure);
            Ok(VaultAttachmentRow {
                id: r.get(0)?,
                item_id: r.get(1)?,
                tier,
                label: r.get(3)?,
                mime: r.get(4)?,
                size: r.get(5)?,
                file_id: r.get(6)?,
                meta_nonce: r.get(7)?,
                meta_ciphertext: r.get(8)?,
                created_at: r.get(9)?,
                updated_at: r.get(10)?,
            })
        },
    )
    .optional()
}

fn with_files(db: &Connection, rows: &[VaultItemRow]) -> rusqlite::Result<Vec<Value>> {
    let mut by_item: HashMap<String, Vec<Value>> = HashMap::new();
    for att in list_attachment_rows(db, None)? {
        by_item
            .entry(att.item_id.clone())
            .or_default()
            .push(to_attachment_meta(&att));
    }
    Ok(rows
        .iter()
        .map(|r| {
            let mut v = to_item_meta(r);
            if let Some(list) = by_item.get(&r.id) {
                if !list.is_empty() {
                    v["attachments"] = json!(list);
                }
            }
            v
        })
        .collect())
}

pub fn list_items_json(db: &Connection, tier: Option<&str>) -> Result<Vec<Value>, VaultError> {
    if let Some(t) = tier {
        if !is_vault_tier(t) {
            return Err(VaultError::bad("Unknown vault tier."));
        }
    }
    let rows = list_item_rows(db, tier)?;
    Ok(with_files(db, &rows)?)
}

pub fn status_json(
    db: &Connection,
    open_until: impl Fn(LockedTier) -> i64,
    grants: Vec<Value>,
) -> rusqlite::Result<Value> {
    let now = now_ms();
    let tier_status = |t: LockedTier| -> rusqlite::Result<Value> {
        let row = get_key_row(db, t)?;
        let enabled = row.is_some();
        let locked_until = row
            .as_ref()
            .map(|r| if r.locked_until > now { r.locked_until } else { 0 })
            .unwrap_or(0);
        let settings_open_until = if enabled { open_until(t) } else { 0 };
        Ok(json!({
            "enabled": enabled,
            "itemCount": count_items(db, t.as_str())?,
            "lockedUntil": locked_until,
            "attemptsLeft": attempts_left(db, t)?,
            "settingsOpenUntil": settings_open_until,
        }))
    };
    Ok(json!({
        "publicCount": count_items(db, "public")?,
        "tiers": {
            "secure": tier_status(LockedTier::Secure)?,
            "sealed": tier_status(LockedTier::Sealed)?,
        },
        "grants": grants,
    }))
}

fn check_other_tier_sync(
    db: &Connection,
    tier: LockedTier,
    password: &str,
) -> Result<(), VaultError> {
    let other = tier.other();
    let Some(row) = get_key_row(db, other)? else {
        return Ok(());
    };
    let now = now_ms();
    if let Err(retry_after_ms) = gate(db, other, now)? {
        let s = (retry_after_ms + 999) / 1000;
        return Err(VaultError::with_status(
            StatusCode::LOCKED,
            format!("Too many wrong passwords on the other tier. Try again in {s} seconds."),
        ));
    }
    record_failure(db, other, now)?;
    let params = parse_kdf_params(&row.kdf_params)
        .map_err(|_| VaultError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "The vault could not complete this."))?;
    let mut kek = derive_kek(password, &row.salt, params)
        .map_err(|_| VaultError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "The vault could not complete this."))?;
    let dek = unwrap_dek(&kek, &row.dek_nonce, &row.wrapped_dek, other);
    zero_bytes(&mut kek);
    if let Some(mut d) = dek {
        zero_bytes(&mut d);
        let msg = match tier {
            LockedTier::Sealed => "This password must differ from the Secure tier's password.",
            LockedTier::Secure => "This password must differ from the Sealed tier's password.",
        };
        return Err(VaultError::bad(msg));
    }
    Ok(())
}

pub fn unlock_sync(
    db: &Connection,
    tier: LockedTier,
    password: Option<&Value>,
) -> Result<UnlockResult, VaultError> {
    let Some(row) = get_key_row(db, tier)? else {
        return Ok(UnlockResult::Err(UnlockFailure::NotEnabled {
            message: "This tier of the vault is not turned on.".into(),
        }));
    };
    let now = now_ms();
    if let Err(retry_after_ms) = gate(db, tier, now)? {
        let s = (retry_after_ms + 999) / 1000;
        return Ok(UnlockResult::Err(UnlockFailure::LockedOut {
            retry_after_ms,
            message: format!("Too many wrong passwords. Try again in {s} seconds."),
        }));
    }
    let mut dek = None;
    if let Some(pw) = password.and_then(|v| v.as_str()) {
        if !pw.is_empty() && utf16_len(pw) <= VAULT_MAX_PASSWORD_LENGTH {
            let params = parse_kdf_params(&row.kdf_params).map_err(|_| {
                VaultError::with_status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "The vault could not complete this.",
                )
            })?;
            let mut kek = derive_kek(pw, &row.salt, params).map_err(|_| {
                VaultError::with_status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "The vault could not complete this.",
                )
            })?;
            dek = unwrap_dek(&kek, &row.dek_nonce, &row.wrapped_dek, tier);
            zero_bytes(&mut kek);
        }
    }
    let Some(dek) = dek else {
        let (left, locked_for_ms) = record_failure(db, tier, now)?;
        return Ok(UnlockResult::Err(UnlockFailure::WrongPassword {
            attempts_left: left,
            locked_for_ms,
            message: "Wrong password".into(),
        }));
    };
    record_success(db, tier)?;
    Ok(UnlockResult::Ok(dek))
}

pub fn enable_tier_sync(
    db: &Connection,
    tier: LockedTier,
    password: Option<&Value>,
    auth_token: &str,
    kdf_params: KdfParams,
) -> Result<(), VaultError> {
    let pw = check_password_shape(tier, password, auth_token)?;
    if get_key_row(db, tier)?.is_some() {
        return Err(VaultError::with_status(
            StatusCode::CONFLICT,
            "This tier is already turned on.",
        ));
    }
    check_other_tier_sync(db, tier, &pw)?;
    let salt = new_salt().map_err(|_| {
        VaultError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    })?;
    let mut dek = new_dek().map_err(|_| {
        VaultError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    })?;
    let mut kek = derive_kek(&pw, &salt, kdf_params).map_err(|_| {
        zero_bytes(&mut dek);
        VaultError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    })?;
    let wrap_res = wrap_dek(&kek, &dek, tier);
    zero_bytes(&mut kek);
    zero_bytes(&mut dek);
    let (nonce, wrapped) = wrap_res.map_err(|_| {
        VaultError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    })?;
    let params_json = serde_json::to_string(&kdf_params).unwrap_or_else(|_| {
        serde_json::to_string(&VAULT_KDF_PARAMS).unwrap()
    });
    db.execute(
        "INSERT INTO vault_keys (tier, kdf, kdf_params, salt, dek_nonce, wrapped_dek, created_at) VALUES (?1, 'scrypt', ?2, ?3, ?4, ?5, ?6)",
        params![
            tier.as_str(),
            params_json,
            salt.as_slice(),
            nonce.as_slice(),
            wrapped.as_slice(),
            now_ms()
        ],
    )?;
    Ok(())
}

pub fn change_password_sync(
    db: &Connection,
    tier: LockedTier,
    old_password: Option<&Value>,
    new_password: Option<&Value>,
    auth_token: &str,
    kdf_params: KdfParams,
) -> Result<Result<(), UnlockFailure>, VaultError> {
    let pw = check_password_shape(tier, new_password, auth_token)?;
    let mut dek = match unlock_sync(db, tier, old_password)? {
        UnlockResult::Ok(d) => d,
        UnlockResult::Err(f) => return Ok(Err(f)),
    };
    let res = (|| -> Result<(), VaultError> {
        check_other_tier_sync(db, tier, &pw)?;
        let salt = new_salt().map_err(|_| {
            VaultError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The vault could not complete this.",
            )
        })?;
        let mut kek = derive_kek(&pw, &salt, kdf_params).map_err(|_| {
            VaultError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The vault could not complete this.",
            )
        })?;
        let wrap_res = wrap_dek(&kek, &dek, tier);
        zero_bytes(&mut kek);
        let (nonce, wrapped) = wrap_res.map_err(|_| {
            VaultError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The vault could not complete this.",
            )
        })?;
        let params_json = serde_json::to_string(&kdf_params).unwrap();
        db.execute(
            "UPDATE vault_keys SET kdf_params = ?1, salt = ?2, dek_nonce = ?3, wrapped_dek = ?4, failed_attempts = 0, locked_until = 0 WHERE tier = ?5",
            params![
                params_json,
                salt.as_slice(),
                nonce.as_slice(),
                wrapped.as_slice(),
                tier.as_str()
            ],
        )?;
        Ok(())
    })();
    zero_bytes(&mut dek);
    res.map(Ok)
}

pub fn delete_tier_sync(
    db: &mut Connection,
    home: &Path,
    tier: LockedTier,
    password: Option<&Value>,
) -> Result<Result<usize, UnlockFailure>, VaultError> {
    let mut dek = match unlock_sync(db, tier, password)? {
        UnlockResult::Ok(d) => d,
        UnlockResult::Err(f) => return Ok(Err(f)),
    };
    zero_bytes(&mut dek);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let file_ids: Vec<String> = {
        let mut st = tx.prepare("SELECT file_id FROM vault_attachments WHERE tier = ?1")?;
        let rows = st.query_map([tier.as_str()], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    tx.execute("DELETE FROM vault_attachments WHERE tier = ?1", [tier.as_str()])?;
    let removed = tx.execute("DELETE FROM vault_items WHERE tier = ?1", [tier.as_str()])?;
    tx.execute("DELETE FROM vault_keys WHERE tier = ?1", [tier.as_str()])?;
    tx.commit()?;
    let dir = vault_files_dir(home);
    let now = now_ms();
    for fid in &file_ids {
        retire_vault_file(fid, &dir, now);
    }
    Ok(Ok(removed))
}

fn decrypt_row(row: &VaultItemRow, dek: &[u8; KEY_BYTES]) -> Result<VaultPayload, VaultError> {
    let Some(tier) = LockedTier::parse(&row.tier) else {
        return Err(VaultError::bad("This item is damaged."));
    };
    let (Some(nonce), Some(ct)) = (row.nonce.as_deref(), row.ciphertext.as_deref()) else {
        return Err(VaultError::bad("This item is damaged."));
    };
    decrypt_item(dek, tier, &row.id, nonce, ct).ok_or_else(|| {
        VaultError::with_status(
            StatusCode::CONFLICT,
            "This item does not open with the tier's key; it may have been tampered with.",
        )
    })
}

fn sealed_columns(
    tier: &str,
    id: &str,
    payload: &VaultPayload,
    dek: Option<&[u8; KEY_BYTES]>,
) -> Result<(Option<String>, Option<Vec<u8>>, Option<Vec<u8>>), VaultError> {
    if tier == "public" {
        return Ok((Some(payload.value.clone()), None, None));
    }
    let locked = LockedTier::parse(tier).ok_or_else(|| VaultError::bad("Unknown vault tier."))?;
    let key = dek.ok_or_else(|| VaultError::with_status(StatusCode::LOCKED, "Unlock this tier first."))?;
    let (nonce, ciphertext) = encrypt_item(key, locked, id, payload).map_err(|_| {
        VaultError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    })?;
    Ok((None, Some(ciphertext), Some(nonce.to_vec())))
}

pub fn add_item(
    db: &Connection,
    tier: &str,
    name: Option<&Value>,
    kind: Option<&Value>,
    value: Option<&Value>,
    note: Option<&Value>,
    dek: Option<&[u8; KEY_BYTES]>,
) -> Result<Value, VaultError> {
    if !is_vault_tier(tier) {
        return Err(VaultError::bad("Unknown vault tier."));
    }
    if let Some(lt) = LockedTier::parse(tier) {
        if get_key_row(db, lt)?.is_none() {
            return Err(VaultError::with_status(
                StatusCode::CONFLICT,
                "Turn this tier on first.",
            ));
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let t = now_ms();
    let payload = VaultPayload {
        value: clean_value(value)?,
        note: clean_note(note)?,
    };
    let name = clean_name(name)?;
    let kind = clean_kind(kind)?;
    let (value_plain, ciphertext, nonce) = sealed_columns(tier, &id, &payload, dek)?;
    let row = VaultItemRow {
        id: id.clone(),
        tier: tier.to_string(),
        name,
        kind,
        value_plain,
        ciphertext,
        nonce,
        created_at: t,
        updated_at: t,
    };
    db.execute(
        "INSERT INTO vault_items (id, tier, name, kind, value_plain, ciphertext, nonce, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            row.id,
            row.tier,
            row.name,
            row.kind,
            row.value_plain,
            row.ciphertext,
            row.nonce,
            row.created_at,
            row.updated_at
        ],
    )?;
    Ok(to_item_meta(&row))
}

pub fn update_item(
    db: &Connection,
    id: &str,
    name: Option<&Value>,
    kind: Option<&Value>,
    value: Option<&Value>,
    note: Option<&Value>,
    dek: Option<&[u8; KEY_BYTES]>,
) -> Result<Value, VaultError> {
    let row = get_item_row(db, id)?
        .ok_or_else(|| VaultError::with_status(StatusCode::NOT_FOUND, "No such vault item."))?;
    let mut next = row.clone();
    next.updated_at = now_ms();
    if let Some(n) = name {
        next.name = clean_name(Some(n))?;
    }
    if let Some(k) = kind {
        next.kind = clean_kind(Some(k))?;
    }
    if row.tier == "public" {
        if let Some(v) = value {
            next.value_plain = Some(clean_value(Some(v))?);
        }
    } else {
        let key = dek.ok_or_else(|| {
            VaultError::with_status(StatusCode::LOCKED, "Unlock this tier first.")
        })?;
        let current = decrypt_row(&row, key)?;
        let payload = VaultPayload {
            value: match value {
                Some(v) => clean_value(Some(v))?,
                None => current.value,
            },
            note: match note {
                Some(n) => clean_note(Some(n))?,
                None => current.note,
            },
        };
        let (vp, ct, nonce) = sealed_columns(&row.tier, id, &payload, Some(key))?;
        next.value_plain = vp;
        next.ciphertext = ct;
        next.nonce = nonce;
    }
    db.execute(
        "UPDATE vault_items SET tier = ?1, name = ?2, kind = ?3, value_plain = ?4, ciphertext = ?5, nonce = ?6, updated_at = ?7 WHERE id = ?8",
        params![
            next.tier,
            next.name,
            next.kind,
            next.value_plain,
            next.ciphertext,
            next.nonce,
            next.updated_at,
            next.id
        ],
    )?;
    Ok(to_item_meta(&next))
}

pub fn delete_item(
    db: &mut Connection,
    home: &Path,
    id: &str,
    dek: Option<&[u8; KEY_BYTES]>,
) -> Result<(), VaultError> {
    let row = get_item_row(db, id)?
        .ok_or_else(|| VaultError::with_status(StatusCode::NOT_FOUND, "No such vault item."))?;
    if row.tier != "public" {
        let key = dek.ok_or_else(|| {
            VaultError::with_status(StatusCode::LOCKED, "Unlock this tier first.")
        })?;
        decrypt_row(&row, key)?;
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let file_ids: Vec<String> = {
        let mut st = tx.prepare("SELECT file_id FROM vault_attachments WHERE item_id = ?1")?;
        let rows = st.query_map([id], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    tx.execute("DELETE FROM vault_attachments WHERE item_id = ?1", [id])?;
    tx.execute("DELETE FROM vault_items WHERE id = ?1", [id])?;
    tx.commit()?;
    let dir = vault_files_dir(home);
    let now = now_ms();
    for fid in &file_ids {
        retire_vault_file(fid, &dir, now);
    }
    Ok(())
}

pub fn read_public(db: &Connection, id: &str) -> Result<Value, VaultError> {
    let row = get_item_row(db, id)?.filter(|r| r.tier == "public").ok_or_else(|| {
        VaultError::with_status(StatusCode::NOT_FOUND, "No such public item.")
    })?;
    let mut v = to_item_meta(&row);
    v["value"] = json!(row.value_plain.unwrap_or_default());
    Ok(v)
}

pub fn read_locked(
    db: &Connection,
    tier: LockedTier,
    id: &str,
    dek: &[u8; KEY_BYTES],
) -> Result<Value, VaultError> {
    let row = get_item_row(db, id)?
        .filter(|r| r.tier == tier.as_str())
        .ok_or_else(|| {
            VaultError::with_status(
                StatusCode::NOT_FOUND,
                format!("No such {} item.", tier.as_str()),
            )
        })?;
    let payload = decrypt_row(&row, dek)?;
    let mut v = to_item_meta(&row);
    v["value"] = json!(payload.value);
    if let Some(note) = payload.note.filter(|s| !s.is_empty()) {
        v["note"] = json!(note);
    }
    Ok(v)
}

fn open_file_meta(row: &VaultAttachmentRow, dek: &[u8; KEY_BYTES]) -> Result<(String, String), VaultError> {
    let mut plain = decrypt_file_part(
        dek,
        row.tier,
        &row.item_id,
        &row.id,
        FilePart::Meta,
        &row.meta_nonce,
        &row.meta_ciphertext,
    )
    .ok_or_else(|| {
        VaultError::with_status(
            StatusCode::CONFLICT,
            "This file does not open with the tier's key; it may have been tampered with.",
        )
    })?;
    let parsed = serde_json::from_slice::<Value>(&plain).ok();
    zero_bytes(&mut plain);
    let Some(obj) = parsed else {
        return Err(VaultError::with_status(
            StatusCode::CONFLICT,
            "This file's record is damaged.",
        ));
    };
    let (Some(name), Some(sha256)) = (
        obj.get("name").and_then(|v| v.as_str()),
        obj.get("sha256").and_then(|v| v.as_str()),
    ) else {
        return Err(VaultError::with_status(
            StatusCode::CONFLICT,
            "This file's record is damaged.",
        ));
    };
    Ok((name.to_string(), sha256.to_string()))
}

fn open_file_body(
    row: &VaultAttachmentRow,
    dek: &[u8; KEY_BYTES],
    expected_sha256: &str,
    dir: &Path,
) -> Result<Vec<u8>, VaultError> {
    let raw = read_vault_file(&row.file_id, dir).ok_or_else(|| {
        VaultError::with_status(
            StatusCode::CONFLICT,
            "This file is missing on disk. Restore it from a backup with `ppm restore`.",
        )
    })?;
    let Some((nonce, ct)) = parse_vault_file_bytes(&raw) else {
        return Err(VaultError::with_status(
            StatusCode::CONFLICT,
            "This file does not open with the tier's key; it may have been tampered with.",
        ));
    };
    let mut body = decrypt_file_part(dek, row.tier, &row.item_id, &row.id, FilePart::Body, nonce, ct)
        .ok_or_else(|| {
            VaultError::with_status(
                StatusCode::CONFLICT,
                "This file does not open with the tier's key; it may have been tampered with.",
            )
        })?;
    let actual_sha: String = Sha256::digest(&body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if actual_sha != expected_sha256 {
        zero_bytes(&mut body);
        return Err(VaultError::with_status(
            StatusCode::CONFLICT,
            "This file does not match its checksum.",
        ));
    }
    Ok(body)
}

fn seal_file_for(
    tier: LockedTier,
    item_id: &str,
    attachment_id: &str,
    dek: &[u8; KEY_BYTES],
    body: &[u8],
    name: &str,
    sha256: &str,
    dir: &Path,
) -> Result<(String, Vec<u8>, Vec<u8>), VaultError> {
    let file_id = new_vault_file_id().map_err(|_| {
        VaultError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    })?;
    let (body_nonce, body_ct) =
        encrypt_file_part(dek, tier, item_id, attachment_id, FilePart::Body, body).map_err(|_| {
            VaultError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The vault could not complete this.",
            )
        })?;
    let disk_bytes = vault_file_bytes(&body_nonce, &body_ct);
    write_vault_file(&file_id, &disk_bytes, dir).map_err(|_| {
        VaultError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    })?;
    let mut meta_plain = serde_json::to_vec(&json!({ "name": name, "sha256": sha256 })).unwrap();
    let sealed_meta =
        encrypt_file_part(dek, tier, item_id, attachment_id, FilePart::Meta, &meta_plain);
    zero_bytes(&mut meta_plain);
    let (meta_nonce, meta_ct) = sealed_meta.map_err(|_| {
        retire_vault_file(&file_id, dir, now_ms());
        VaultError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    })?;
    Ok((file_id, meta_nonce.to_vec(), meta_ct))
}

pub fn move_item(
    db: &mut Connection,
    home: &Path,
    id: &str,
    to: &str,
    from_dek: Option<&[u8; KEY_BYTES]>,
    to_dek: Option<&[u8; KEY_BYTES]>,
) -> Result<Value, VaultError> {
    if !is_vault_tier(to) {
        return Err(VaultError::bad("Unknown vault tier."));
    }
    let row = get_item_row(db, id)?
        .ok_or_else(|| VaultError::with_status(StatusCode::NOT_FOUND, "No such vault item."))?;
    if row.tier == to {
        return Ok(to_item_meta(&row));
    }
    if let Some(to_lt) = LockedTier::parse(to) {
        if get_key_row(db, to_lt)?.is_none() {
            return Err(VaultError::with_status(
                StatusCode::CONFLICT,
                "Turn that tier on first.",
            ));
        }
    }
    let payload = if row.tier == "public" {
        VaultPayload {
            value: row.value_plain.clone().unwrap_or_default(),
            note: None,
        }
    } else {
        let fk = from_dek.ok_or_else(|| {
            VaultError::with_status(StatusCode::LOCKED, "Unlock the item's tier first.")
        })?;
        decrypt_row(&row, fk)?
    };
    if LockedTier::parse(to).is_some() && to_dek.is_none() {
        return Err(VaultError::with_status(
            StatusCode::LOCKED,
            "Unlock the target tier first.",
        ));
    }
    let att_rows = list_attachment_rows(db, Some(id))?;
    if !att_rows.is_empty() && to == "public" {
        return Err(VaultError::with_status(
            StatusCode::CONFLICT,
            "The Public tier cannot hold files. Remove this item's files first, or move it to the other locked tier.",
        ));
    }
    let now = now_ms();
    let (vp, ct, nonce) = sealed_columns(to, id, &payload, to_dek)?;
    let next = VaultItemRow {
        id: row.id.clone(),
        tier: to.to_string(),
        name: row.name.clone(),
        kind: row.kind.clone(),
        value_plain: vp,
        ciphertext: ct,
        nonce,
        created_at: row.created_at,
        updated_at: now,
    };

    let dir = vault_files_dir(home);
    let mut moved_atts: Vec<VaultAttachmentRow> = Vec::new();
    if !att_rows.is_empty() {
        if let (Some(_from_lt), Some(to_lt), Some(fk), Some(tk)) = (
            LockedTier::parse(&row.tier),
            LockedTier::parse(to),
            from_dek,
            to_dek,
        ) {
            for att in &att_rows {
                let res = (|| -> Result<VaultAttachmentRow, VaultError> {
                    let (orig_name, sha) = open_file_meta(att, fk)?;
                    let mut body = open_file_body(att, fk, &sha, &dir)?;
                    let sealed =
                        seal_file_for(to_lt, id, &att.id, tk, &body, &orig_name, &sha, &dir);
                    zero_bytes(&mut body);
                    let (new_fid, meta_nonce, meta_ct) = sealed?;
                    Ok(VaultAttachmentRow {
                        id: att.id.clone(),
                        item_id: att.item_id.clone(),
                        tier: to_lt,
                        label: att.label.clone(),
                        mime: att.mime.clone(),
                        size: att.size,
                        file_id: new_fid,
                        meta_nonce,
                        meta_ciphertext: meta_ct,
                        created_at: att.created_at,
                        updated_at: now_ms(),
                    })
                })();
                match res {
                    Ok(w) => moved_atts.push(w),
                    Err(e) => {
                        for w in &moved_atts {
                            retire_vault_file(&w.file_id, &dir, now_ms());
                        }
                        return Err(e);
                    }
                }
            }
        }
    }

    let tx_res = (|| -> rusqlite::Result<()> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE vault_items SET tier = ?1, name = ?2, kind = ?3, value_plain = ?4, ciphertext = ?5, nonce = ?6, updated_at = ?7 WHERE id = ?8",
            params![
                next.tier,
                next.name,
                next.kind,
                next.value_plain,
                next.ciphertext,
                next.nonce,
                next.updated_at,
                next.id
            ],
        )?;
        for w in &moved_atts {
            tx.execute(
                "UPDATE vault_attachments SET tier = ?1, label = ?2, file_id = ?3, meta_nonce = ?4, meta_ciphertext = ?5, updated_at = ?6 WHERE id = ?7",
                params![
                    w.tier.as_str(),
                    w.label,
                    w.file_id,
                    w.meta_nonce,
                    w.meta_ciphertext,
                    w.updated_at,
                    w.id
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    })();

    if let Err(e) = tx_res {
        for w in &moved_atts {
            retire_vault_file(&w.file_id, &dir, now_ms());
        }
        return Err(e.into());
    }
    for old in &att_rows {
        retire_vault_file(&old.file_id, &dir, now_ms());
    }
    Ok(with_files(db, &[next])?.into_iter().next().unwrap())
}

fn locked_item(
    db: &Connection,
    item_id: &str,
    dek: &[u8; KEY_BYTES],
) -> Result<(VaultItemRow, LockedTier), VaultError> {
    let item = get_item_row(db, item_id)?
        .ok_or_else(|| VaultError::with_status(StatusCode::NOT_FOUND, "No such vault item."))?;
    let Some(lt) = LockedTier::parse(&item.tier) else {
        return Err(VaultError::bad(
            "Files can only be attached to Secure and Sealed items.",
        ));
    };
    let (Some(nonce), Some(ct)) = (item.nonce.as_deref(), item.ciphertext.as_deref()) else {
        return Err(VaultError::with_status(
            StatusCode::CONFLICT,
            "This item does not open with the tier's key.",
        ));
    };
    if decrypt_item(dek, lt, &item.id, nonce, ct).is_none() {
        return Err(VaultError::with_status(
            StatusCode::CONFLICT,
            "This item does not open with the tier's key.",
        ));
    }
    Ok((item, lt))
}

pub fn add_file(
    db: &Connection,
    home: &Path,
    item_id: &str,
    file_name: Option<&str>,
    label: Option<&Value>,
    bytes: &[u8],
    dek: &[u8; KEY_BYTES],
) -> Result<Value, VaultError> {
    let (_item, tier) = locked_item(db, item_id, dek)?;
    if bytes.is_empty() {
        return Err(VaultError::bad("The file is empty."));
    }
    if bytes.len() > VAULT_FILE_MAX_BYTES {
        return Err(VaultError::with_status(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("A file may be at most {} MB.", VAULT_FILE_MAX_BYTES / (1024 * 1024)),
        ));
    }
    let mime = sniff_vault_file_type(bytes).ok_or_else(|| {
        VaultError::bad("Only JPEG, PNG and WebP photos and PDF files can be kept in the vault.")
    })?;
    let item_count: i64 = db.query_row(
        "SELECT COUNT(*) FROM vault_attachments WHERE item_id = ?1",
        [item_id],
        |r| r.get(0),
    )?;
    if item_count as usize >= VAULT_FILES_PER_ITEM {
        return Err(VaultError::with_status(
            StatusCode::CONFLICT,
            format!("An item may hold at most {VAULT_FILES_PER_ITEM} files."),
        ));
    }
    let total_bytes: i64 = db.query_row(
        "SELECT COALESCE(SUM(size), 0) FROM vault_attachments",
        [],
        |r| r.get(0),
    )?;
    if (total_bytes as usize).saturating_add(bytes.len()) > VAULT_FILES_TOTAL_BYTES {
        return Err(VaultError::with_status(
            StatusCode::CONFLICT,
            format!(
                "The vault's files may take at most {} MB in all.",
                VAULT_FILES_TOTAL_BYTES / (1024 * 1024)
            ),
        ));
    }
    let cleaned_name = clean_file_name(file_name, mime);
    let id = uuid::Uuid::new_v4().to_string();
    let t = now_ms();
    let count = item_count + 1;
    let fallback = if mime == "application/pdf" {
        format!("Document {count}")
    } else {
        format!("Photo {count}")
    };
    let final_label = clean_label(label, &fallback)?;
    let sha: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = vault_files_dir(home);
    let (file_id, meta_nonce, meta_ciphertext) =
        seal_file_for(tier, item_id, &id, dek, bytes, &cleaned_name, &sha, &dir)?;
    let row = VaultAttachmentRow {
        id: id.clone(),
        item_id: item_id.to_string(),
        tier,
        label: final_label,
        mime: mime.to_string(),
        size: bytes.len() as i64,
        file_id: file_id.clone(),
        meta_nonce,
        meta_ciphertext,
        created_at: t,
        updated_at: t,
    };
    if let Err(e) = db.execute(
        "INSERT INTO vault_attachments (id, item_id, tier, label, mime, size, file_id, meta_nonce, meta_ciphertext, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            row.id,
            row.item_id,
            row.tier.as_str(),
            row.label,
            row.mime,
            row.size,
            row.file_id,
            row.meta_nonce,
            row.meta_ciphertext,
            row.created_at,
            row.updated_at
        ],
    ) {
        retire_vault_file(&file_id, &dir, now_ms());
        return Err(e.into());
    }
    Ok(to_attachment_meta(&row))
}

pub struct VaultFileContent {
    pub mime: String,
    pub file_name: String,
    pub bytes: Vec<u8>,
}

pub fn read_file(
    db: &Connection,
    home: &Path,
    file_id: &str,
    dek: &[u8; KEY_BYTES],
) -> Result<VaultFileContent, VaultError> {
    let row = get_attachment_row(db, file_id)?
        .ok_or_else(|| VaultError::with_status(StatusCode::NOT_FOUND, "No such file."))?;
    let (file_name, sha) = open_file_meta(&row, dek)?;
    let dir = vault_files_dir(home);
    let mut bytes = open_file_body(&row, dek, &sha, &dir)?;
    if sniff_vault_file_type(&bytes) != Some(row.mime.as_str()) {
        zero_bytes(&mut bytes);
        return Err(VaultError::with_status(
            StatusCode::CONFLICT,
            "This file's type does not match its record; it may have been tampered with.",
        ));
    }
    Ok(VaultFileContent {
        mime: row.mime,
        file_name,
        bytes,
    })
}

pub fn rename_file(
    db: &Connection,
    file_id: &str,
    label: Option<&Value>,
    dek: &[u8; KEY_BYTES],
) -> Result<Value, VaultError> {
    let row = get_attachment_row(db, file_id)?
        .ok_or_else(|| VaultError::with_status(StatusCode::NOT_FOUND, "No such file."))?;
    open_file_meta(&row, dek)?;
    let mut next = row.clone();
    next.label = clean_label(label, &row.label)?;
    next.updated_at = now_ms();
    db.execute(
        "UPDATE vault_attachments SET tier = ?1, label = ?2, file_id = ?3, meta_nonce = ?4, meta_ciphertext = ?5, updated_at = ?6 WHERE id = ?7",
        params![
            next.tier.as_str(),
            next.label,
            next.file_id,
            next.meta_nonce,
            next.meta_ciphertext,
            next.updated_at,
            next.id
        ],
    )?;
    Ok(to_attachment_meta(&next))
}

pub fn remove_file(
    db: &Connection,
    home: &Path,
    file_id: &str,
    dek: &[u8; KEY_BYTES],
) -> Result<(), VaultError> {
    let row = get_attachment_row(db, file_id)?
        .ok_or_else(|| VaultError::with_status(StatusCode::NOT_FOUND, "No such file."))?;
    locked_item(db, &row.item_id, dek)?;
    db.execute("DELETE FROM vault_attachments WHERE id = ?1", [file_id])?;
    retire_vault_file(&row.file_id, &vault_files_dir(home), now_ms());
    Ok(())
}

pub fn sweep_files(db: &Connection, home: &Path) -> rusqlite::Result<usize> {
    let mut st = db.prepare("SELECT file_id FROM vault_attachments")?;
    let referenced: HashSet<String> = st
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    let dir = vault_files_dir(home);
    let now = now_ms();
    let retired = retire_unreferenced(&referenced, &dir, now);
    let _ = purge_retired(0, &dir, now);
    Ok(retired)
}
