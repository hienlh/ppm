use super::connection::{
    agy_command, call_ls_rpc, ensure_language_server_connection, DEFAULT_DAEMON_IDLE_TTL_MS,
};
use crate::{api, Server};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        LazyLock, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::broadcast;

const AGY_USAGE_TIMEOUT_SECS: u64 = 15;
const LS_RPC_TIMEOUT_MS: u64 = 4_000;
const USAGE_CACHE_TTL: Duration = Duration::from_secs(300);
const USAGE_FAILURE_TTL: Duration = Duration::from_secs(30);
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
const PROVIDER_ID: &str = "antigravity";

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

    if let Some(user) = status_raw
        .and_then(|s| s.get("userStatus"))
        .filter(|v| v.is_object())
    {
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
        if let Some(email) = user
            .get("email")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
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
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to run agy /usage: {e}"))?;
    #[cfg(windows)]
    let mut cli_tree = crate::win_proc_tree::CliProcessTree::attach(child.id());
    let output = tokio::time::timeout(
        Duration::from_secs(AGY_USAGE_TIMEOUT_SECS),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| "agy /usage timed out".to_string())?
    .map_err(|e| format!("failed to run agy /usage: {e}"))?;
    #[cfg(windows)]
    {
        let leftovers = cli_tree.snapshot_leftovers();
        cli_tree.finish_and_reap("agy-usage", leftovers);
    }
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
    let Some(conn) =
        ensure_language_server_connection(custom_home, DEFAULT_DAEMON_IDLE_TTL_MS).await
    else {
        return AntigravityAccountInfo {
            connected: false,
            name: None,
            email: None,
            plan_name: None,
            teams_tier: None,
            usage: json!({}),
            error: Some(
                "Antigravity Language Server is not running. Start Antigravity Desktop or sign in via agy."
                    .into(),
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

// ── Durable SQLite limit snapshots (mirroring usage-snapshot-store.ts + usage-extra.ts) ──

struct SnapshotRow {
    id: i64,
    five_hour_util: Option<f64>,
    five_hour_resets_at: Option<String>,
    weekly_util: Option<f64>,
    weekly_resets_at: Option<String>,
    weekly_opus_util: Option<f64>,
    weekly_opus_resets_at: Option<String>,
    weekly_sonnet_util: Option<f64>,
    weekly_sonnet_resets_at: Option<String>,
    extra_json: Option<String>,
    recorded_at: String,
}

pub(crate) fn ensure_snapshots_table(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS claude_limit_snapshots (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            provider TEXT NOT NULL DEFAULT 'claude',
            account_id TEXT,
            five_hour_util REAL,
            five_hour_resets_at TEXT,
            weekly_util REAL,
            weekly_resets_at TEXT,
            weekly_opus_util REAL,
            weekly_opus_resets_at TEXT,
            weekly_sonnet_util REAL,
            weekly_sonnet_resets_at TEXT,
            extra_json TEXT,
            recorded_at TEXT DEFAULT (datetime('now'))
        );
        CREATE INDEX IF NOT EXISTS idx_limit_snapshots_recorded ON claude_limit_snapshots(recorded_at);
        CREATE INDEX IF NOT EXISTS idx_limit_snapshots_account ON claude_limit_snapshots(account_id);",
    )
}

fn query_latest_snapshot(
    db: &Connection,
    account_id: Option<&str>,
) -> rusqlite::Result<Option<SnapshotRow>> {
    ensure_snapshots_table(db)?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<SnapshotRow> {
        Ok(SnapshotRow {
            id: r.get(0)?,
            five_hour_util: r.get(1)?,
            five_hour_resets_at: r.get(2)?,
            weekly_util: r.get(3)?,
            weekly_resets_at: r.get(4)?,
            weekly_opus_util: r.get(5)?,
            weekly_opus_resets_at: r.get(6)?,
            weekly_sonnet_util: r.get(7)?,
            weekly_sonnet_resets_at: r.get(8)?,
            extra_json: r.get(9)?,
            recorded_at: r.get(10)?,
        })
    };
    match account_id {
        Some(id) => db
            .query_row(
                "SELECT id, five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at,
                        weekly_opus_util, weekly_opus_resets_at, weekly_sonnet_util, weekly_sonnet_resets_at,
                        extra_json, recorded_at
                 FROM claude_limit_snapshots
                 WHERE account_id = ?1 AND provider = ?2
                 ORDER BY recorded_at DESC, id DESC LIMIT 1",
                rusqlite::params![id, PROVIDER_ID],
                map_row,
            )
            .optional(),
        None => db
            .query_row(
                "SELECT id, five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at,
                        weekly_opus_util, weekly_opus_resets_at, weekly_sonnet_util, weekly_sonnet_resets_at,
                        extra_json, recorded_at
                 FROM claude_limit_snapshots
                 WHERE provider = ?1
                 ORDER BY recorded_at DESC, id DESC LIMIT 1",
                [PROVIDER_ID],
                map_row,
            )
            .optional(),
    }
}

fn recompute_stored_bucket(util: f64, resets_at: &str, window_hours: u64) -> Value {
    let diff_ms = if resets_at.is_empty() {
        0
    } else {
        resets_at
            .parse::<jiff::Timestamp>()
            .ok()
            .map(|t| t.as_millisecond() - jiff::Timestamp::now().as_millisecond())
            .unwrap_or(0)
    };
    let total_mins = if diff_ms > 0 {
        (diff_ms as f64 / 60_000.0).ceil() as i64
    } else {
        0
    };
    let resets_in_minutes = (window_hours <= 5).then_some(total_mins);
    let resets_in_hours =
        (window_hours > 5).then_some(((total_mins as f64 / 60.0) * 100.0).round() / 100.0);
    json!({
        "utilization": util,
        "resetsAt": resets_at,
        "resetsInMinutes": resets_in_minutes,
        "resetsInHours": resets_in_hours,
        "windowHours": window_hours,
    })
}

fn serialize_usage_extra(usage: &Value) -> Option<String> {
    let mut extra = serde_json::Map::new();
    if let Some(arr) = usage
        .get("weeklyScoped")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        let scoped: Vec<Value> = arr
            .iter()
            .filter_map(|b| {
                Some(json!({
                    "label": b.get("label")?.as_str()?,
                    "utilization": b.get("utilization")?.as_f64()?,
                    "resetsAt": b.get("resetsAt").and_then(Value::as_str).unwrap_or(""),
                }))
            })
            .collect();
        if !scoped.is_empty() {
            extra.insert("scoped".into(), Value::Array(scoped));
        }
    }
    if let Some(id) = usage
        .get("activeAccountId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        extra.insert("activeAccountId".into(), json!(id));
    }
    if let Some(label) = usage
        .get("activeAccountLabel")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        extra.insert("activeAccountLabel".into(), json!(label));
    }
    if extra.is_empty() {
        None
    } else {
        Some(Value::Object(extra).to_string())
    }
}

fn extra_signature(raw: Option<&str>) -> String {
    let Some(extra) = raw.and_then(|s| serde_json::from_str::<Value>(s).ok()) else {
        return "|".into();
    };
    let mut scoped: Vec<String> = extra
        .get("scoped")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|b| {
            let label = b.get("label")?.as_str()?;
            let util = b.get("utilization")?.as_f64()?;
            Some(format!("{label}:{util:.3}"))
        })
        .collect();
    scoped.sort();
    let id = extra.get("activeAccountId").and_then(Value::as_str).unwrap_or("");
    let label = extra
        .get("activeAccountLabel")
        .and_then(Value::as_str)
        .unwrap_or("");
    let acct = if !id.is_empty() || !label.is_empty() {
        format!("|{id}:{label}")
    } else {
        String::new()
    };
    format!("{}|{acct}", scoped.join(","))
}

