//! `PUT /api/settings/session-trace` (the trace's two limits) and `PUT /api/settings/config-key` (what `ppm config set` calls).
//!
//! The reference keeps one config object; here each top-level key is a row of the `settings` table, read over the defaults
//! the reference starts with. `config-key` decides who may write a key exactly as `config-write-guard.ts` does.
use super::{json_body, settings_store as store};
use crate::api::{bad, db, ok, Failure, Reply};
use crate::Server;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, put},
    Router,
};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/settings/storage", get(storage))
        .route("/api/settings/session-trace", put(session_trace))
        .route("/api/settings/config-key", put(config_key))
        .route("/api/settings/next-step", get(next_step_get).put(next_step_put))
}

// ---- next-step box (ppm/155)

/// The `next_step` tool's switch, the fallback's settings, and what the fallback spent today.
fn next_step_reply(s: &Server, ai: &Value) -> Value {
    let fallback = crate::next_step::fallback_from_ai(ai);
    json!({
        "tool": crate::tab_tools::tool_on(ai, crate::next_step::TOOL),
        "fallback": fallback.enabled,
        "daily_budget_usd": fallback.daily_budget_usd,
        "spentTodayUsd": crate::next_step::live::spent_today(s),
    })
}

/// `GET /api/settings/next-step`.
async fn next_step_get(State(s): State<Server>) -> Reply {
    let ai = db(s.clone(), |c| Ok(store::get(c, "ai")?.unwrap_or(Value::Null)))
        .await
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.1))?;
    Ok(ok(next_step_reply(&s, &ai)))
}

/// `PUT /api/settings/next-step`: any of `tool`, `fallback`, `daily_budget_usd`; unknown fields are refused.
async fn next_step_put(State(s): State<Server>, body: Bytes) -> Reply {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let patch = crate::next_step::validate_patch(&body).map_err(|e| bad(&e))?;
    let ai = db(s.clone(), move |c| {
        let mut ai = store::get(c, "ai")?.filter(Value::is_object).unwrap_or_else(|| json!({}));
        crate::next_step::apply_patch(&mut ai, &patch);
        store::put(c, "ai", &ai)?;
        Ok(ai)
    })
    .await?;
    Ok(ok(next_step_reply(&s, &ai)))
}

/// A JavaScript number as JSON: whole values print without a fraction.
fn num(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15 {
        json!(f as i64)
    } else {
        json!(f)
    }
}

fn is_integer(v: &Value) -> Option<f64> {
    v.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0)
}

/// A stored object laid over its defaults, field by field.
fn merged(c: &Connection, key: &str, defaults: Value) -> Result<Value, Failure> {
    let mut out = defaults;
    if let (Some(base), Some(Value::Object(stored))) = (out.as_object_mut(), store::get(c, key)?) {
        for (k, v) in stored {
            base.insert(k, v);
        }
    }
    Ok(out)
}

// ---- storage & session trace

fn file_size_with_wal(path: &Path) -> u64 {
    let wal = PathBuf::from(format!("{}-wal", path.to_string_lossy()));
    let a = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let b = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    a.saturating_add(b)
}

