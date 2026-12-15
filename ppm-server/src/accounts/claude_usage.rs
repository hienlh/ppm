use super::{oauth, store};
use crate::{api, notifications::http, Server};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;

async fn access(s: Server, id: String) -> Result<(Value, Value), api::Failure> {
    let home = s.home.clone();
    api::db(s, move |db| {
        Ok((
            store::account(db, "claude", &id)?
                .ok_or_else(|| api::Failure(StatusCode::NOT_FOUND, "Account not found".into()))?,
            store::tokens(db, &home, "claude", &id)?.unwrap_or_default(),
        ))
    })
    .await
}
pub(super) async fn inference(token: &str) -> bool {
    inference_at(ANTHROPIC, token).await
}
/// Whether the token can call the model (TS `canRunInference`): `count_tokens` authenticates as a message does and
/// costs no quota.
pub(super) async fn inference_at(base: &str, token: &str) -> bool {
    let bearer = format!("Bearer {token}");
    let body =
        json!({"model":"claude-haiku-4-5","messages":[{"role":"user","content":"hi"}]}).to_string();
    http::send(
        "POST",
        &format!("{base}/v1/messages/count_tokens"),
        &[
            ("Authorization", &bearer),
            ("Content-Type", "application/json"),
            ("anthropic-version", "2023-06-01"),
            ("anthropic-beta", "oauth-2025-04-20"),
        ],
        Some(http::Body::Text(&body)),
        10,
        false,
    )
    .await
    .is_ok_and(|r| matches!(r.status, 200 | 429))
}
async fn test(token: &str) -> Value {
    match oauth::profile(token).await {
        Ok(r) => {
            let msg = String::from_utf8_lossy(&r.body);
            let status = match r.status {
                200 => "valid",
                429 => "valid_rate_limited",
                403 if msg.to_lowercase().contains("scope requirement")
                    && inference(token).await =>
                {
                    "valid_inference_only"
                }
                _ => {
                    return json!({"status":"invalid","code":r.status,"error":msg.chars().take(300).collect::<String>()})
                }
            };
            json!({"status":status,"code":r.status})
        }
        Err(e) => json!({"status":"error","error":e}),
    }
}
pub(super) async fn test_raw(crate::body::Body(body, _): crate::body::Body<Value, crate::body::Uncaught500>) -> api::Reply {
    let token = body["token"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| api::bad("token required"))?;
    Ok(api::ok(test(token).await))
}
pub(super) async fn test_saved(
    State(s): State<Server>,
    Path(id): Path<String>,
    raw: Bytes,
) -> api::Reply {
    let input: Value = serde_json::from_slice(&raw).unwrap_or_default();
    let (_, tokens) = access(s.clone(), id.clone()).await?;
    let mut result =
        json!({"accessToken":test(tokens["accessToken"].as_str().unwrap_or_default()).await});
    if input["testRefresh"] == true {
        result["refreshToken"] = if tokens["refreshToken"].as_str().is_none_or(str::is_empty) {
            json!({"status":"no_token","error":"No refresh token (temporary account)"})
        } else {
            match oauth::refresh(s.clone(), id.clone(), false).await {
                Err(e) => json!({"status":"invalid","error":e.1}),
                Ok(()) => {
                    let (a, _) = access(s, id).await?;
                    let mut r = json!({"status":"valid","code":200,"newRefreshToken":true});
                    if let Some(t) = a["expiresAt"].as_i64() {
                        r["expiresIn"] = json!(t - chrono::Utc::now().timestamp())
                    }
                    r
                }
            }
        };
    }
    Ok(api::ok(result))
}
pub(crate) fn latest(db: &Connection, id: &str) -> Result<Value, api::Failure> {
    let raw: Option<String> = db
        .query_row(
            "SELECT usage FROM managed_usage WHERE account_id=? ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .map(|v| serde_json::from_str(&v))
        .transpose()?
        .unwrap_or(json!({})))
}
fn epoch(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|t| t.timestamp_millis())
}
fn grants(raw: &Value) -> Option<Value> {
    let block = &raw["cedar_ember"];
    if block["eligible"] != true {
        return None;
    }
    let mut grants = Vec::new();
    for g in block["grants"].as_array()? {
        let Some(id) = g["id"].as_str().filter(|v| valid_id(v)) else {
            continue;
        };
        if g["paused"] == true
            || (g["usable_now"] != true && g["resets_left"].as_i64().unwrap_or(0) <= 0)
            || g["ends_at"]
                .as_str()
                .and_then(epoch)
                .is_some_and(|t| t <= chrono::Utc::now().timestamp_millis())
        {
            continue;
        }
        let clears = g["clears"].as_array().cloned().unwrap_or_default();
        let short = clears.iter().any(|v| v == "five_hour");
        let long = clears.iter().any(|v| v != "five_hour");
        let kind = if g["gives_back_weekly"] == true {
            "fable"
        } else {
            g["type"]
                .as_str()
                .filter(|v| matches!(*v, "session" | "weekly" | "full"))
                .unwrap_or(match (short, long) {
                    (true, false) => "session",
                    (false, true) => "weekly",
                    _ => "full",
                })
        };
        let mut grant = json!({"id":id,"label":g["label"].as_str().unwrap_or("Limit reset"),"kind":kind,"resetsLeft":g["resets_left"].as_u64().unwrap_or(0),"resetsTotal":g["resets_total"].as_u64().unwrap_or(0),"clears":clears,"givesBackWeekly":g["gives_back_weekly"]==true,"paused":false,"usableNow":g["usable_now"]==true,"useRequiresLimit":g["use_requires_limit"]!=false,"blocking":g["blocking"].as_array().cloned().unwrap_or_default(),"percentUsed":g.get("percent_used").filter(|v|v.is_object()).cloned().unwrap_or(json!({}))});
        for (src, dst) in [
            ("ends_at", "endsAt"),
            ("unavailable_reason", "unavailableReason"),
        ] {
            if let Some(v) = g[src].as_str() {
                grant[dst] = json!(v)
            }
        }
        grants.push(grant);
    }
    if grants.is_empty() {
        return None;
    }
    grants.sort_by_key(|v| v["endsAt"].as_str().and_then(epoch).unwrap_or(i64::MAX));
    let mut out = json!({"grants":grants,"atLimit":block["at_limit"]==true,"exhausted":block["exhausted"].as_array().cloned().unwrap_or_default()});
    for (k, target) in [
        ("cooldown_until", "cooldownUntil"),
        ("weekly_resets_at", "weeklyResetsAt"),
    ] {
        if let Some(v) = block[k].as_str() {
            out[target] = json!(v)
        }
    }
    Some(out)
}
/// The Claude Code version the two calls below go out as. It must equal `CLAUDE_CLI_VERSION` in
/// TS's `src/services/claude-cli-identity.ts`, which is the Claude Code the bundled Agent SDK
/// ships (`claudeCodeVersion`); `cli_version_follows_the_pinned_agent_sdk` checks the pin.
const CLAUDE_CLI_VERSION: &str = "2.1.322";
/// The headers Claude Code's own CLI sends, ported from TS's `src/services/claude-cli-identity.ts`
/// (commit fa6c93e58, 2026-11-13).
///
/// Why: Anthropic decides who is offered free limit resets by the asking app, not the account.
/// The same token read with PPM's own headers came back `eligible: false, ineligible_reason:
/// "surface"` with no grant listed; read with these, it listed every grant claude.ai shows
/// (measured 2026-11-13).
///
/// Going out as the CLI was the user's own decision, made on the TS version knowing it is not
/// PPM's usual rule. It covers exactly two calls and nothing else: the usage read
/// (`/api/oauth/usage?cedar_ember=1`, `usage_headers`) and the claim that spends a reset
/// (`reset_rate_limits`, `claim_headers`). Every other call to Anthropic keeps PPM's own headers,
/// and the chat subprocess keeps `CLAUDE_CODE_ENTRYPOINT=ppm`.
fn claude_cli_identity() -> [(&'static str, String); 2] {
    [
        (
            "User-Agent",
            format!("claude-cli/{CLAUDE_CLI_VERSION} (external, cli)"),
        ),
        ("x-app", "cli".into()),
    ]
}
fn header_refs<'a>(headers: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    headers.iter().map(|(k, v)| (*k, v.as_str())).collect()
}
/// The usage read with the account's free limit resets in it.
fn usage_headers(token: &str) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("Accept", "application/json".into()),
        ("Authorization", format!("Bearer {token}")),
        ("anthropic-beta", "oauth-2025-04-20".into()),
    ];
    headers.extend(claude_cli_identity());
    headers
}
/// `POST /api/organizations/:org/reset_rate_limits`, the claim that spends one reset.
fn claim_headers(token: &str) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("Accept", "application/json".into()),
        ("Content-Type", "application/json".into()),
        ("Authorization", format!("Bearer {token}")),
        ("anthropic-beta", "oauth-2025-04-20".into()),
    ];
    headers.extend(claude_cli_identity());
    headers
}
fn valid_id(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}
/// TS `MIN_COOLDOWN_MS`: a 429 keeps the usage API unasked for at least this long.
const MIN_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);
/// Usage-API cooldown deadlines keyed by PPM account id, never by credentials or labels.
fn cooldowns() -> std::sync::MutexGuard<'static, HashMap<String, std::time::Instant>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<HashMap<String, std::time::Instant>>> = std::sync::OnceLock::new();
    MAP.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}