fn snapshot_to_usage(row: &SnapshotRow) -> Value {
    let iso = if row.recorded_at.ends_with('Z') {
        row.recorded_at.clone()
    } else {
        format!("{}Z", row.recorded_at.replace(' ', "T"))
    };
    let mut out = serde_json::Map::new();
    out.insert("lastFetchedAt".into(), json!(iso));
    if let Some(u) = row.five_hour_util {
        let resets = row.five_hour_resets_at.as_deref().unwrap_or("");
        out.insert("session".into(), recompute_stored_bucket(u, resets, 5));
        out.insert("fiveHour".into(), json!(u));
        if !resets.is_empty() {
            out.insert("fiveHourResetsAt".into(), json!(resets));
        }
    }
    if let Some(u) = row.weekly_util {
        let resets = row.weekly_resets_at.as_deref().unwrap_or("");
        out.insert("weekly".into(), recompute_stored_bucket(u, resets, 168));
        out.insert("sevenDay".into(), json!(u));
        if !resets.is_empty() {
            out.insert("sevenDayResetsAt".into(), json!(resets));
        }
    }
    if let Some(u) = row.weekly_opus_util {
        let resets = row.weekly_opus_resets_at.as_deref().unwrap_or("");
        out.insert("weeklyOpus".into(), recompute_stored_bucket(u, resets, 168));
    }
    if let Some(u) = row.weekly_sonnet_util {
        let resets = row.weekly_sonnet_resets_at.as_deref().unwrap_or("");
        out.insert(
            "weeklySonnet".into(),
            recompute_stored_bucket(u, resets, 168),
        );
    }
    if let Some(extra) = row
        .extra_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
    {
        if let Some(arr) = extra
            .get("scoped")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            let buckets: Vec<Value> = arr
                .iter()
                .filter_map(|b| {
                    let label = b.get("label")?.as_str()?;
                    let util = b.get("utilization")?.as_f64()?;
                    let resets = b.get("resetsAt").and_then(Value::as_str).unwrap_or("");
                    let mut bucket = recompute_stored_bucket(util, resets, 168);
                    bucket["label"] = json!(label);
                    Some(bucket)
                })
                .collect();
            if !buckets.is_empty() {
                out.insert("weeklyScoped".into(), Value::Array(buckets));
            }
        }
        if let Some(id) = extra
            .get("activeAccountId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert("activeAccountId".into(), json!(id));
        }
        if let Some(label) = extra
            .get("activeAccountLabel")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert("activeAccountLabel".into(), json!(label));
        }
    }
    Value::Object(out)
}