fn backups_storage(home: &Path, db_path: &Path) -> Value {
    let dir = crate::database::backup::backups_dir(home);
    let db_stem = crate::database::backup::db_stem(db_path);
    let mut count = 0u64;
    let mut total_bytes = 0u64;
    let mut newest: Option<(String, f64)> = None;
    let mut others: HashMap<String, (u64, u64)> = HashMap::new();

    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(parsed) = crate::database::backup::parse_backup_name(&name) else {
                continue;
            };
            let stem = parsed.db_stem;
            let Ok(meta) = std::fs::metadata(entry.path()) else {
                continue;
            };
            let bytes = meta.len();
            if stem != db_stem {
                let row = others.entry(stem).or_insert((0, 0));
                row.0 += 1;
                row.1 = row.1.saturating_add(bytes);
                continue;
            }
            count += 1;
            total_bytes = total_bytes.saturating_add(bytes);
            if let Ok(mtime) = meta.modified() {
                let mtime_ms = mtime
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64() * 1000.0)
                    .unwrap_or(0.0);
                if newest.as_ref().is_none_or(|(_, best)| mtime_ms > *best) {
                    newest = Some((name, mtime_ms));
                }
            }
        }
    }

    let mut other_list: Vec<(String, u64, u64)> = others
        .into_iter()
        .map(|(s, (c, b))| (s, c, b))
        .collect();
    other_list.sort_by(|a, b| b.2.cmp(&a.2));

    json!({
        "dir": dir.to_string_lossy(),
        "dbStem": db_stem,
        "count": count,
        "totalBytes": total_bytes,
        "newest": newest.map(|(name, mtime_ms)| json!({ "name": name, "mtimeMs": mtime_ms })),
        "others": other_list.into_iter().map(|(s, c, b)| json!({ "dbStem": s, "count": c, "totalBytes": b })).collect::<Vec<_>>(),
    })
}

fn session_trace_storage(home: &Path, retention_days: Value, max_size_mb: Value) -> Value {
    let path = home.join("session-trace.db");
    if !path.exists() {
        return json!({
            "path": path.to_string_lossy(),
            "retention_days": retention_days,
            "max_size_mb": max_size_mb,
            "sizeBytes": 0,
            "oldestTs": Value::Null,
        });
    }
    let (size_bytes, oldest_ts) = match crate::session_trace::open(home) {
        Ok(db) => {
            let oldest: Option<i64> = db
                .query_row("SELECT MIN(ts) FROM session_events", [], |r| r.get(0))
                .ok()
                .flatten();
            (crate::session_trace::trace_db_size_bytes(&db), oldest)
        }
        Err(_) => (0, None),
    };
    json!({
        "path": path.to_string_lossy(),
        "retention_days": retention_days,
        "max_size_mb": max_size_mb,
        "sizeBytes": size_bytes,
        "oldestTs": oldest_ts,
    })
}