/// TS `coolDown`: `retry-after` seconds (60 when absent), never under a minute. A value with no leading digits is
/// TS's `NaN`, which holds nothing back.
fn cool_down(account_id: &str, retry_after: &str, what: &str) -> String {
    let given = if retry_after.is_empty() { "60" } else { retry_after.trim_start() };
    let digits: String = given.chars().take_while(|c| c.is_ascii_digit()).collect();
    let Ok(seconds) = digits.parse::<u64>() else {
        return format!("{what} 429 — cooldown NaNs");
    };
    let wait = std::time::Duration::from_secs(seconds).max(MIN_COOLDOWN);
    if !account_id.is_empty() { cooldowns().insert(account_id.to_owned(), std::time::Instant::now() + wait); }
    format!("{what} 429 — cooldown {}s", wait.as_secs())
}
/// TS `shouldSkipClaudeAccount`'s last check: the token is still cooling down after a 429.
pub(crate) fn cooling_down(account_id: &str) -> Option<std::time::Duration> {
    let until = *cooldowns().get(account_id)?;
    until.checked_duration_since(std::time::Instant::now()).filter(|d| !d.is_zero())
}
/// Why an account's last usage read failed, by account id, until a read succeeds. Kept in memory only: the card shows
/// it in place of empty bars, and a restart reads again within one sweep.
fn read_errors() -> std::sync::MutexGuard<'static, HashMap<String, Value>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Value>>> = std::sync::OnceLock::new();
    MAP.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}
/// `{message, at}` of the account's last failed usage read, while no read has succeeded since.
pub(crate) fn read_error(id: &str) -> Option<Value> {
    read_errors().get(id).cloned()
}

pub(crate) async fn sample(s: Server, id: String) -> Result<Value, api::Failure> {
    sample_with_min_age(s, id, 0).await
}