fn has_snapshot_changed(usage: &Value, last: Option<&SnapshotRow>, extra_json: Option<&str>) -> bool {
    let Some(last) = last else {
        return true;
    };
    let moved = |fresh: Option<f64>, stored: Option<f64>| {
        fresh.is_some_and(|f| stored.map_or(true, |s| (f - s).abs() > 0.001))
    };
    if moved(usage.pointer("/session/utilization").and_then(Value::as_f64), last.five_hour_util) {
        return true;
    }
    if moved(usage.pointer("/weekly/utilization").and_then(Value::as_f64), last.weekly_util) {
        return true;
    }
    if moved(
        usage.pointer("/weeklyOpus/utilization").and_then(Value::as_f64),
        last.weekly_opus_util,
    ) {
        return true;
    }
    if moved(
        usage.pointer("/weeklySonnet/utilization").and_then(Value::as_f64),
        last.weekly_sonnet_util,
    ) {
        return true;
    }
    if let Some(r) = usage
        .pointer("/session/resetsAt")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if r != last.five_hour_resets_at.as_deref().unwrap_or("") {
            return true;
        }
    }
    if let Some(r) = usage
        .pointer("/weekly/resetsAt")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if r != last.weekly_resets_at.as_deref().unwrap_or("") {
            return true;
        }
    }
    extra_signature(extra_json) != extra_signature(last.extra_json.as_deref())
}

