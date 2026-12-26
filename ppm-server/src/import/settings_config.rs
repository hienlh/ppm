//! Core configuration & auth importer: maps TS `config` rows into Rust's
//! `auth(token)`, `settings(key, value)`, and `config(key, value)` (proxy keys).
//!
//! Never prints or logs tokens, passwords, or other secret values.
use super::{put_setting_raw, source_config_raw, table_exists, ImportCtx, ImportReport};
use crate::storage::Result;
use rusqlite::params;
use serde_json::{json, Value};

/// Core config keys copied into Rust `settings(key, value)` (JSON-encoded).
/// Peer extension keys (`notifications`, `ntfy`, `telegram*`, `web_push_*`,
/// `fcm`, `clawbot`, `ppmbot_telegram`, `assistant*`,
/// `ppm_tasks_wake_budget_state`) are owned by `import_ext`.
/// The switches TS read back only from 62e0cb35c on (`agent_org`, `smart_approvals`, `remembered_approvals`,
/// `hard_limits_in_bypass`, `android`, `cloud_url`: keys of `PpmConfig` with no `DEFAULT_CONFIG` entry) come
/// across as stored, like every other key here.
const CORE_SETTINGS_KEYS: &[&str] = &[
    "ai",
    "theme",
    "ui_prefs",
    "files.exclude",
    "files.searchExclude",
    "files.useIgnoreFiles",
    "account_cooldown_enabled",
    "account_max_retry",
    "account_round_robin_last",
    "account_strategy",
    "antigravity_models",
    "antigravity_slash_commands",
    "design.instructions",
    "device_name",
    "feature_intros",
    "host",
    "port",
    "log_level",
    "query_audit",
    "remembered_approvals",
    "smart_approvals",
    "hard_limits_in_bypass",
    "session_trace",
    "card_files",
    "session_baselines",
    "share_host",
    "tunnel",
    "update_channel",
    "voice_message",
    "web_browser",
    "server_run_log",
    "cloud_url",
    "android",
    "agent_org",
    "lastCloneDir",
];

/// Proxy config keys stored in Rust's `config(key, value)` text table.
const PROXY_CONFIG_KEYS: &[&str] = &["proxy_enabled", "proxy_auth_key"];

/// Dead TS migration/feature keys that Rust never reads.
const OBSOLETE_CONFIG_KEYS: &[&str] = &["ppmbot_migrated"];

/// Normalizes a TS `config.value` string into valid JSON text for Rust's
/// `settings(key, value)`. TS stores most rows as JSON (`{...}`, `"info"`,
/// `3210`, `false`), but a few string keys (`account_strategy`,
/// `account_round_robin_last`) are stored as raw unquoted text.
fn normalize_to_json_text(raw: &str) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(v) => v.to_string(),
        Err(_) => json!(raw).to_string(),
    }
}

pub(crate) fn run(ctx: &ImportCtx<'_>, report: &mut ImportReport) -> Result<()> {
    if !table_exists(ctx.source, "config")? {
        return Ok(());
    }

    // 1. Auth token -> Rust `auth(token)` AND `settings('auth')` (never print token)
    if let Some(raw_auth) = source_config_raw(ctx.source, "auth")? {
        let parsed: Value = serde_json::from_str(&raw_auth)?;
        if let Some(token) = parsed
            .get("token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            ctx.tx.execute("DELETE FROM auth", [])?;
            ctx.tx.execute("INSERT INTO auth(token) VALUES(?1)", [token])?;
            report.add_count("auth_token", 1);
        }
        put_setting_raw(ctx.tx, "auth", &parsed.to_string())?;
        report.add_count("settings", 1);
    }

    // 2. Core settings keys -> Rust `settings(key, value)`
    let mut settings_count = 0usize;
    for &key in CORE_SETTINGS_KEYS {
        if let Some(raw) = source_config_raw(ctx.source, key)? {
            let normalized = normalize_to_json_text(&raw);
            put_setting_raw(ctx.tx, key, &normalized)?;
            settings_count += 1;
        } else if matches!(key, "smart_approvals" | "remembered_approvals") {
            // The destination was opened as a new install, which turns both on; an install that existed
            // before keeps what it had, so one that never answered is asked as TS asks it.
            ctx.tx.execute("DELETE FROM settings WHERE key=?1", [key])?;
        }
    }
    report.add_count("settings", settings_count);

    // 3. Proxy keys -> Rust `config(key, value)`
    let mut proxy_count = 0usize;
    for &key in PROXY_CONFIG_KEYS {
        if let Some(raw) = source_config_raw(ctx.source, key)? {
            // Unwrap JSON-quoted text if TS stored it quoted, else keep raw text.
            let text = match serde_json::from_str::<Value>(&raw) {
                Ok(Value::String(s)) => s,
                Ok(Value::Bool(b)) => b.to_string(),
                _ => raw,
            };
            ctx.tx.execute(
                "INSERT INTO config(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, text],
            )?;
            proxy_count += 1;
        }
    }
    report.add_count("config_proxy", proxy_count);

    // 4. Obsolete TS keys -> account for explicitly as skipped
    let mut obsolete = 0usize;
    for &key in OBSOLETE_CONFIG_KEYS {
        if source_config_raw(ctx.source, key)?.is_some() {
            obsolete += 1;
        }
    }
    report.add_skipped("config_obsolete", obsolete);

    Ok(())
}
