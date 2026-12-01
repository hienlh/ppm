use super::connection::{
    agy_command, call_ls_rpc, ensure_language_server_connection, DEFAULT_DAEMON_IDLE_TTL_MS,
};
use crate::{api, Server};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const AGY_USAGE_TIMEOUT_SECS: u64 = 15;
const LS_RPC_TIMEOUT_MS: u64 = 4_000;
const USAGE_CACHE_TTL: Duration = Duration::from_secs(300);
const USAGE_FAILURE_TTL: Duration = Duration::from_secs(30);
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

pub const AMBIENT_ACCOUNT_KEY: &str = "";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityAccountInfo {
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub teams_tier: Option<String>,
    pub usage: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn non_empty_trimmed(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn resolve_user_plan_name(user: &Value) -> Option<String> {
    non_empty_trimmed(user.pointer("/userTier/name"))
        .or_else(|| non_empty_trimmed(user.pointer("/planStatus/planInfo/planName")))
}

fn to_limit_bucket(
    remaining_fraction: Option<f64>,
    reset_time: Option<&str>,
    window_hours: u64,
) -> Option<Value> {
    let rem = remaining_fraction.filter(|v| v.is_finite())?;
    let utilization = (1.0 - rem).clamp(0.0, 1.0);
    let resets_at = reset_time.unwrap_or("");
    let resets_in_minutes = if resets_at.is_empty() {
        None
    } else {
        resets_at.parse::<jiff::Timestamp>().ok().map(|t| {
            let diff_ms = t.as_millisecond() - jiff::Timestamp::now().as_millisecond();
            ((diff_ms as f64 / 60_000.0).round().max(0.0)) as i64
        })
    };
    let resets_in_hours =
        resets_in_minutes.map(|m| ((m as f64 / 60.0) * 10.0).round() / 10.0);
    Some(json!({
        "utilization": utilization,
        "resetsAt": resets_at,
        "resetsInMinutes": resets_in_minutes,
        "resetsInHours": resets_in_hours,
        "windowHours": window_hours,
    }))
}

pub fn parse_antigravity_usage(quota_raw: Option<&Value>, status_raw: Option<&Value>) -> Value {
    let mut out = serde_json::Map::new();
    let groups = quota_raw
        .and_then(|q| q.pointer("/response/groups"))
        .and_then(Value::as_array);
    let mut scoped = Vec::new();

    if let Some(groups) = groups {
        for (idx, group) in groups.iter().enumerate() {
            let display_name = group
                .get("displayName")
                .and_then(Value::as_str)
                .unwrap_or("");
            let is_gemini = display_name.to_lowercase().contains("gemini") || idx == 0;
            for b in group
                .get("buckets")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let is_weekly = b.get("window").and_then(Value::as_str) == Some("weekly")
                    || b.get("bucketId")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.contains("weekly"));
                let reset_str = b.get("resetTime").and_then(Value::as_str);
                let Some(mut bucket) = to_limit_bucket(
                    b.get("remainingFraction").and_then(Value::as_f64),
                    reset_str,
                    if is_weekly { 168 } else { 5 },
                ) else {
                    continue;
                };
                let util = bucket["utilization"].clone();
                let resets_at = bucket["resetsAt"].as_str().unwrap_or("").to_owned();
                if is_gemini {
                    if is_weekly {
                        out.insert("sevenDay".into(), util);
                        if !resets_at.is_empty() {
                            out.insert("sevenDayResetsAt".into(), json!(resets_at));
                        }
                        out.insert("weekly".into(), bucket);
                    } else {
                        out.insert("fiveHour".into(), util);
                        if !resets_at.is_empty() {
                            out.insert("fiveHourResetsAt".into(), json!(resets_at));
                        }
                        out.insert("session".into(), bucket);
                    }
                } else {
                    let group_label = if display_name.is_empty() {
                        "Other Models"
                    } else {
                        display_name
                    };
                    let win_label = if is_weekly { "Weekly" } else { "5-Hour" };
                    bucket["label"] = json!(format!("{group_label} · {win_label}"));
                    scoped.push(bucket);
                }
            }
        }
    }

    if !scoped.is_empty() {
        out.insert("weeklyScoped".into(), Value::Array(scoped));
    }

    if let Some(user) = status_raw.and_then(|s| s.get("userStatus")).filter(|v| v.is_object()) {
        let name = non_empty_trimmed(user.get("name"))
            .or_else(|| non_empty_trimmed(user.get("email")));
        let plan = resolve_user_plan_name(user);
        if let Some(n) = name {
            let label = match &plan {
                Some(p) => format!("{n} · {p}"),
                None => n,
            };
            out.insert("activeAccountLabel".into(), json!(label));
        } else if let Some(p) = plan {
            out.insert("activeAccountLabel".into(), json!(format!("Antigravity {p}")));
        }
        if let Some(email) = user.get("email").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            out.insert("activeAccountId".into(), json!(email));
        }
    }

    Value::Object(out)
}