fn write_stored_usage_db(db: &Connection, account_id: &str, usage: &Value) -> rusqlite::Result<()> {
    let has_any_bucket = usage.get("session").is_some_and(|v| !v.is_null())
        || usage.get("weekly").is_some_and(|v| !v.is_null())
        || usage.get("weeklyOpus").is_some_and(|v| !v.is_null())
        || usage.get("weeklySonnet").is_some_and(|v| !v.is_null())
        || usage
            .get("weeklyScoped")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
    if !has_any_bucket {
        return Ok(());
    }
    let id_opt = (!account_id.is_empty()).then_some(account_id);
    let last = query_latest_snapshot(db, id_opt)?;
    let extra_json = serialize_usage_extra(usage);
    if !has_snapshot_changed(usage, last.as_ref(), extra_json.as_deref()) {
        if let Some(row) = last.filter(|_| id_opt.is_some()) {
            db.execute(
                "UPDATE claude_limit_snapshots SET recorded_at = datetime('now') WHERE id = ?1",
                [row.id],
            )?;
        }
        return Ok(());
    }
    db.execute(
        "INSERT INTO claude_limit_snapshots
         (provider, account_id, five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at,
          weekly_opus_util, weekly_opus_resets_at, weekly_sonnet_util, weekly_sonnet_resets_at, extra_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        rusqlite::params![
            PROVIDER_ID,
            id_opt,
            usage.pointer("/session/utilization").and_then(Value::as_f64),
            usage.pointer("/session/resetsAt").and_then(Value::as_str),
            usage.pointer("/weekly/utilization").and_then(Value::as_f64),
            usage.pointer("/weekly/resetsAt").and_then(Value::as_str),
            usage.pointer("/weeklyOpus/utilization").and_then(Value::as_f64),
            usage.pointer("/weeklyOpus/resetsAt").and_then(Value::as_str),
            usage.pointer("/weeklySonnet/utilization").and_then(Value::as_f64),
            usage.pointer("/weeklySonnet/resetsAt").and_then(Value::as_str),
            extra_json,
        ],
    )?;
    let _ = db.execute(
        "DELETE FROM claude_limit_snapshots WHERE recorded_at < datetime('now', '-90 days')",
        [],
    );
    Ok(())
}

async fn read_stored_usage(s: &Server, account_id: &str) -> Option<Value> {
    let id_opt = (!account_id.is_empty()).then(|| account_id.to_owned());
    api::db(s.clone(), move |db| {
        Ok(query_latest_snapshot(db, id_opt.as_deref())?.map(|r| snapshot_to_usage(&r)))
    })
    .await
    .ok()
    .flatten()
}

// ── In-memory usage cache + per-account in-flight coalescing (single lock at a time) ──

#[derive(Clone)]
struct CacheEntry {
    usage: Option<Value>,
    expiry: Instant,
    failed: bool,
}

type CacheKey = (PathBuf, String);
static USAGE_CACHE: LazyLock<Mutex<HashMap<CacheKey, CacheEntry>>> =
    LazyLock::new(Default::default);
static INFLIGHT: LazyLock<Mutex<HashMap<CacheKey, (u64, broadcast::Sender<Value>)>>> =
    LazyLock::new(Default::default);
static INFLIGHT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn get_memory_cached(ppm_home: &Path, account_id: &str) -> Option<Value> {
    let key = (ppm_home.to_path_buf(), account_id.to_owned());
    let now = Instant::now();
    let cache = USAGE_CACHE.lock().unwrap();
    cache
        .get(&key)
        .filter(|hit| now < hit.expiry && !hit.failed)
        .and_then(|hit| hit.usage.clone())
}

fn set_memory_cached(ppm_home: &Path, account_id: &str, usage: Value) {
    let key = (ppm_home.to_path_buf(), account_id.to_owned());
    USAGE_CACHE.lock().unwrap().insert(
        key,
        CacheEntry {
            usage: Some(usage),
            expiry: Instant::now() + USAGE_CACHE_TTL,
            failed: false,
        },
    );
}

fn set_memory_failed(ppm_home: &Path, account_id: &str) {
    let key = (ppm_home.to_path_buf(), account_id.to_owned());
    USAGE_CACHE.lock().unwrap().insert(
        key,
        CacheEntry {
            usage: None,
            expiry: Instant::now() + USAGE_FAILURE_TTL,
            failed: true,
        },
    );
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
    match account_id {
        Some(id) => {
            cache.remove(&(ppm_home.to_path_buf(), id.to_owned()));
        }
        None => {
            cache.retain(|(h, _), _| h != ppm_home);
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

struct InflightGuard {
    key: CacheKey,
    token: u64,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        let mut map = INFLIGHT.lock().unwrap();
        if map.get(&self.key).is_some_and(|(t, _)| *t == self.token) {
            map.remove(&self.key);
        }
    }
}

pub async fn refresh_usage(s: &Server, account_id: &str) -> Value {
    let key = (s.home.to_path_buf(), account_id.to_owned());
    let slot = {
        let mut map = INFLIGHT.lock().unwrap();
        if let Some((_, existing)) = map.get(&key) {
            Err(existing.subscribe())
        } else {
            let (tx, _rx) = broadcast::channel(1);
            let token = INFLIGHT_TOKEN.fetch_add(1, Ordering::Relaxed);
            map.insert(key.clone(), (token, tx.clone()));
            Ok((token, tx))
        }
    };
    let (token, tx) = match slot {
        Ok(lead) => lead,
        Err(mut rx) => return rx.recv().await.unwrap_or_else(|_| json!({})),
    };
    let guard = InflightGuard {
        key: key.clone(),
        token,
    };

    let fetched = tokio::time::timeout(FETCH_TIMEOUT, fetch_source(s, account_id)).await;
    let result = match fetched {
        Ok(Ok(usage)) => {
            set_memory_cached(&s.home, account_id, usage.clone());
            let acct_owned = account_id.to_owned();
            let usage_db = usage.clone();
            let _ = api::db(s.clone(), move |db| {
                write_stored_usage_db(db, &acct_owned, &usage_db)?;
                Ok(())
            })
            .await;
            usage
        }
        _ => {
            set_memory_failed(&s.home, account_id);
            read_stored_usage(s, account_id)
                .await
                .unwrap_or_else(|| json!({}))
        }
    };

    // Remove from INFLIGHT before broadcasting so late callers start a fresh fetch instead of waiting on a closed channel.
    drop(guard);
    let _ = tx.send(result.clone());
    result
}

pub async fn get_or_fetch_usage(s: &Server, account_id: &str) -> Value {
    if let Some(known) = get_memory_cached(&s.home, account_id) {
        if known.as_object().is_some_and(|m| !m.is_empty()) {
            return known;
        }
    }
    if let Some(stored) = read_stored_usage(s, account_id).await {
        if stored.as_object().is_some_and(|m| !m.is_empty()) {
            set_memory_cached(&s.home, account_id, stored.clone());
            return stored;
        }
    }
    if is_recently_failed(&s.home, account_id) {
        return json!({});
    }
    refresh_usage(s, account_id).await
}