async fn storage(State(s): State<Server>) -> Reply {
    let home = s.home.clone();
    let (limits, (card_limits, baseline_limits)) = db(s, |c| Ok((merged(c, "session_trace", json!({"retention_days":30,"max_size_mb":500}))?, crate::storage_retention::read_limits(c)?))).await?;
    let data = tokio::task::spawn_blocking(move || {
        let db_path = crate::storage::db_path(&home).unwrap_or_else(|_| home.join("ppm-rs.db"));
        json!({
            "appDb": {
                "path": db_path.to_string_lossy(),
                "sizeBytes": file_size_with_wal(&db_path),
            },
            "backups": backups_storage(&home, &db_path),
            "sessionTrace": session_trace_storage(&home, limits["retention_days"].clone(), limits["max_size_mb"].clone()),
            "cardFiles": crate::storage_retention::card_files_overview(&home, card_limits),
            "sessionBaselines": crate::storage_retention::baselines_overview(&home, baseline_limits),
        })
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(ok(data))
}

async fn session_trace(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Reply {
    let body = json_body(&body)?;
    let Some(body) = body.as_object().cloned() else { return Err(bad("Body must be an object")) };
    let home = s.home.clone();
    let events = s.clone();
    let (retention, size) = db(s, move |c| {
        let current = merged(c, "session_trace", json!({"retention_days":30,"max_size_mb":500}))?;
        // A field left out keeps its value; one sent as null or anything else non-integer is refused.
        let pick = |name: &str| body.get(name).cloned().unwrap_or_else(|| current[name].clone());
        let (retention, size) = (pick("retention_days"), pick("max_size_mb"));
        let retention = is_integer(&retention).filter(|n| *n >= 1.0).ok_or_else(|| bad("retention_days must be a whole number of at least 1"))?;
        let size = is_integer(&size).filter(|n| *n >= 50.0).ok_or_else(|| bad("max_size_mb must be a whole number of at least 50"))?;
        store::put(c, "session_trace", &json!({"retention_days": num(retention), "max_size_mb": num(size)}))?;
        Ok((retention, size))
    })
    .await?;
    let trace = tokio::task::spawn_blocking(move || {
        let _ = crate::session_trace::cleanup_at(
            &home,
            retention,
            size,
            jiff::Timestamp::now().as_millisecond(),
        );
        session_trace_storage(&home, num(retention), num(size))
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    store::announce(&events, &headers, "session-trace");
    Ok(ok(trace))
}

// ---- which keys may be written, and by whom

const SECRET: &[&str] = &[
    "tunnel.namedTunnelToken", "share_host.token", "auth.token", "telegram.bot_token", "ntfy.token", "fcm", "assistant.mcp_servers",
    "ai.providers.*.api_key", "ai.memory.embedding.api_key",
];

const DEDICATED: &[(&str, &str)] = &[
    ("theme", "`ppm theme set` (or PPM's Settings → Appearance)"),
    ("ai.providers", "`ppm ai set providers.<id>.<setting>` (or PPM's Settings → AI Provider)"),
    ("ntfy", "`ppm notify ntfy set` (or PPM's Settings → Notifications); a new server drops the stored token"),
    ("telegram", "`ppm telegram-bot set --token-prompt` (or PPM's Settings → Notifications → Telegram)"),
    ("notifications", "`ppm notify set` and `ppm notify delay` (or PPM's Settings → Notifications)"),
    ("clawbot", "`ppm ppmbot set` (or PPM's Settings → PPM Assistant → Telegram)"),
    ("projects", "`ppm projects`"),
    ("remembered_approvals", "PPM's Settings → Approvals"),
    ("hard_limits_in_bypass", "PPM's Settings → Approvals"),
    ("agent_org", "PPM's new-features step (or `PUT /api/org/settings`)"),
];

const EXPOSURE: &[&str] = &[
    "auth", "host", "port", "tunnel", "share_host", "cloud_url", "ntfy", "assistant", "android", "ai.providers.*.cli_command",
    "ai.providers.*.base_url", "ai.providers.*.api_key_env", "ai.providers.*.permission_mode", "ai.ppm_tools", "ai.tab_tools", "web_browser",
    "update_channel", "ai.machine_guard", "ai.codex_cli_version",
];

/// Plain preferences, with the type each holds when it is not set yet.
const ALLOWED: &[(&str, &str)] = &[
    ("log_level", "string"),
    ("device_name", "string"),
    ("update_channel", "string"),
    ("query_audit.retention_days", "number"),
    ("query_audit.max_size_mb", "number"),
    ("session_trace.retention_days", "number"),
    ("session_trace.max_size_mb", "number"),
    ("ai.default_provider", "string"),
    ("ai.codex_cli_version", "string"),
    ("ai.new_chat_provider_mode", "string"),
    ("ai.share_provider_context", "boolean"),
    ("ai.leftover_processes_idle_minutes", "number"),
    ("ai.memory_warn_free_gb", "number"),
    ("ai.memory_block_free_gb", "number"),
    ("ai.idle_cli_release_minutes", "number"),
    ("ai.stall_wake_minutes", "number"),
    ("ai.wait_chain_wake_minutes", "number"),
    ("ai.chat_memory_max_gb", "number"),
    ("ai.machine_guard.no_native_rust_build", "boolean"),
    ("ai.machine_guard.block_ppm_db", "boolean"),
];

/// `key` is `pattern` or a dotted descendant of it; a `*` segment matches any one segment.
fn has_prefix(key: &str, pattern: &str) -> bool {
    let (k, p): (Vec<&str>, Vec<&str>) = (key.split('.').collect(), pattern.split('.').collect());
    k.len() >= p.len() && p.iter().zip(&k).all(|(seg, part)| *seg == "*" || seg == part)
}

pub(crate) fn is_secret_key(key: &str) -> bool {
    SECRET.iter().any(|p| has_prefix(key, p))
}

pub(crate) fn redact_secret_value(key: &str, value: &Value) -> Value {
    if is_secret_key(key) {
        return Value::String("[REDACTED]".to_owned());
    }
    if let Value::Object(map) = value {
        let mut out = Map::new();
        for (k, v) in map {
            let child = if key.is_empty() {
                k.clone()
            } else {
                format!("{key}.{k}")
            };
            out.insert(k.clone(), redact_secret_value(&child, v));
        }
        return Value::Object(out);
    }
    value.clone()
}

pub(crate) fn refusal_for(key: &str, ai_chat: bool) -> Option<String> {
    refusal(key, ai_chat)
}

fn refusal(key: &str, ai_chat: bool) -> Option<String> {
    if SECRET.iter().any(|p| has_prefix(key, p)) {
        return Some(format!("\"{key}\" is a secret and is never set through `config set`: change it in PPM's Settings."));
    }
    if let Some((_, place)) = DEDICATED.iter().find(|(p, _)| has_prefix(key, p)) {
        return Some(format!("\"{key}\" has its own settings: change it in {place}."));
    }
    if EXPOSURE.iter().any(|p| has_prefix(key, p)) {
        return ai_chat.then(|| format!("\"{key}\" decides who can reach this PPM or what it runs, so it is not changed from an AI chat. Give the user the command to run, or ask them to change it in Settings."));
    }
    if ALLOWED.iter().any(|(k, _)| *k == key) {
        return None;
    }
    Some(format!("\"{key}\" cannot be set with `config set`."))
}

// ---- JavaScript's own conversions

/// `String(value)` for a parsed JSON value.
pub(crate) fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.as_f64().map(|f| num(f)).map(|v| v.to_string()).unwrap_or_default(),
        Value::String(t) => t.clone(),
        Value::Array(items) => items.iter().map(|i| if i.is_null() { String::new() } else { js_string(i) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `Number(text)` for a string that is not blank: decimal, `0x`/`0o`/`0b`, with an exponent; NaN is None.
pub(crate) fn js_number(text: &str) -> Option<f64> {
    let t = super::appearance::js_trim(text);
    let radix = |digits: &str, base: u32| if digits.is_empty() { None } else { u64::from_str_radix(digits, base).ok().map(|n| n as f64) };
    match t.get(..2) {
        Some("0x" | "0X") => return radix(&t[2..], 16),
        Some("0o" | "0O") => return radix(&t[2..], 8),
        Some("0b" | "0B") => return radix(&t[2..], 2),
        _ => (),
    }
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    if !body.starts_with(|c: char| c.is_ascii_digit() || c == '.') || body.contains(|c: char| c == '_' || c.is_alphabetic() && c != 'e' && c != 'E') {
        return None;
    }
    t.parse::<f64>().ok().filter(|f| f.is_finite())
}

/// What the key holds when nothing was stored, and so what a write is typed by.
fn defaults_of(top: &str) -> Option<Value> {
    Some(match top {
        "device_name" => json!(""),
        "update_channel" => json!("stable"),
        "port" => json!(8080),
        "host" => json!("0.0.0.0"),
        "log_level" => json!("info"),
        "auth" => json!({"enabled": true, "token": ""}),
        "query_audit" | "session_trace" => json!({"retention_days": 30, "max_size_mb": 500}),
        "tunnel" => json!({"enabled": true, "mode": "quick"}),
        "share_host" => json!({"enabled": false, "mode": "quick"}),
        "web_browser" => json!({"maxTabs": 4, "idleStopMinutes": 10, "autoFps": true, "fpsCap": 12, "jpegQuality": 55, "allowLocalhost": true, "allowLan": true,
            "allowPublicTunnel": true, "audio": true, "aiControl": true, "aiWithoutAsking": false, "browserPath": null}),
        "assistant" => json!({"default_provider": null, "providers": {}, "instructions": "", "mcp_servers": [], "manager_default_mode": "default", "manager_template": "",
            "restart_news": true, "waiting_task_reminders": true, "auto_readonly_commands": true, "act_on_own": false, "db_write_connections": [], "report_file_dirs": []}),
        _ => return None,
    })
}

/// The top-level value of `top` as the reference's config would hold it: the stored row over the defaults.
fn current_top(c: &Connection, top: &str) -> Result<Option<Value>, Failure> {
    if top == "ai" {
        return Ok(Some(crate::chat::prepare::config(c)?));
    }
    let stored = store::get(c, top)?;
    Ok(match (defaults_of(top), stored) {
        (Some(Value::Object(mut base)), Some(Value::Object(over))) => {
            base.extend(over);
            Some(Value::Object(base))
        }
        (Some(_), Some(over)) => Some(over),
        (Some(base), None) => Some(base),
        (None, over) => over,
    })
}

fn nested<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |cur, part| cur.as_object().and_then(|o| o.get(part)))
}

/// Why `value` is not acceptable for `key`, or the value to store.
fn checked(key: &str, value: Value, current: &Value) -> Result<Value, String> {
    let text = || value.as_str().unwrap_or_default().to_string();
    let n = value.as_f64().unwrap_or(f64::NAN);
    match key {
        "log_level" => {
            let level = super::appearance::js_trim(&text()).to_lowercase();
            return if ["debug", "info", "warn", "error", "fatal"].contains(&level.as_str()) {
                Ok(json!(level))
            } else {
                Err(format!("Unknown log level \"{}\". Use one of: debug, info, warn, error, fatal", text()))
            };
        }
        "update_channel" if !matches!(value.as_str(), Some("stable" | "beta")) => {
            return Err("update_channel must be one of: stable, beta".into())
        }
        "ai.new_chat_provider_mode" if !matches!(value.as_str(), Some("default" | "follow-focus")) => {
            return Err("ai.new_chat_provider_mode must be default or follow-focus".into())
        }
        "ai.codex_cli_version" if !value.as_str().is_some_and(crate::codex::managed::valid_pin) => {
            return Err("ai.codex_cli_version must be a version >= 0.177.4, path or default".into())
        }
        "ai.default_provider" => {
            let providers = nested(current, "ai.providers").and_then(Value::as_object).cloned().unwrap_or_default();
            if !providers.contains_key(&text()) {
                return Err(format!("ai.default_provider \"{}\" is not a configured provider ({})", text(), providers.keys().cloned().collect::<Vec<_>>().join(", ")));
            }
        }
        "ai.leftover_processes_idle_minutes" if !(n.fract() == 0.0 && (0.0..=1440.0).contains(&n)) => {
            return Err("ai.leftover_processes_idle_minutes must be a whole number from 0 to 1440".into())
        }
        "ai.memory_warn_free_gb" | "ai.memory_block_free_gb" if !(n.is_finite() && (0.0..=512.0).contains(&n) && (n * 2.0).round() == n * 2.0) => {
            return Err(format!("{key} must be a number of GB from 0 to 512 (halves allowed), 0 for off"))
        }
        "ai.idle_cli_release_minutes" if !(n.fract() == 0.0 && (0.0..=10080.0).contains(&n)) => {
            return Err("ai.idle_cli_release_minutes must be a whole number from 0 to 10080, 0 for never".into())
        }
        "ai.chat_memory_max_gb" if !(n.fract() == 0.0 && (0.0..=1024.0).contains(&n)) => {
            return Err("ai.chat_memory_max_gb must be a whole number of GB from 0 to 1024, 0 for off".into())
        }
        "ai.stall_wake_minutes" | "ai.wait_chain_wake_minutes"
            if !(n.fract() == 0.0 && (0.0..=crate::tasks::child_alerts::wake_settings::MAX_WAKE_MINUTES as f64).contains(&n)) =>
        {
            return Err(format!("{key} must be a whole number from 0 to 1440, 0 for off"))
        }
        _ => (),
    }
    if (key.ends_with(".retention_days") || key.ends_with(".max_size_mb") || key == "port") && !(n.fract() == 0.0 && n >= 1.0) {
        return Err(format!("{key} must be a positive whole number"));
    }
    if key == "port" && n > 65535.0 {
        return Err("port must be at most 65535".into());
    }
    Ok(value)
}

/// The value as the type the key already holds, or the declared one when it is unset.
fn coerce(existing: Option<&Value>, raw: &Value, declared: Option<&str>) -> Result<Value, String> {
    let held = match existing {
        None | Some(Value::Null) => declared,
        Some(Value::Bool(_)) => Some("boolean"),
        Some(Value::Number(_)) => Some("number"),
        Some(Value::String(_)) => Some("string"),
        Some(_) => Some("object"),
    };
    match held {
        Some("object") => Err("holds a group of settings, not one value; set one of its keys".into()),
        Some("number") => {
            let n = match raw {
                Value::Number(n) => n.as_f64(),
                Value::String(t) if !super::appearance::js_trim(t).is_empty() => js_number(t),
                _ => None,
            };
            n.map(num).ok_or_else(|| format!("expects a number, got \"{}\"", js_string(raw)))
        }
        Some("boolean") => match raw {
            Value::Bool(b) => Ok(json!(b)),
            Value::String(t) if t == "true" || t == "1" => Ok(json!(true)),
            Value::String(t) if t == "false" || t == "0" => Ok(json!(false)),
            _ => Err(format!("expects true or false, got \"{}\"", js_string(raw))),
        },
        Some("string") => Ok(json!(js_string(raw))),
        _ => Err("is not a setting".into()),
    }
}

fn section_of(key: &str) -> Option<&'static str> {
    match key.split('.').next()? {
        "ai" => Some("ai"),
        "query_audit" => Some("query-audit"),
        "session_trace" => Some("session-trace"),
        _ => None,
    }
}

fn has_table(c: &Connection, table: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [table],
        |r| r.get(0),
    )
}

pub(crate) fn read_key(c: &Connection, key: &str) -> Result<Option<Value>, Failure> {
    let top = key.split('.').next().unwrap_or_default();
    if top.is_empty() {
        return Ok(None);
    }
    if !has_table(c, "settings")? {
        return Ok(read_default_key(key));
    }
    let Some(cur) = current_top(c, top)? else {
        return Ok(None);
    };
    let whole = json!({ top: cur });
    Ok(nested(&whole, key).cloned())
}

pub(crate) fn read_default_key(key: &str) -> Option<Value> {
    let top = key.split('.').next().unwrap_or_default();
    let cur = defaults_of(top)?;
    let whole = json!({ top: cur });
    nested(&whole, key).cloned()
}

fn note_for_key(key: &str) -> Option<&'static str> {
    match key {
        "tunnel.enabled" => Some("takes effect on next start (no-supervisor)"),
        "port" | "host" => Some("takes effect when PPM restarts"),
        _ => None,
    }
}

/// Validates, coerces, and persists a config key directly into `settings` (`PUT /api/settings/config-key`
/// and offline `ppm config set` fallback).
pub(crate) fn write_key_direct(
    c: &Connection,
    key: &str,
    raw: &Value,
    ai_chat: bool,
) -> Result<(Value, Option<&'static str>), Failure> {
    if let Some(why) = refusal(key, ai_chat) {
        return Err(Failure(StatusCode::FORBIDDEN, why));
    }
    // "default" is not a value to store: it removes the choice.
    if key == "ai.codex_cli_version" && crate::codex::managed::is_default_choice(raw) {
        let mut stored = store::get(c, "ai")?.unwrap_or_else(|| json!({}));
        stored.as_object_mut().map(|map| map.remove("codex_cli_version"));
        store::put(c, "ai", &stored)?;
        return Ok((json!("default"), None));
    }
    let top = key.split('.').next().unwrap_or_default().to_string();
    let current = current_top(c, &top)?;
    let whole = current.as_ref().map(|v| json!({ top.clone(): v }));
    let existing = whole.as_ref().and_then(|w| nested(w, key));
    let declared = ALLOWED.iter().find(|(k, _)| *k == key).map(|(_, t)| *t);
    if existing.is_none() && declared.is_none() {
        return Err(Failure(StatusCode::NOT_FOUND, format!("Config key \"{key}\" not found")));
    }
    let typed = coerce(existing, raw, declared).map_err(|e| bad(format!("\"{key}\" {e}")))?;
    let value = checked(key, typed, whole.as_ref().unwrap_or(&Value::Null)).map_err(bad)?;
    // An AI chat never lowers the memory guard's floor: the Settings pane or the Assistant's card do.
    if ai_chat && key == "ai.memory_block_free_gb" {
        let floor = crate::memory_guard::config::lowered_floor_refusal(current.as_ref().unwrap_or(&Value::Null), value.as_f64().unwrap_or(0.0));
        if let Some(why) = floor {
            return Err(Failure(StatusCode::FORBIDDEN, why));
        }
    }
    // Stored beside what was stored before, not beside the defaults: only the key written is added.
    let mut stored = store::get(c, &top)?.unwrap_or_else(|| json!({}));
    if key == top {
        stored = value.clone();
    } else {
        let mut cursor = &mut stored;
        let parts: Vec<&str> = key.split('.').skip(1).collect();
        for part in &parts[..parts.len() - 1] {
            if !cursor.get(*part).is_some_and(Value::is_object) {
                cursor[*part] = Value::Object(Map::new());
            }
            cursor = cursor.get_mut(*part).expect("just made");
        }
        if !cursor.is_object() {
            *cursor = json!({});
        }
        cursor[parts[parts.len() - 1]] = value.clone();
    }
    store::put(c, &top, &stored)?;
    if key == "log_level" {
        crate::plog::apply_config_level(value.as_str());
    }
    Ok((value, note_for_key(key)))
}

async fn config_key(State(s): State<Server>, headers: HeaderMap, ext: axum::http::Extensions, body: Bytes) -> Reply {
    const EXPECTED: &str = "Expected { key, value }";
    let parsed: Option<Value> = serde_json::from_slice(&body).ok();
    let (key, raw) = match parsed.as_ref().and_then(Value::as_object).map(|m| (m.get("key"), m.get("value"))) {
        Some((Some(Value::String(k)), Some(v))) if !k.is_empty() => (k.clone(), v.clone()),
        _ => return Err(bad(EXPECTED)),
    };
    let ai_chat = crate::chat_cli_token::from_ai_chat(&headers, &ext);
    if let Some(why) = refusal(&key, ai_chat) {
        return Err(Failure(StatusCode::FORBIDDEN, why));
    }
    let events = s.clone();
    let reply_key = key.clone();
    let (value, note) = db(s, move |c| write_key_direct(c, &key, &raw, ai_chat)).await?;
    if let Some(section) = section_of(&reply_key) {
        store::announce(&events, &HeaderMap::new(), section);
    }
    Ok(ok(json!({"key": reply_key, "value": value, "note": note})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    #[test]
    fn codex_cli_is_set_and_reset_by_the_user_only() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT)", []).unwrap();
        store::put(&db, "ai", &json!({"codex_media_frame_cap": 20})).unwrap();
        let set = |value: Value, ai_chat: bool| write_key_direct(&db, "ai.codex_cli_version", &value, ai_chat);
        assert!(set(json!("latest"), false).is_err());
        for reset in [json!("default"), json!(null)] {
            set(json!("path"), false).unwrap();
            assert_eq!(store::get(&db, "ai").unwrap().unwrap()["codex_cli_version"], "path");
            assert!(set(reset.clone(), true).is_err() && set(json!("path"), true).is_err());
            set(reset, false).unwrap();
            assert_eq!(store::get(&db, "ai").unwrap().unwrap(), json!({"codex_media_frame_cap": 20}));
        }
    }

    /// `ppm config set ai.memory_block_free_gb …` from an AI chat may raise the memory guard's floor, never lower it;
    /// the user's own terminal (no AI-chat header) may do either.
    #[tokio::test]
    async fn an_ai_chat_may_raise_the_memory_floor_but_not_lower_it() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let app = routes().with_state(server.clone());
        let put = |value: &str, ai_chat: bool| {
            let mut req = Request::put("/api/settings/config-key");
            if ai_chat {
                req = req.header("x-ppm-ai-chat", "1");
            }
            req.body(Body::from(format!(r#"{{"key":"ai.memory_block_free_gb","value":{value}}}"#))).unwrap()
        };
        let resp = app.clone().oneshot(put("12", true)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "raising from a chat");
        let resp = app.clone().oneshot(put("6", true)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "lowering from a chat");
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("12 GB now, 6 GB asked") && text.contains("Settings → AI Provider"), "{text}");
        let resp = app.clone().oneshot(put("0", true)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "switching it off from a chat");
        let resp = app.clone().oneshot(put("6", false)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "the user's own terminal");
    }

    #[tokio::test]
    async fn update_channel_config_key_validates_and_refuses_ai_chat() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let app = routes().with_state(server.clone());

        // AI chat is refused (exposure key).
        let resp = app
            .clone()
            .oneshot(
                Request::put("/api/settings/config-key")
                    .header("x-ppm-ai-chat", "1")
                    .body(Body::from(r#"{"key":"update_channel","value":"beta"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Invalid channel is rejected with 400.
        let resp = app
            .clone()
            .oneshot(
                Request::put("/api/settings/config-key")
                    .body(Body::from(r#"{"key":"update_channel","value":"canary"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(body["error"], "update_channel must be one of: stable, beta");

        // User call persists `beta` and then `stable`.
        for ch in ["beta", "stable"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::put("/api/settings/config-key")
                        .body(Body::from(json!({"key":"update_channel","value":ch}).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body: Value = serde_json::from_slice(
                &axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap(),
            )
            .unwrap();
            assert_eq!(body["data"]["key"], "update_channel");
            assert_eq!(body["data"]["value"], ch);
        }
    }

    #[test]
    fn secret_key_detection_and_deep_redaction() {
        assert!(is_secret_key("auth.token"));
        assert!(is_secret_key("tunnel.namedTunnelToken"));
        assert!(is_secret_key("tunnel.namedTunnelToken.raw"));
        assert!(is_secret_key("ai.providers.codex.api_key"));
        assert!(is_secret_key("assistant.mcp_servers"));
        assert!(!is_secret_key("tunnel.mode"));
        assert!(!is_secret_key("auth.enabled"));
        assert!(!is_secret_key("device_name"));

        let tunnel = json!({"enabled": true, "mode": "named", "namedTunnelToken": "top-secret"});
        assert_eq!(
            redact_secret_value("tunnel", &tunnel),
            json!({"enabled": true, "mode": "named", "namedTunnelToken": "[REDACTED]"})
        );
        let auth = json!({"enabled": true, "token": "abc123"});
        assert_eq!(
            redact_secret_value("auth", &auth),
            json!({"enabled": true, "token": "[REDACTED]"})
        );
        let ai = json!({"providers": {"codex": {"api_key": "sk-1", "model": "o3"}}});
        assert_eq!(
            redact_secret_value("ai", &ai),
            json!({"providers": {"codex": {"api_key": "[REDACTED]", "model": "o3"}}})
        );
    }

    #[test]
    fn read_and_write_key_direct_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        assert_eq!(read_key(&db, "port").unwrap(), Some(json!(8080)));
        assert_eq!(read_key(&db, "device_name").unwrap(), Some(json!("")));

        let (v, note) = write_key_direct(&db, "device_name", &json!("my-box"), false).unwrap();
        assert_eq!(v, json!("my-box"));
        assert_eq!(note, None);
        assert_eq!(read_key(&db, "device_name").unwrap(), Some(json!("my-box")));

        let (p, p_note) = write_key_direct(&db, "port", &json!("9091"), false).unwrap();
        assert_eq!(p, json!(9091));
        assert_eq!(p_note, Some("takes effect when PPM restarts"));
        assert_eq!(read_key(&db, "port").unwrap(), Some(json!(9091)));

        // AI chat cannot write exposure keys, and nobody can write secrets.
        assert!(write_key_direct(&db, "port", &json!("9093"), true).is_err());
        assert!(write_key_direct(&db, "auth.token", &json!("new"), false).is_err());
    }
}
