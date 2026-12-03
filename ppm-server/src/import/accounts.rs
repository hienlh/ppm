//! Accounts importer: maps TS `accounts` (Claude), `codex_accounts`, and
//! `antigravity_accounts` into Rust's `managed_accounts` and
//! `antigravity_accounts`, rewrites `<source-home>/...` paths to
//! `<dest-home>/...`, and copies on-disk `codex-accounts/` and
//! `antigravity-accounts/` directories (never moving or modifying source).
//!
//! Never prints tokens, credentials, or secrets.
use super::{
    column_exists, copy_dir_recursive, rewrite_home_path, table_exists, ImportCtx, ImportReport,
};
use crate::storage::Result;
use rusqlite::params;
use serde_json::{json, Value};

fn looks_encrypted(value: &str) -> bool {
    // TS `account-crypto.ts` stores `iv(24 hex):tag(32 hex):ct(even hex, may be empty for "")`.
    let parts: Vec<&str> = value.split(':').collect();
    parts.len() == 3
        && parts[0].len() == 24
        && parts[1].len() == 32
        && parts[0].bytes().all(|b| b.is_ascii_hexdigit())
        && parts[1].bytes().all(|b| b.is_ascii_hexdigit())
        && parts[2].len() % 2 == 0
        && parts[2].bytes().all(|b| b.is_ascii_hexdigit())
}

fn decrypt_ts_secret(ctx: &ImportCtx<'_>, raw: &str, label: &str) -> Result<String> {
    if raw.is_empty() || !looks_encrypted(raw) {
        return Ok(raw.to_string());
    }
    if let Ok(plain) = super::decrypt_with_readonly_key(ctx.dest_home, raw) {
        return Ok(plain);
    }
    if let Some(sh) = ctx.source_home {
        if let Ok(plain) = super::decrypt_with_readonly_key(sh, raw) {
            return Ok(plain);
        }
    }
    Err(format!(
        "cannot decrypt {label}: ensure --source-home points to the directory containing account.key"
    )
    .into())
}