async fn sample_with_min_age(s: Server, id: String, min_age_ms: i64) -> Result<Value, api::Failure> {
    // Serialize reads for one account, including import, the poller and manual refresh.
    static LOCKS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>> = std::sync::OnceLock::new();
    let lock = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()).entry(id.clone()).or_default().clone();
    let _guard = lock.lock().await;
    if let Some(left) = cooling_down(&id) {
        return Err(api::Failure(StatusCode::TOO_MANY_REQUESTS, format!("Usage refresh is rate-limited; retry in {} seconds", left.as_secs().max(1))));
    }

    let (a, t) = access(s.clone(), id.clone()).await?;
    if min_age_ms > 0 {
        let key=id.clone();
        let saved=api::db(s.clone(),move |db| latest(db,&key)).await?;
        if saved["lastFetchedAt"].as_str().and_then(epoch).is_some_and(|t| (0..min_age_ms).contains(&(chrono::Utc::now().timestamp_millis()-t))) {
            return Ok(saved);
        }
    }
    let token = t["accessToken"].as_str().unwrap_or_default();
    if !token.starts_with("sk-ant-oat") {
        return Ok(json!({}));
    }
    #[cfg(test)]
    let base = TEST_BASE.try_with(Clone::clone).unwrap_or_else(|_| ANTHROPIC.into());
    #[cfg(not(test))]
    let base = ANTHROPIC;
    let (usage, now) = match fetch_account_at(&base, token, &id).await {
        Ok(read) => read,
        Err(e) => {
            let deadline = cooldowns().get(&id).copied();
            if let Some(deadline) = deadline {
                let source = a.clone();
                let peers = api::db(s.clone(), move |db| Ok(store::all(db, "claude")?.into_iter()
                    .filter(|other| same_identity(&source, other)).filter_map(|other| other["id"].as_str().map(str::to_owned)).collect::<Vec<_>>())).await?;
                let mut holds = cooldowns();
                for peer in peers { holds.entry(peer).and_modify(|d| *d=(*d).max(deadline)).or_insert(deadline); }
            }
            // Every caller but the reset route drops this error, so it is said here: once in the log, and on the card.
            let label = a["label"].as_str().filter(|l| !l.trim().is_empty()).or(a["email"].as_str()).unwrap_or(&id);
            log_warn!("usage", "{label} ({id}): usage not read: {}", e.1);
            read_errors().insert(id.clone(), json!({"message": e.1, "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)}));
            return Err(e);
        }
    };
    read_errors().remove(&id);
    cooldowns().remove(&id); // TS `fetchClaudeAccountUsage`: cleared on success
    log_info!("usage", "account {id}: usage read");
    let result = usage.clone();
    api::db(s,move|db|{
        let mut stored=usage;
        stored["lastFetchedAt"]=json!(now.format("%Y-%m-%dT%H:%M:%SZ").to_string());
        db.execute("INSERT INTO managed_usage(account_id,usage) SELECT ?,? WHERE EXISTS (SELECT 1 FROM managed_accounts WHERE provider='claude' AND id=?)",rusqlite::params![id,stored.to_string(),id])?;Ok(())
    }).await?;
    Ok(result)
}

/// Where every usage read goes. Tests point the `_at` functions at a local fake instead.
const ANTHROPIC: &str = "https://api.anthropic.com";
/// TS `HEADER_PROBE_MODEL`: the cheapest model, since reading usage from a message's headers is a real request billed
/// to the account (about ten input tokens and one output token).
const HEADER_PROBE_MODEL: &str = "claude-haiku-4-5";
/// What a stored reading taken from a message's rate-limit headers carries in `source`: only the 5-hour and weekly
/// windows are there, never the per-model limits (Fable) or the free limit resets.
pub(crate) const SOURCE_RATE_LIMIT_HEADERS: &str = "rateLimitHeaders";

/// TS `isMissingScopeResponse`: Anthropic refused because the token lacks a scope, not because it is bad. A token from
/// `claude setup-token` is valid for a year but carries only `user:inference`, so the profile and usage reads answer
/// 403 `permission_error` ("OAuth token does not meet scope requirement user:profile") while the same token runs chats.
/// A revoked or made-up token is a 401 instead, so this never vouches for one on its own.
pub(crate) fn is_missing_scope(status: u16, body: &[u8]) -> bool {
    status == 403 && String::from_utf8_lossy(body).to_lowercase().contains("scope requirement")
}

/// One window as the card and the caps read it: utilization 0–1, its reset, and how long until it.
fn bucket_json(utilization: f64, resets: &str, hours: i64, now: chrono::DateTime<chrono::Utc>) -> Value {
    let mins = ((epoch(resets).unwrap_or(0) - now.timestamp_millis()).max(0) + 59999) / 60000;
    json!({"utilization":utilization,"resetsAt":resets,"resetsInMinutes":(hours==5).then_some(mins),"resetsInHours":(hours>5).then_some((mins as f64/60.*100.).round()/100.),"windowHours":hours})
}

/// One usage read for a token (TS `fetchUsageForToken`): the answer and when it was read.
pub(crate) async fn fetch_for_token(token: &str) -> Result<(Value, chrono::DateTime<chrono::Utc>), api::Failure> {
    fetch_at(ANTHROPIC, token).await
}

async fn fetch_at(base: &str, token: &str) -> Result<(Value, chrono::DateTime<chrono::Utc>), api::Failure> {
    fetch_account_at(base, token, "").await
}

async fn fetch_account_at(base: &str, token: &str, account_id: &str) -> Result<(Value, chrono::DateTime<chrono::Utc>), api::Failure> {
    let headers = usage_headers(token);
    let (r, retry_after) = http::send_reading_header(
        "GET",
        &format!("{base}/api/oauth/usage?cedar_ember=1&skip_spend=1"),
        &header_refs(&headers),
        10,
        "retry-after",
    )
    .await
    .map_err(api::bad)?;
    if r.status == 429 {
        return Err(api::bad(cool_down(account_id, &retry_after, "Usage API")));
    }
    // A `claude setup-token` token may not read the usage endpoint; a message's headers carry the same two windows.
    if is_missing_scope(r.status, &r.body) {
        return fetch_from_rate_limit_headers(base, token, account_id).await;
    }
    if r.status != 200 {
        return Err(api::bad(format!("Usage API returned {}", r.status)));
    }
    let raw: Value = serde_json::from_slice(&r.body)?;
    let now = chrono::Utc::now();
    let mut usage =
        json!({"lastFetchedAt":now.to_rfc3339_opts(chrono::SecondsFormat::Millis,true)});
    for (k, target, hours) in [
        ("five_hour", "session", 5),
        ("seven_day", "weekly", 168),
        ("seven_day_opus", "weeklyOpus", 168),
        ("seven_day_sonnet", "weeklySonnet", 168),
    ] {
        let b = &raw[k];
        if !b.is_object() {
            continue;
        }
        usage[target] = bucket_json(b["utilization"].as_f64().unwrap_or(0.) / 100., b["resets_at"].as_str().unwrap_or(""), hours, now);
    }
    let scoped = scoped_limits(&raw, now.timestamp_millis(), usage["weeklyOpus"].is_object(), usage["weeklySonnet"].is_object());
    if !scoped.is_empty() {
        usage["weeklyScoped"] = Value::Array(scoped)
    }
    if let Some(v) = grants(&raw) {
        usage["limitResets"] = v
    }
    Ok((usage, now))
}

/// One weekly bucket as the cards read it, its countdown worked out against `now_ms` (the shape of every other bucket).
pub(crate) fn weekly_bucket(label: Option<&str>, utilization: f64, resets: &str, now_ms: i64) -> Value {
    let mins = ((epoch(resets).unwrap_or(0) - now_ms).max(0) + 59999) / 60000;
    let mut b = json!({"utilization":utilization,"resetsAt":resets,"resetsInMinutes":null,"resetsInHours":(mins as f64/60.*100.).round()/100.,"windowHours":168});
    if let Some(l) = label {
        b["label"] = json!(l)
    }
    b
}

/// `limits[]` → one row per model that has its own weekly cap (TS `parseClaudeScopedLimits`): every `weekly_scoped`
/// element, named by `scope.model.display_name` and never by a list of models in this code, so the next model shows up
/// unchanged. Anthropic left `seven_day_opus` / `seven_day_sonnet` null and reports such a cap only here (that is how
/// "Fable" arrives). An element with no model name or no percentage is skipped (an unlabelled row would read as a second
/// "Weekly" bar that disagrees with the real one). A model that still has its legacy key is not listed twice, and two
/// elements naming one model (two surfaces) keep the fuller one, since the card keys its rows by name.
fn scoped_limits(raw: &Value, now_ms: i64, has_opus: bool, has_sonnet: bool) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for l in raw["limits"].as_array().into_iter().flatten() {
        if l["kind"] != "weekly_scoped" {
            continue;
        }
        let Some(label) = l["scope"]["model"]["display_name"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(percent) = l["percent_precise"].as_f64().or_else(|| l["percent"].as_f64()) else {
            continue;
        };
        let lower = label.to_lowercase();
        let first = lower.split(|c: char| !c.is_alphanumeric()).next().unwrap_or("");
        if (has_opus && first == "opus") || (has_sonnet && first == "sonnet") {
            continue;
        }
        let bucket = weekly_bucket(Some(label), (percent / 100.).max(0.), l["resets_at"].as_str().unwrap_or(""), now_ms);
        match out.iter_mut().find(|b| b["label"] == label) {
            Some(seen) if seen["utilization"].as_f64() >= bucket["utilization"].as_f64() => {}
            Some(seen) => *seen = bucket,
            None => out.push(bucket),
        }
    }
    out
}

/// The `anthropic-ratelimit-unified-*` headers read off a message, in this order, then `retry-after`.
const RATE_LIMIT_HEADERS: [&str; 5] = [
    "anthropic-ratelimit-unified-5h-utilization",
    "anthropic-ratelimit-unified-5h-reset",
    "anthropic-ratelimit-unified-7d-utilization",
    "anthropic-ratelimit-unified-7d-reset",
    "retry-after",
];

/// TS `fetchUsageFromRateLimitHeaders`: usage for a token that may not read the usage endpoint. Every message answer
/// carries the 5-hour and 7-day figures in its `anthropic-ratelimit-unified-*` headers (Claude Code's own status line
/// reads them there), so a one-token Haiku message reads them back. Unlike the usage endpoint this spends a little of
/// the account's limit, which is why it is the fallback only, and why the cap re-read leaves such an account alone
/// (`usage_caps::reread_claude_near_line`): it is read by the sweep (every 5 minutes), a Settings refresh (30 s apart at
/// the most) and right after it is added, as in TS.
async fn fetch_from_rate_limit_headers(base: &str, token: &str, account_id: &str) -> Result<(Value, chrono::DateTime<chrono::Utc>), api::Failure> {
    let bearer = format!("Bearer {token}");
    let body = json!({"model": HEADER_PROBE_MODEL, "max_tokens": 1, "messages": [{"role": "user", "content": "hi"}]}).to_string();
    let (r, values) = http::send_reading_headers(
        "POST",
        &format!("{base}/v1/messages"),
        &[
            ("content-type", "application/json"),
            ("Authorization", &bearer),
            ("anthropic-version", "2023-06-01"),
            ("anthropic-beta", "oauth-2025-04-20"),
            ("User-Agent", "claude-code/1.0"),
        ],
        Some(http::Body::Text(&body)),
        10,
        &RATE_LIMIT_HEADERS,
    )
    .await
    .map_err(api::bad)?;
    let now = chrono::Utc::now();
    // A refused message still reports the windows it was refused for, which is the reading an exhausted account most
    // needs, so the headers are read whatever the status.
    match usage_from_rate_limit_headers(&values, now) {
        Some(usage) => Ok((usage, now)),
        None if r.status == 429 => Err(api::bad(cool_down(account_id, values.get(4).map_or("", String::as_str), "Usage via message"))),
        None => Err(api::bad(format!("Usage via message returned {} with no rate-limit headers", r.status))),
    }
}

/// The reading in `RATE_LIMIT_HEADERS`' values: utilization arrives as 0–1, the reset as epoch seconds. None when
/// neither window is there.
fn usage_from_rate_limit_headers(values: &[String], now: chrono::DateTime<chrono::Utc>) -> Option<Value> {
    let window = |util: &str, reset: &str, hours: i64| {
        let u: f64 = util.trim().parse().ok().filter(|u: &f64| u.is_finite())?;
        let resets = reset
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|s| *s > 0)
            .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
            .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            .unwrap_or_default();
        Some(bucket_json(u, &resets, hours, now))
    };
    let at = |i: usize| values.get(i).map_or("", String::as_str);
    let session = window(at(0), at(1), 5);
    let weekly = window(at(2), at(3), 168);
    if session.is_none() && weekly.is_none() {
        return None;
    }
    let mut usage = json!({"lastFetchedAt": now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true), "source": SOURCE_RATE_LIMIT_HEADERS});
    if let Some(b) = session {
        usage["session"] = b;
    }
    if let Some(b) = weekly {
        usage["weekly"] = b;
    }
    Some(usage)
}