pub fn agy_usage_to_quota(raw: &Value) -> Option<Value> {
    if raw.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        return None;
    }
    let groups = raw.pointer("/command/data/groups").and_then(Value::as_array)?;
    if groups.is_empty() {
        return None;
    }
    let mapped: Vec<Value> = groups
        .iter()
        .map(|g| {
            let buckets: Vec<Value> = g
                .get("buckets")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|b| {
                    json!({
                        "bucketId": b.get("id").cloned().unwrap_or(Value::Null),
                        "window": b.get("window").cloned().unwrap_or(Value::Null),
                        "remainingFraction": b.get("remaining_fraction").cloned().unwrap_or(Value::Null),
                        "resetTime": b.get("reset_time").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect();
            json!({
                "displayName": g.get("name").cloned().unwrap_or(Value::Null),
                "buckets": buckets,
            })
        })
        .collect();
    Some(json!({ "response": { "groups": mapped } }))
}

pub async fn fetch_usage_via_agy(home: Option<&Path>, account_home: bool) -> Result<Value, String> {
    let mut cmd =
        agy_command(home, account_home).ok_or_else(|| "agy is not installed".to_string())?;
    cmd.args(["-p", "/usage", "--output-format", "json"])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = tokio::time::timeout(Duration::from_secs(AGY_USAGE_TIMEOUT_SECS), cmd.output())
        .await
        .map_err(|_| "agy /usage timed out".to_string())?
        .map_err(|e| format!("failed to run agy /usage: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let parsed = serde_json::from_str::<Value>(&stdout).ok();
    let quota = parsed.as_ref().and_then(agy_usage_to_quota);
    let Some(quota) = quota else {
        let raw_why = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        let why = raw_why
            .lines()
            .last()
            .map(|l| l.chars().take(200).collect::<String>())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("exit {:?}", output.status.code()));
        return Err(format!("agy /usage returned no quota: {why}"));
    };
    Ok(parse_antigravity_usage(Some(&quota), None))
}

pub async fn fetch_usage_live(custom_home: Option<&Path>) -> Result<Value, String> {
    let conn = ensure_language_server_connection(custom_home, DEFAULT_DAEMON_IDLE_TTL_MS)
        .await
        .ok_or_else(|| "Antigravity Language Server connection not available".to_string())?;
    let (quota_res, status_res) = tokio::join!(
        call_ls_rpc(&conn, "RetrieveUserQuotaSummary", LS_RPC_TIMEOUT_MS),
        call_ls_rpc(&conn, "GetUserStatus", LS_RPC_TIMEOUT_MS),
    );
    let quota_raw = quota_res?;
    let status_raw = status_res.ok().flatten();
    let has_groups = quota_raw
        .as_ref()
        .and_then(|q| q.pointer("/response/groups"))
        .and_then(Value::as_array)
        .is_some_and(|g| !g.is_empty());
    if !has_groups {
        return Err("Antigravity RetrieveUserQuotaSummary returned no quota groups".into());
    }
    Ok(parse_antigravity_usage(quota_raw.as_ref(), status_raw.as_ref()))
}

pub async fn fetch_account_status(custom_home: Option<&Path>) -> AntigravityAccountInfo {
    let Some(conn) = ensure_language_server_connection(custom_home, DEFAULT_DAEMON_IDLE_TTL_MS).await else {
        return AntigravityAccountInfo {
            connected: false,
            name: None,
            email: None,
            plan_name: None,
            teams_tier: None,
            usage: json!({}),
            error: Some(
                "Antigravity Language Server is not running. Start Antigravity Desktop or sign in via agy.".into(),
            ),
        };
    };
    let (quota_res, status_res) = tokio::join!(
        call_ls_rpc(&conn, "RetrieveUserQuotaSummary", LS_RPC_TIMEOUT_MS),
        call_ls_rpc(&conn, "GetUserStatus", LS_RPC_TIMEOUT_MS),
    );
    let quota_raw = quota_res.ok().flatten();
    let status_raw = status_res.ok().flatten();
    let user = status_raw
        .as_ref()
        .and_then(|s| s.get("userStatus"))
        .filter(|v| v.is_object());
    let has_quota = quota_raw
        .as_ref()
        .and_then(|q| q.pointer("/response/groups"))
        .and_then(Value::as_array)
        .is_some_and(|g| !g.is_empty());
    if user.is_none() && !has_quota {
        return AntigravityAccountInfo {
            connected: false,
            name: None,
            email: None,
            plan_name: None,
            teams_tier: None,
            usage: json!({}),
            error: Some("Unable to read account status from Antigravity Language Server.".into()),
        };
    }
    let usage = parse_antigravity_usage(quota_raw.as_ref(), status_raw.as_ref());
    AntigravityAccountInfo {
        connected: true,
        name: user.and_then(|u| non_empty_trimmed(u.get("name"))),
        email: user.and_then(|u| non_empty_trimmed(u.get("email"))),
        plan_name: user.and_then(resolve_user_plan_name),
        teams_tier: user.and_then(|u| {
            non_empty_trimmed(u.pointer("/userTier/id"))
                .or_else(|| non_empty_trimmed(u.pointer("/planStatus/planInfo/teamsTier")))
        }),
        usage,
        error: None,
    }
}

async fn via_agy_or(
    ls_error: &str,
    home: Option<&Path>,
    account_home: bool,
) -> Result<Value, String> {
    fetch_usage_via_agy(home, account_home)
        .await
        .map_err(|e| format!("{ls_error} {e}."))
}

// ── In-memory usage cache (mirroring usage-memory-cache.ts + usage-registry.ts) ──

#[derive(Clone)]
struct CacheEntry {
    usage: Option<Value>,
    expiry: Instant,
    failed: bool,
}

type CacheKey = (PathBuf, String);
static USAGE_CACHE: LazyLock<Mutex<HashMap<CacheKey, CacheEntry>>> =
    LazyLock::new(Default::default);
static LAST_STORED: LazyLock<Mutex<HashMap<CacheKey, Value>>> = LazyLock::new(Default::default);

pub fn get_cached_usage(ppm_home: &Path, account_id: &str) -> Option<Value> {
    let key = (ppm_home.to_path_buf(), account_id.to_owned());
    let now = Instant::now();
    if let Some(hit) = USAGE_CACHE.lock().unwrap().get(&key) {
        if now < hit.expiry && !hit.failed {
            return hit.usage.clone();
        }
    }
    if let Some(stored) = LAST_STORED.lock().unwrap().get(&key).cloned() {
        USAGE_CACHE.lock().unwrap().insert(
            key,
            CacheEntry {
                usage: Some(stored.clone()),
                expiry: now + USAGE_CACHE_TTL,
                failed: false,
            },
        );
        return Some(stored);
    }
    None
}

pub fn is_recently_failed(ppm_home: &Path, account_id: &str) -> bool {
    let key = (ppm_home.to_path_buf(), account_id.to_owned());
    let now = Instant::now();
    USAGE_CACHE
        .lock()
        .unwrap()
        .get(&key)
        .is_some_and(|hit| hit.failed && now < hit.expiry)
}

pub fn invalidate_usage(ppm_home: &Path, account_id: Option<&str>) {
    let mut cache = USAGE_CACHE.lock().unwrap();
    let mut stored = LAST_STORED.lock().unwrap();
    match account_id {
        Some(id) => {
            let key = (ppm_home.to_path_buf(), id.to_owned());
            cache.remove(&key);
            stored.remove(&key);
        }
        None => {
            cache.retain(|(h, _), _| h != ppm_home);
            stored.retain(|(h, _), _| h != ppm_home);
        }
    }
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

async fn fetch_source(s: &Server, account_id: &str) -> Result<Value, String> {
    if account_id == AMBIENT_ACCOUNT_KEY {
        return match fetch_usage_live(None).await {
            Ok(usage) => Ok(usage),
            Err(ls_err) => {
                let mut usage = via_agy_or(&ls_err, None, false).await?;
                usage["lastFetchedAt"] = json!(now_iso());
                Ok(usage)
            }
        };
    }

    let id_owned = account_id.to_owned();
    let account = api::db(s.clone(), move |db| super::get_account(db, &id_owned))
        .await
        .map_err(|e| e.1)?
        .ok_or_else(|| format!("Antigravity account {account_id} no longer exists"))?;

    let home_str = account["home"].as_str().unwrap_or("").to_owned();
    if !home_str.is_empty()
        && !Path::new(&home_str)
            .join(".gemini/jetski-standalone-oauth-token")
            .is_file()
    {
        super::mark_auth_failed(&s.home, account_id, "OAuth token file missing");
        return Err("Antigravity account is signed out".into());
    }

    let home_opt = (!home_str.is_empty()).then(|| PathBuf::from(&home_str));
    let mut status = fetch_account_status(home_opt.as_deref()).await;
    if !status.connected {
        let ls_err = status
            .error
            .as_deref()
            .unwrap_or("Unable to fetch Antigravity account quota");
        status.usage = via_agy_or(ls_err, home_opt.as_deref(), !home_str.is_empty()).await?;
    }

    super::clear_auth_failure(&s.home, account_id);

    let email_update = status.email.clone();
    let plan_update = status.plan_name.clone();
    let updated = if email_update.is_some() || plan_update.is_some() {
        let id_up = account_id.to_owned();
        api::db(s.clone(), move |db| {
            super::update_account_meta(
                db,
                &id_up,
                None,
                email_update.as_deref(),
                plan_update.as_deref(),
            )?;
            super::get_account(db, &id_up)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or(account)
    } else {
        account
    };

    let mut out = status.usage;
    if !out.is_object() {
        out = json!({});
    }
    out["lastFetchedAt"] = json!(now_iso());
    out["activeAccountId"] = updated["id"].clone();
    out["activeAccountLabel"] = json!(super::format_label(&updated));
    Ok(out)
}

pub async fn refresh_usage(s: &Server, account_id: &str) -> Value {
    let key = (s.home.to_path_buf(), account_id.to_owned());
    let fetched = tokio::time::timeout(FETCH_TIMEOUT, fetch_source(s, account_id)).await;
    let now = Instant::now();
    match fetched {
        Ok(Ok(usage)) => {
            USAGE_CACHE.lock().unwrap().insert(
                key.clone(),
                CacheEntry {
                    usage: Some(usage.clone()),
                    expiry: now + USAGE_CACHE_TTL,
                    failed: false,
                },
            );
            let has_bucket = usage.get("session").is_some()
                || usage.get("weekly").is_some()
                || usage
                    .get("weeklyScoped")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty());
            if has_bucket {
                LAST_STORED.lock().unwrap().insert(key, usage.clone());
            }
            usage
        }
        _ => {
            USAGE_CACHE.lock().unwrap().insert(
                key.clone(),
                CacheEntry {
                    usage: None,
                    expiry: now + USAGE_FAILURE_TTL,
                    failed: true,
                },
            );
            LAST_STORED
                .lock()
                .unwrap()
                .get(&key)
                .cloned()
                .unwrap_or_else(|| json!({}))
        }
    }
}

pub async fn get_or_fetch_usage(s: &Server, account_id: &str) -> Value {
    if let Some(known) = get_cached_usage(&s.home, account_id) {
        if known.as_object().is_some_and(|m| !m.is_empty()) {
            return known;
        }
    }
    if is_recently_failed(&s.home, account_id) {
        return LAST_STORED
            .lock()
            .unwrap()
            .get(&(s.home.to_path_buf(), account_id.to_owned()))
            .cloned()
            .unwrap_or_else(|| json!({}));
    }
    refresh_usage(s, account_id).await
}