pub(crate) fn run(ctx: &ImportCtx<'_>, report: &mut ImportReport) -> Result<()> {
    // 1. Claude accounts: TS `accounts` -> Rust `managed_accounts(provider='claude')`
    if table_exists(ctx.source, "accounts")? {
        let col = |name: &str| -> Result<String> {
            Ok(if column_exists(ctx.source, "accounts", name)? {
                name.to_string()
            } else {
                "NULL".to_string()
            })
        };
        let sql = format!(
            "SELECT id, label, email, access_token, refresh_token, expires_at, status, cooldown_until, priority, total_requests, last_used_at, created_at, {}, {}, {}, {} FROM accounts ORDER BY created_at, rowid",
            col("profile_json")?,
            col("granted_at")?,
            col("refresh_expires_at")?,
            col("reauth_required")?,
        );
        let mut stmt = ctx.source.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let label: Option<String> = r.get(1)?;
            let email: Option<String> = r.get(2)?;
            let raw_access: String = r.get::<_, Option<String>>(3)?.unwrap_or_default();
            let raw_refresh: String = r.get::<_, Option<String>>(4)?.unwrap_or_default();
            let expires_at: Option<i64> = r.get(5)?;
            let status: String = r
                .get::<_, Option<String>>(6)?
                .unwrap_or_else(|| "active".into());
            let cooldown_until: Option<i64> = r.get(7)?;
            let priority: i64 = r.get::<_, Option<i64>>(8)?.unwrap_or(0);
            let total_requests: i64 = r.get::<_, Option<i64>>(9)?.unwrap_or(0);
            let last_used_at: Option<i64> = r.get(10)?;
            let created_at: i64 = r.get::<_, Option<i64>>(11)?.unwrap_or(0);
            let profile_json: Option<String> = r.get(12)?;
            let granted_at: Option<i64> = r.get(13)?;
            let refresh_expires_at: Option<i64> = r.get(14)?;
            let reauth_required: bool = r.get::<_, Option<i64>>(15)?.unwrap_or(0) != 0;

            let profile_data: Value = profile_json
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or(Value::Null);

            let access_token = decrypt_ts_secret(ctx, &raw_access, &format!("Claude account {id}"))?;
            let refresh_token =
                decrypt_ts_secret(ctx, &raw_refresh, &format!("Claude account {id}"))?;

            let metadata = json!({
                "id": id,
                "label": label,
                "email": email,
                "expiresAt": expires_at,
                "status": status,
                "cooldownUntil": cooldown_until,
                "priority": priority,
                "totalRequests": total_requests,
                "lastUsedAt": last_used_at,
                "profileData": profile_data,
                "createdAt": created_at,
                "grantedAt": granted_at,
                "refreshExpiresAt": refresh_expires_at,
                "reauthRequired": reauth_required,
            });
            let creds = json!({
                "accessToken": access_token,
                "refreshToken": refresh_token,
            });
            let sealed = crate::schedules::secrets::encrypt(ctx.dest_home, &creds.to_string())?;
            ctx.tx.execute(
                "INSERT INTO managed_accounts(provider, id, metadata, credentials) VALUES('claude', ?1, ?2, ?3)
                 ON CONFLICT(provider, id) DO UPDATE SET metadata=excluded.metadata, credentials=excluded.credentials",
                params![id, metadata.to_string(), sealed],
            )?;
            count += 1;
        }
        report.add_count("claude_accounts", count);
    }

    // 2. Codex accounts: TS `codex_accounts` -> Rust `managed_accounts(provider='codex')`
    if table_exists(ctx.source, "codex_accounts")? {
        let has_status = column_exists(ctx.source, "codex_accounts", "status")?;
        let has_guard = column_exists(ctx.source, "codex_accounts", "daily_guard_enabled")?;
        let sql = format!(
            "SELECT id, label, type, home, plan_type, creds_enc, added_at, {}, {} FROM codex_accounts ORDER BY added_at ASC",
            if has_status { "status" } else { "'active'" },
            if has_guard { "daily_guard_enabled" } else { "1" },
        );
        let mut stmt = ctx.source.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let label: String = r
                .get::<_, Option<String>>(1)?
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| id.chars().take(8).collect());
            let kind: String = r.get(2)?;
            let raw_home: String = r.get(3)?;
            let plan_type: Option<String> = r.get(4)?;
            let creds_enc: Option<String> = r.get::<_, Option<String>>(5)?.filter(|s| !s.is_empty());
            let added_at: String = r
                .get::<_, Option<String>>(6)?
                .unwrap_or_else(|| "1970-01-01 00:00:00".into());
            let status = match r.get::<_, Option<String>>(7)?.as_deref() {
                Some("disabled") => "disabled",
                _ => "active",
            };
            let daily_guard_enabled = r.get::<_, Option<i64>>(8)?.unwrap_or(1) != 0;

            let rewritten_home = rewrite_home_path(&raw_home, ctx.source_home, ctx.dest_home);
            let metadata = json!({
                "id": id,
                "label": label,
                "type": kind,
                "home": rewritten_home,
                "planType": plan_type,
                "status": status,
                "dailyGuardEnabled": daily_guard_enabled,
                "addedAt": added_at,
            });
            let creds_value = match creds_enc {
                Some(ref raw) => {
                    let plain = decrypt_ts_secret(ctx, raw, &format!("Codex account {id}"))?;
                    serde_json::from_str::<Value>(&plain).map_err(|_| {
                        format!(
                            "invalid JSON credentials payload for Codex account {id} (payload redacted)"
                        )
                    })?
                }
                None => Value::Null,
            };
            let sealed = crate::schedules::secrets::encrypt(ctx.dest_home, &creds_value.to_string())?;
            ctx.tx.execute(
                "INSERT INTO managed_accounts(provider, id, metadata, credentials) VALUES('codex', ?1, ?2, ?3)
                 ON CONFLICT(provider, id) DO UPDATE SET metadata=excluded.metadata, credentials=excluded.credentials",
                params![id, metadata.to_string(), sealed],
            )?;
            count += 1;
        }
        report.add_count("codex_accounts", count);
    }

    // 3. Antigravity accounts: TS `antigravity_accounts` -> Rust `antigravity_accounts`
    ctx.tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS antigravity_accounts (
            id TEXT PRIMARY KEY,
            label TEXT,
            email TEXT,
            plan_type TEXT,
            home TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'active',
            added_at TEXT NOT NULL DEFAULT (datetime('now'))
        )",
    )?;
    if table_exists(ctx.source, "antigravity_accounts")? {
        let mut stmt = ctx.source.prepare(
            "SELECT id, label, email, plan_type, home, status, added_at FROM antigravity_accounts ORDER BY added_at ASC",
        )?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let label: Option<String> = r.get(1)?;
            let email: Option<String> = r.get(2)?;
            let plan_type: Option<String> = r.get(3)?;
            let raw_home: String = r.get::<_, Option<String>>(4)?.unwrap_or_default();
            let status = match r.get::<_, Option<String>>(5)?.as_deref() {
                Some("disabled") => "disabled",
                _ => "active",
            };
            let added_at: String = r
                .get::<_, Option<String>>(6)?
                .unwrap_or_else(|| "1970-01-01 00:00:00".into());

            let rewritten_home = if raw_home.is_empty() {
                raw_home
            } else {
                rewrite_home_path(&raw_home, ctx.source_home, ctx.dest_home)
            };

            ctx.tx.execute(
                "INSERT INTO antigravity_accounts(id, label, email, plan_type, home, status, added_at)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET label=excluded.label, email=excluded.email, plan_type=excluded.plan_type, home=excluded.home, status=excluded.status, added_at=excluded.added_at",
                params![id, label, email, plan_type, rewritten_home, status, added_at],
            )?;
            count += 1;
        }
        report.add_count("antigravity_accounts", count);
    }

    Ok(())
}

/// Stages on-disk account directories into `stage_root` before DB commit.
/// Never moves or modifies `source_home`. Returns the top-level directory names staged.
pub(crate) fn stage_dirs(
    source_home: Option<&std::path::Path>,
    stage_root: &std::path::Path,
    report: &mut ImportReport,
) -> Result<Vec<String>> {
    let Some(sh) = source_home else {
        return Ok(Vec::new());
    };
    let mut staged = Vec::new();
    for dir_name in ["codex-accounts", "antigravity-accounts"] {
        let src_dir = sh.join(dir_name);
        if let Ok(meta) = std::fs::symlink_metadata(&src_dir) {
            if !crate::storage::platform_win::is_symlink_or_reparse(&meta) && meta.is_dir() {
                let dst_dir = stage_root.join(dir_name);
                let _files = copy_dir_recursive(&src_dir, &dst_dir, true)?;
                staged.push(dir_name.into());
                report.copied_dirs.push(dir_name.into());
            }
        }
    }
    Ok(staged)
}