/// TS `getLegacyAccessToken`: the Claude CLI's own login, from the macOS Keychain or
/// `~/.claude/.credentials.json` under the real home, for an install with no managed Claude account.
pub(crate) fn legacy_access_token() -> Option<String> {
    let mut creds: Option<Value> = None;
    if cfg!(target_os = "macos") {
        if let Ok(out) = std::process::Command::new("security").args(["find-generic-password", "-s", "Claude Code-credentials", "-w"]).output() {
            if out.status.success() {
                creds = serde_json::from_slice(String::from_utf8_lossy(&out.stdout).trim().as_bytes()).ok();
            }
        }
    }
    if creds.is_none() {
        creds = credentials_file(&crate::platform::user_home_dir()?);
    }
    oauth_token(&creds?)
}

fn credentials_file(home: &std::path::Path) -> Option<Value> {
    let raw = std::fs::read(home.join(".claude").join(".credentials.json")).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// `creds?.claudeAiOauth?.accessToken`.
fn oauth_token(creds: &Value) -> Option<String> {
    creds["claudeAiOauth"]["accessToken"].as_str().filter(|t| !t.is_empty()).map(str::to_owned)
}
pub(super) async fn refresh_usage(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    Ok(api::ok(sample_with_min_age(s, id, 30_000).await?))
}

pub(super) async fn usage(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    api::db(s, move |db| Ok(api::ok(latest(db, &id)?))).await
}
/// `?refresh=1` (Settings' refresh button) asks Anthropic first (`refresh_claude_usage`); without it the stored readings.
pub(super) async fn all(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> api::Reply {
    if q.get("refresh").is_some_and(|v| !v.is_empty()) {
        super::refresh_claude_usage(s.clone()).await;
    }
    let home = s.home.clone();
    api::db(s,move|db|{let mut rows=Vec::new();for a in store::all(db,"claude")?{let id=a["id"].as_str().unwrap_or("");let t=store::tokens(db,&home,"claude",id)?.unwrap_or_default();
    let mut row=json!({"accountId":id,"accountLabel":a["label"],"accountStatus":a["status"],"isOAuth":t["accessToken"].as_str().is_some_and(|v|v.starts_with("sk-ant-oat")),"usage":latest(db,id)?});
    if let Some(e)=read_error(id){row["usageError"]=e}
    rows.push(row);}Ok(api::ok(json!(rows)))}).await
}
/// A history row's `extra_json`, in TS `serializeUsageExtra`'s shape: the model-scoped weekly limits as
/// `scoped: [{label, utilization, resetsAt}]` (no countdowns, the reader works those out) and the free resets.
/// Null when the reading carried neither.
fn history_extra(u: &Value) -> Option<String> {
    let mut extra = serde_json::Map::new();
    let scoped: Vec<Value> = u["weeklyScoped"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|b| json!({"label":b["label"],"utilization":b["utilization"],"resetsAt":b["resetsAt"]}))
        .collect();
    if !scoped.is_empty() {
        extra.insert("scoped".into(), Value::Array(scoped));
    }
    if let Some(v) = u.get("limitResets") {
        extra.insert("limitResets".into(), v.clone());
    }
    (!extra.is_empty()).then(|| Value::Object(extra).to_string())
}
pub(super) async fn history(
    State(s): State<Server>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    let hours = q
        .get("hours")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v != 0)
        .unwrap_or(168)
        .min(168);
    api::db(s,move|db|{let mut stmt=db.prepare("SELECT id,recorded_at,usage FROM managed_usage WHERE account_id=? AND recorded_at>datetime('now',?) ORDER BY id")?;
        let mut rows=stmt.query(rusqlite::params![id,format!("-{hours} hours")])?;let mut arr=Vec::new();
        while let Some(row)=rows.next()?{let u:Value=serde_json::from_str(&row.get::<_,String>(2)?)?;
            let mut r=json!({"id":row.get::<_,i64>(0)?,"account_id":id,"recorded_at":row.get::<_,String>(1)?,"provider":"claude","extra_json":history_extra(&u)});
            for(k,p)in[("session","five_hour"),("weekly","weekly"),("weeklyOpus","weekly_opus"),("weeklySonnet","weekly_sonnet")]{r[format!("{p}_util")]=u[k]["utilization"].clone();r[format!("{p}_resets_at")]=u[k]["resetsAt"].clone();}
            arr.push(r);
        }Ok(api::ok(json!(arr)))
    }).await
}
/// The extra JSON of a history row, as TS's `serializeUsageExtra` writes it: the per-model limits and the resets.
fn history_extra(u: &Value) -> Option<String> {
    let mut extra = json!({});
    if let Some(scoped) = u["weeklyScoped"].as_array().filter(|s| !s.is_empty()) {
        extra["scoped"] = json!(scoped.iter().map(|b| json!({"label":b["label"],"utilization":b["utilization"],"resetsAt":b["resetsAt"]})).collect::<Vec<_>>());
    }
    if let Some(v) = u.get("limitResets") {
        extra["limitResets"] = v.clone();
    }
    (extra.as_object().is_some_and(|o| !o.is_empty())).then(|| extra.to_string())
}

pub(super) async fn reset(
    State(s): State<Server>,
    Path(id): Path<String>,
    raw: Bytes,
) -> api::Reply {
    let input: Value = serde_json::from_slice(&raw).unwrap_or_default();
    let grant = input["grantId"]
        .as_str()
        .filter(|v| valid_id(v))
        .ok_or_else(|| api::bad("Which reset to use is missing."))?;
    let (a, t) = access(s.clone(), id.clone()).await?;
    let _claim=s.account_oauth.operation("claude-reset",&id).try_lock_owned().map_err(|_|api::Failure(StatusCode::CONFLICT,"A reset for this account is already in progress.".into()))?;
    let label = a["label"].as_str().or(a["email"].as_str()).unwrap_or(&id);
    let token = t["accessToken"].as_str().unwrap_or_default();
    let conflict = |reason: String| api::Failure(StatusCode::CONFLICT, reason);
    if !token.starts_with("sk-ant-oat") {
        return Err(conflict(format!(
            "{label} is not signed in to a Claude subscription, so it has no limit resets."
        )));
    }
    let live = sample(s.clone(), id.clone()).await.map_err(|e| {
        api::Failure(
            StatusCode::BAD_GATEWAY,
            format!(
                "Could not read {label}'s limit resets, so none was used: {}",
                e.1
            ),
        )
    })?;
    let resets = &live["limitResets"];
    let g = resets["grants"]
        .as_array()
        .and_then(|items| items.iter().find(|g| g["id"] == grant))
        .ok_or_else(|| {
            conflict(format!(
                "{label} no longer has that reset. The list has been refreshed."
            ))
        })?;
    if g["usableNow"] != true
        || g["resetsLeft"] == 0
        || resets["cooldownUntil"]
            .as_str()
            .and_then(epoch)
            .is_some_and(|t| t > chrono::Utc::now().timestamp_millis())
    {
        let name = match g["kind"].as_str() {
            Some("session") => "5-hour reset",
            Some("weekly") => "weekly reset",
            Some("fable") => "Fable reset",
            _ => "full reset",
        };
        let reason = if g["resetsLeft"] == 0 {
            "none left"
        } else if resets["cooldownUntil"]
            .as_str()
            .and_then(epoch)
            .is_some_and(|t| t > chrono::Utc::now().timestamp_millis())
        {
            "a reset was just used, try again in a minute"
        } else if g["useRequiresLimit"] == true {
            "usable once you reach a limit it refills"
        } else {
            "can't be used right now"
        };
        return Err(conflict(format!(
            "{label}'s {name} {reason}. Nothing was used."
        )));
    }
    let org=a.pointer("/profileData/organization/uuid").and_then(Value::as_str).ok_or_else(||conflict(format!("Could not tell which organization {label} belongs to, so no reset was used. Sign in to it again.")))?;
    let mut dest = url::Url::parse("https://api.anthropic.com/api/organizations/").unwrap();
    dest.path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .push(org)
        .push("reset_rate_limits");
    let body=json!({"program":"cedar_ember","grant_id":grant,"request_id":uuid::Uuid::new_v4().to_string()}).to_string();
    let headers = claim_headers(token);
    let result = http::send(
        "POST",
        dest.as_str(),
        &header_refs(&headers),
        Some(http::Body::Text(&body)),
        25,
        false,
    )
    .await;
    let mut answer = match result {
        Ok(r) if r.status == 429 => json!({"result":"rate_limited"}),
        Ok(r) if matches!(r.status, 401 | 403) => json!({"result":"auth_error"}),
        Ok(r) if (200..300).contains(&r.status) => {
            let b: Value = serde_json::from_slice(&r.body).unwrap_or_default();
            json!({"result":b["result"].as_str().filter(|s|matches!(*s,"reset"|"already_used"|"not_limited"|"cooldown"|"ineligible"|"unavailable")).unwrap_or("unavailable"),"reason":b["reason"],"resetsLeft":b["resets_left"],"weeklyResetsAt":b["weekly_resets_at"]})
        }
        _ => json!({"result":"error"}),
    };
    if answer["weeklyResetsAt"].is_null() {
        answer["weeklyResetsAt"] = resets["weeklyResetsAt"].clone()
    }
    answer["kind"] = g["kind"].clone();
    answer["usage"] = sample(s, id).await.unwrap_or(live);
    Ok(api::ok(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header<'a>(headers: &'a [(&'static str, String)], name: &str) -> Option<&'a str> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    // Anthropic lists an account's free limit resets only to Claude Code: the same token read
    // without its identity comes back `eligible: false, ineligible_reason: "surface"`, which is
    // how every live card showed "Free resets · 0" while TS listed the account's two Fable resets.
    #[test]
    fn usage_read_and_claim_go_out_as_claude_code() {
        for headers in [usage_headers("sk-ant-oat-x"), claim_headers("sk-ant-oat-x")] {
            assert_eq!(
                header(&headers, "User-Agent"),
                Some("claude-cli/2.1.322 (external, cli)")
            );
            assert_eq!(header(&headers, "x-app"), Some("cli"));
            assert_eq!(
                header(&headers, "Authorization"),
                Some("Bearer sk-ant-oat-x")
            );
            assert_eq!(header(&headers, "anthropic-beta"), Some("oauth-2025-04-20"));
            assert_eq!(header(&headers, "Accept"), Some("application/json"));
        }
        assert_eq!(
            header(&claim_headers("t"), "Content-Type"),
            Some("application/json")
        );
    }

    // TS pins the identity to the Claude Code the bundled Agent SDK ships (claudeCodeVersion);
    // SDK 0.3.N ships Claude Code 2.1.N, so a bump of the pin in package.json fails here.
    #[test]
    fn cli_version_follows_the_pinned_agent_sdk() {
        let pkg: Value = serde_json::from_str(include_str!("../../../package.json")).unwrap();
        let sdk = pkg["dependencies"]["@anthropic-ai/claude-agent-sdk"]
            .as_str()
            .unwrap();
        let patch = sdk
            .trim_start_matches(['^', '~'])
            .rsplit('.')
            .next()
            .unwrap();
        assert_eq!(CLAUDE_CLI_VERSION, format!("2.1.{patch}"));
    }

    /// A `limits[]` element of kind `weekly_scoped`, shaped as `/api/oauth/usage` sends it.
    fn scoped(model: &str, id: &str, percent: f64, resets: &str) -> Value {
        json!({"kind":"weekly_scoped","group":"weekly","percent":percent.round(),"percent_precise":percent,"resets_at":resets,
            "severity":"normal","is_active":true,"scope":{"model":{"id":id,"display_name":model},"surface":null}})
    }
    const NOW: i64 = 1_797_000_000_000; // 2026-12-11T14:40:00Z
    const RESETS: &str = "2026-12-16T05:00:00.285411+00:00"; // 4 d 14 h 20 min after NOW → 110.35 h

    #[test]
    fn one_scoped_limit_becomes_a_row_named_by_its_model() {
        let raw = json!({"five_hour":{"utilization":3.0,"resets_at":RESETS},"seven_day":{"utilization":10.0,"resets_at":RESETS},
            "seven_day_opus":null,"seven_day_sonnet":null,
            "limits":[
                {"kind":"session","group":"session","percent":3,"resets_at":RESETS},
                {"kind":"weekly_all","group":"weekly","percent":10,"resets_at":RESETS},
                scoped("Fable", "claude-fable-5", 0.0, RESETS),
            ],
            "weekly_scoped_shares":[{"limit_index":2,"used_percent_of_weekly":0.0,"allowance_percent_of_weekly":30.0}]});
        let rows = scoped_limits(&raw, NOW, false, false);
        assert_eq!(rows.len(), 1, "session and weekly_all are not scoped rows: {rows:?}");
        assert_eq!(rows[0]["label"], "Fable");
        assert_eq!(rows[0]["utilization"], 0.0);
        assert_eq!(rows[0]["resetsAt"], RESETS);
        assert_eq!(rows[0]["windowHours"], 168);
        assert!(rows[0]["resetsInMinutes"].is_null());
        assert_eq!(rows[0]["resetsInHours"], 110.35, "countdown rounded to 2 places like every weekly bucket");
    }

    #[test]
    fn every_scoped_limit_is_its_own_row_with_the_precise_percent() {
        let raw = json!({"limits":[scoped("Fable", "f", 42.5, RESETS), scoped("Haiku Max", "h", 7.0, "2026-12-14T00:00:00Z")]});
        let rows = scoped_limits(&raw, NOW, false, false);
        let seen: Vec<_> = rows.iter().map(|r| (r["label"].as_str().unwrap(), r["utilization"].as_f64().unwrap())).collect();
        assert_eq!(seen, [("Fable", 0.425), ("Haiku Max", 0.07)], "named from display_name, 0-1 fractions");
    }

    #[test]
    fn no_scoped_limit_leaves_the_reading_as_it_was() {
        for raw in [
            json!({}),
            json!({"limits":[]}),
            json!({"limits":[{"kind":"session","percent":3},{"kind":"weekly_all","percent":10}]}),
            json!({"five_hour":{"utilization":3.0,"resets_at":RESETS}}), // an older account or API: no limits[] at all
        ] {
            assert!(scoped_limits(&raw, NOW, false, false).is_empty(), "{raw}");
        }
    }

    #[test]
    fn malformed_limits_are_skipped_not_fatal() {
        let raw = json!({"limits":[
            "weekly_scoped", null, 7, [],
            {"kind":"weekly_scoped"},
            {"kind":"weekly_scoped","percent":5,"scope":{}},
            {"kind":"weekly_scoped","percent":5,"scope":{"model":{"display_name":"  "}}},
            {"kind":"weekly_scoped","percent":5,"scope":{"model":{"display_name":7}}},
            {"kind":"weekly_scoped","percent":"12","scope":{"model":{"display_name":"Stringy"}}},
            {"kind":"weekly_scoped","percent":null,"scope":{"model":{"display_name":"Nully"}}},
            {"kind":"weekly_scoped","percent":-3,"resets_at":5,"scope":{"model":{"display_name":" Fable "}}},
        ]});
        let rows = scoped_limits(&raw, NOW, false, false);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!((rows[0]["label"].as_str(), rows[0]["utilization"].as_f64()), (Some("Fable"), Some(0.0)), "trimmed name, negative percent held at 0");
        assert_eq!(rows[0]["resetsAt"], "", "a non-string reset time reads as none");
        assert_eq!(rows[0]["resetsInHours"], 0.0);
        for limits in [json!(null), json!("x"), json!({"a":1}), json!(5)] {
            assert!(scoped_limits(&json!({"limits":limits}), NOW, false, false).is_empty());
        }
    }

    #[test]
    fn a_model_with_its_legacy_key_is_not_listed_twice_and_one_name_keeps_the_fuller_row() {
        let raw = json!({"limits":[scoped("Opus 4.5", "o", 20.0, RESETS), scoped("Sonnet", "s", 30.0, RESETS),
            scoped("Fable", "f1", 10.0, RESETS), scoped("Fable", "f2", 60.0, RESETS), scoped("Fable", "f3", 20.0, RESETS)]});
        let labels = |o, s| scoped_limits(&raw, NOW, o, s).iter().map(|r| r["label"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(labels(false, false), ["Opus 4.5", "Sonnet", "Fable"]);
        assert_eq!(labels(true, false), ["Sonnet", "Fable"]);
        assert_eq!(labels(true, true), ["Fable"]);
        assert_eq!(scoped_limits(&raw, NOW, true, true)[0]["utilization"], 0.6);
    }

    #[test]
    fn history_rows_carry_the_scoped_limits_in_extra_json() {
        let live = json!({"session":{"utilization":0.03},"weeklyScoped":scoped_limits(&json!({"limits":[scoped("Fable","f",12.0,RESETS)]}), NOW, false, false)});
        let extra: Value = serde_json::from_str(&history_extra(&live).unwrap()).unwrap();
        assert_eq!(extra["scoped"], json!([{"label":"Fable","utilization":0.12,"resetsAt":RESETS}]), "TS StoredScopedLimit: no countdown fields");
        assert!(extra.get("limitResets").is_none());
        let both = json!({"weeklyScoped":live["weeklyScoped"],"limitResets":{"grants":[]}});
        assert!(serde_json::from_str::<Value>(&history_extra(&both).unwrap()).unwrap().get("limitResets").is_some());
        assert_eq!(history_extra(&json!({"session":{"utilization":0.03}})), None, "an old reading has no extra, as before");
    }

    // `retry-after` (60 when absent), floored at a minute, keyed by account id;
    // a value with no leading digits is TS's NaN, which holds nothing back.
    #[test]
    fn a_429_cools_only_the_account_id() {
        let token = "sk-ant-oat-p51-unit-cooldown-a";

        assert!(cooling_down(token).is_none());
        assert_eq!(cool_down(token, "120", "Usage API"), "Usage API 429 — cooldown 120s");
        let left = cooling_down(token).unwrap();
        assert!(left > std::time::Duration::from_secs(115) && left <= std::time::Duration::from_secs(120));
        // Even ids sharing a prefix are independent.
        assert!(cooling_down("sk-ant-oat-p51-unit-cooldown-b").is_none());
        let floor = "sk-ant-oat-p51-floor-x";
        assert_eq!(cool_down(floor, "5", "Usage API"), "Usage API 429 — cooldown 60s");
        let absent = "sk-ant-oat-p51-absnt-x";
        assert_eq!(cool_down(absent, "", "Usage API"), "Usage API 429 — cooldown 60s");
        let nan = "sk-ant-oat-p51-nanxx-x";
        assert_eq!(cool_down(nan, "soon", "Usage API"), "Usage API 429 — cooldown NaNs");
        assert!(cooling_down(nan).is_none());
        cooldowns().remove(token);
        assert!(cooling_down(token).is_none());
    }
}

#[cfg(test)]
#[path = "claude_usage_setup_token_tests.rs"]
mod setup_token_tests;

#[cfg(test)]
mod legacy_login_tests {
    use super::*;

    /// TS `getLegacyAccessToken`'s file: `<home>/.claude/.credentials.json`, `claudeAiOauth.accessToken`.
    #[test]
    fn the_cli_s_own_login_is_read_from_its_credentials_file() {
        let home = tempfile::tempdir().unwrap();
        assert!(credentials_file(home.path()).is_none());
        std::fs::create_dir_all(home.path().join(".claude")).unwrap();
        std::fs::write(home.path().join(".claude/.credentials.json"), r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-x","refreshToken":"r"}}"#).unwrap();
        let creds = credentials_file(home.path()).unwrap();
        assert_eq!(oauth_token(&creds).as_deref(), Some("sk-ant-oat01-x"));
        assert_eq!(oauth_token(&json!({"claudeAiOauth": {"accessToken": ""}})), None);
        assert_eq!(oauth_token(&json!({})), None);
    }
}

/// Only the provider account UUID proves sameness; names, emails and organization alone do not.
pub(crate) fn same_identity(a: &Value, b: &Value) -> bool {
    let identity = |v: &Value| v.pointer("/profileData/account/uuid").and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_owned);
    identity(a).is_some_and(|id| identity(b).as_deref() == Some(&id))
}

#[cfg(test)]
tokio::task_local! { pub(crate) static TEST_BASE: String; }
