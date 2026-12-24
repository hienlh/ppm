use super::store;
use crate::{api, Server};
use chrono::{Local, TimeZone};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

static RESET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)resets?\s+(?:at\s+)?(([0-9]{1,2})(?::([0-9]{2}))?\s*(am|pm)?)").unwrap()
});
static LIMIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)hit your (?:[\w-]+\s+)*limit").unwrap());
static SERVER_ERROR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)api error:\s*5[0-9]{2}\b").unwrap());
static AUTH_ERROR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)api error:\s*401\b").unwrap());
/// An organisation's spend limit ("You've hit your org's monthly spend limit · ask your admin to raise it …"). The API
/// sends it with the `rate_limit` code, but no retry on the same account can succeed until an admin raises the limit or
/// it resets, so the account is held rather than retried at every turn.
static SPEND_LIMIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bspend(?:ing)?\s+(?:limit|cap)\b").unwrap());
/// A reset with its date ("resets Dec 17, 4pm"), which `RESET` alone cannot read.
static DATED_RESET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)resets?\s+(?:on\s+)?(([A-Za-z]{3,9})\.?\s+([0-9]{1,2}),?\s+(?:at\s+)?([0-9]{1,2})(?::([0-9]{2}))?\s*(am|pm)?)").unwrap()
});

/// Zero keeps the Settings contract: try every eligible alternative. A positive
/// value limits switches after a provider refusal, never pre-request cap routing.
pub(crate) fn can_switch(max_retry: u64, switches: u64) -> bool {
    max_retry == 0 || switches < max_retry
}

#[cfg(test)]
#[test]
fn account_retry_budget_matches_settings() {
    assert!(can_switch(0, 100));
    assert!(can_switch(3, 2));
    assert!(!can_switch(3, 3));
}

pub(crate) enum Failure {
    Auth,
    Transient,
    Overloaded,
    Limit(String, Option<i64>),
    /// The account may not use the 1M window: no retry on it, nor on another account, can succeed with `[1m]`, so it is
    /// neither cooled down nor switched away from; the turn goes again once without 1M (`LONG_CONTEXT`).
    LongContext,
}

/// The API refusing a long-context (`[1m]`) request on an account that has no access to it, in every phrasing CLI 2.1.357
/// carries: a subscription without usage credits ("Usage credits are required for long context requests.", a 429 with
/// the `rate_limit` code, CLI `extra-usage-required`), the same refusal for an API key or a login the CLI does not count
/// as a subscriber's ("Extra usage is required for long context requests.", passed through as the API wrote it), the
/// CLI's rewrite of either ("Usage credits required for 1M context"), its own "1M context is not available for your
/// account", and an account the long-context beta is not open to ("The long context beta is not yet available for this
/// subscription.", a 400). Checked before the code: as a rate limit it cooled every account of the pool down in turn.
static LONG_CONTEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:credits?\s+(?:are\s+)?|extra\s+usage\s+(?:is\s+)?)required\s+for\s+(?:long[\s-]context|1m\s+context)|long[\s-]context\s+beta[^\n]{0,80}not\s+(?:yet\s+)?available|1m\s+context\s+is\s+not\s+available").unwrap()
});

/// How long an account that refused a long-context request is kept off 1M: a turn on it starts without `[1m]` until then,
/// rather than being refused and retried on every turn.
const NO_LONG_CONTEXT_SECS: i64 = 6 * 3600;

/// Accounts with no long-context access (`Failure::LongContext`), until when. `""` is the CLI's own sign-in (no PPM account).
static NO_LONG_CONTEXT: LazyLock<std::sync::Mutex<std::collections::HashMap<String, i64>>> = LazyLock::new(Default::default);

/// Keeps `account` off 1M for `NO_LONG_CONTEXT_SECS`.
pub(crate) fn mark_no_long_context(account: &str) {
    let until = chrono::Utc::now().timestamp() + NO_LONG_CONTEXT_SECS;
    NO_LONG_CONTEXT.lock().unwrap().insert(account.to_owned(), until);
}

/// Whether `account` refused a long-context request within the last `NO_LONG_CONTEXT_SECS`.
pub(crate) fn no_long_context(account: &str) -> bool {
    let now = chrono::Utc::now().timestamp();
    let mut held = NO_LONG_CONTEXT.lock().unwrap();
    held.retain(|_, until| *until > now);
    held.contains_key(account)
}

/// The line a chat shows when its turn goes on without 1M.
pub(crate) const LONG_CONTEXT_FALLBACK: &str =
    "1M context is not available on this account; this chat continues with 200K (Settings → AI Provider → 1M Context Window)";

/// The error a turn ends with when its retry without 1M was refused for long context too.
pub(crate) const LONG_CONTEXT_REFUSED: &str =
    "1M context is not available on this account, and the retry without 1M was refused as well. Turn 1M off in Settings → AI Provider → 1M Context Window, or choose another account.";

static CODEX_AUTH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b401\b[^\n]{0,40}unauthori[sz]ed|unauthori[sz]ed[^\n]{0,40}\b401\b|\btoken_revoked\b|invalidated\s+oauth\s+token|refresh\s+token\s+(?:was|has\s+been)\s+(?:revoked|invalidated|already\s+used)|(?:log|sign)\s+(?:out\s+and\s+sign\s+)?in\s+again").unwrap()
});
static CODEX_LIMIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)hit\s+your\s+(?:usage|rate)\s+limit|reached\s+your\s+usage\s+limit|usage\s+limit\s+reached").unwrap()
});
static RELATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)try\s+again\s+in\s+([0-9]+)\s*(second|minute|hour|day)s?").unwrap()
});
static AGAIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)try\s+again\s+(?:at\s+)?").unwrap());

/// A Codex `error` notification's headline, and the headline with its details.
fn codex_texts(p: &Value) -> (&str, String) {
    let reason = p["error"]["message"]
        .as_str()
        .or(p["message"].as_str())
        .unwrap_or("");
    let details = [
        reason,
        p["error"]["additionalDetails"].as_str().unwrap_or(""),
        p["message"].as_str().unwrap_or(""),
    ]
    .join(" — ");
    (reason, details)
}

/// Why Codex refused the account behind a turn, when another account could take it:
/// its login is gone, or its usage limit is reached.
pub(crate) fn codex_refusal(p: &Value) -> Option<&'static str> {
    if super::codex_credit_hold::depletion(p).is_some() { return Some("Codex depleted — checking approved fallback accounts"); }
    let (reason, details) = codex_texts(p);
    if CODEX_AUTH.is_match(&details) {
        Some("Account signed out — switching account")
    } else if CODEX_LIMIT.is_match(reason) {
        Some("Usage limit reached — switching account")
    } else {
        None
    }
}

pub(crate) async fn codex_rejection(
    s: &Server,
    id: &str,
    p: &Value,
) -> Result<Option<String>, api::Failure> {
    let (reason, details) = codex_texts(p);
    if CODEX_AUTH.is_match(&details) {
        let lookup = id.to_string();
        let label = api::db(s.clone(), move |db| {
            Ok(store::account(db, "codex", &lookup)?
                .and_then(|a| a["label"].as_str().map(str::to_owned)))
        })
        .await?;
        s.account_codex.refuse(id, None);
        let who = label.filter(|s| !s.is_empty()).map_or_else(
            || "The Codex account".into(),
            |s| format!("Codex account {s}"),
        );
        return Ok(Some(format!("{who} is signed out (its login was revoked or expired). Press \"Sign in again\" on its card in Settings → Accounts → Codex.")));
    }
    if !CODEX_LIMIT.is_match(reason) {
        return Ok(None);
    }
    let now = chrono::Utc::now().timestamp();
    let end = if let Some(c) = RELATIVE.captures(reason) {
        let count = c[1].parse::<i64>().unwrap_or(i64::MAX);
        let unit = c[2].to_ascii_lowercase();
        let scale = match unit.as_str() {
            "minute" => 60,
            "hour" => 3600,
            "day" => 86400,
            _ => 1,
        };
        Some(now.saturating_add(count.saturating_mul(scale)))
    } else {
        let hint = AGAIN.replace(reason, "resets ");
        parse_reset(&hint).and_then(|(_, end)| end)
    };
    s.account_codex.refuse(
        id,
        Some(end.filter(|end| *end > now).unwrap_or(now + 18000)),
    );
    // The app-server delivers the final error in turn/completed.
    Ok(None)
}

pub(crate) fn classify(frame: &Value) -> Option<Failure> {
    let result = frame["type"] == "result" && frame["subtype"] == "error_during_execution";
    if !result && frame["type"] != "assistant" {
        return None;
    }
    let text = if result {
        let details = frame["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        if details.is_empty() {
            frame["error"].as_str().unwrap_or("").into()
        } else {
            details
        }
    } else {
        frame["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<String>()
    };
    let lower = text.to_lowercase();
    // Checked before the error code: a spend limit arrives as `rate_limit`, and retrying it is what sent the same
    // prompt to every refusing account in turn. Only the CLI's own error records count: a reply that merely talks about
    // a spend limit must not park the account it ran on.
    let api_error = result || frame["isApiErrorMessage"] == true || frame["error"].as_str().is_some_and(|e| !e.is_empty());
    if api_error && LONG_CONTEXT.is_match(&text) {
        return Some(Failure::LongContext);
    }
    if api_error && SPEND_LIMIT.is_match(&text) {
        let (label, end) = parse_reset(&text).unwrap_or_else(|| ("later".to_owned(), None));
        return Some(Failure::Limit(label, end));
    }
    if result {
        if lower.contains("429")
            || lower.contains("rate limit")
            || lower.contains("overloaded")
            || LIMIT.is_match(&text)
        {
            return Some(Failure::Transient);
        }
        return (lower.contains("401")
            || lower.contains("unauthorized")
            || lower.contains("invalid api key"))
        .then_some(Failure::Auth);
    }
    match frame["error"].as_str().unwrap_or("") {
        "authentication_failed" => Some(Failure::Auth),
        "rate_limit" => Some(Failure::Transient),
        "server_error" => Some(Failure::Overloaded),
        "" if AUTH_ERROR.is_match(&text) => Some(Failure::Auth),
        "" if LIMIT.is_match(&text) => Some(
            parse_reset(&text).map_or(Failure::Transient, |(label, end)| {
                Failure::Limit(label, end)
            }),
        ),
        "" if SERVER_ERROR.is_match(&text) => Some(Failure::Overloaded),
        _ => None,
    }
}

/// What the chat says when the CLI ends a turn with an API error PPM does not retry: an assistant
/// message carrying `error` (`billing_error`, `invalid_request`, …) that the CLI then closes with a
/// `success` result. TS's `errorHints` (`claude-agent-sdk.ts`): a refusal says what the CLI itself
/// wrote; a CLI on its own sign-in that asks for one says it is signed out; every other code gets its
/// hint, an unknown one `API error: <code>`. `cwd` is the project folder, or the home folder when the
/// project folder is gone; `cli_sign_in` is a turn with no PPM account and no key or token.
pub(crate) fn api_error_hint(code: &str, frame: &Value, cwd: &std::path::Path, cli_sign_in: bool) -> String {
    let text = frame["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<String>();
    if frame["message"]["stop_reason"] == "refusal" && !text.is_empty() {
        return text;
    }
    // The turn loop takes an image refusal out of the transcript and retries before it gets here
    // (`is_image_limit_rejection`); this keeps the API's own words, the only place that says an image is the cause,
    // for a caller that reaches the hint without that step.
    // A CLI that took the image out itself (2.1.354) marks its frame `is_api_error_message`, and says the same.
    if (frame["isApiErrorMessage"] == true || frame["is_api_error_message"] == true) && IMAGE_REJECTION.is_match(&text) {
        return text;
    }
    // The CLI ending a turn because compaction cannot keep up says why and what to do in its own words; no code's hint
    // says that. Only its own error record (`isApiErrorMessage`) counts, as for an image.
    if frame["isApiErrorMessage"] == true && text.trim_start().starts_with(AUTOCOMPACT_THRASHING) {
        return text;
    }
    if code == "authentication_failed" && cli_sign_in && CLI_SIGN_IN.is_match(&text) {
        let said = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect::<String>();
        let quoted = if said.is_empty() { String::new() } else { format!("Claude said: “{said}”. ") };
        return format!("Claude Code on this computer is signed out.\n{quoted}Add an account in Settings → Accounts, or run `claude auth login` on the computer running PPM, then press Continue.");
    }
    let cwd = cwd.display();
    match code {
        "authentication_failed" => "API authentication failed. Check your account credentials in Settings → Accounts.".into(),
        "billing_error" => "Billing error on this account. Check your subscription status.".into(),
        "rate_limit" => "Rate limited by the API. Retried 3 times without success.".into(),
        "invalid_request" => "Invalid request sent to the API.".into(),
        "server_error" => "Anthropic API server error. Retried 3 times without success.".into(),
        "unknown" => format!("API error in project \"{cwd}\". Debug:\n1. Run: `cd {cwd} && claude -p \"hi\"`\n2. Check env: `echo $ANTHROPIC_API_KEY $ANTHROPIC_BASE_URL` — stale/invalid keys cause this\n3. Try: `ANTHROPIC_API_KEY=\"\" ANTHROPIC_BASE_URL=\"\" claude -p \"hi\"`\n4. Refresh auth: `claude auth login`"),
        other => format!("API error: {other}"),
    }
}

/// TS `isImageLimitRejection` (`image-limit-detection.ts`): this assistant frame is the API refusing an image the
/// replayed transcript keeps re-sending. The wording alone is not enough (a chat that merely talks about images says
/// the same words), so only the synthetic error record the CLI writes, `isApiErrorMessage`, counts. It is `invalid_request`
/// or has no code at all, so `error` is not looked at.
pub(crate) fn is_image_limit_rejection(frame: &Value) -> bool {
    if frame["isApiErrorMessage"] != true {
        return false;
    }
    let Some(content) = frame["message"]["content"].as_array() else { return false };
    let text = content.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<String>();
    !text.is_empty() && IMAGE_REJECTION.is_match(&text)
}

/// How the Claude CLI begins the error it ends a turn with when the context refills to the limit right after each
/// compaction ("Autocompact is thrashing: the context refilled to the limit within 3 turns of the previous compact…").
const AUTOCOMPACT_THRASHING: &str = "Autocompact is thrashing";

/// The CLI (measured on 2.1.354) took an image the API refused out of the conversation by itself and goes on with the turn:
/// `stop_reason` is `tool_use`. When it gives up, the same words come with `stop_sequence` and end the turn in error. This is
/// no refusal for PPM to act on (`is_image_limit_rejection`): closing the CLI here would cut its own recovery short.
pub(crate) fn image_removed_and_resumed(frame: &Value) -> bool {
    frame["is_api_error_message"] == true && frame["api_error"] == "media_removed" && frame["message"]["stop_reason"] == "tool_use"
}

/// TS `IMAGE_REJECTION_WORDING` (`image-limit-detection.ts`).
static IMAGE_REJECTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)image.{0,80}(dimension limit|could not be processed|too large)|fewer images").unwrap());

/// TS `isCliSignInRequest`: the CLI asking for a sign-in ("Not logged in · Please run /login").
static CLI_SIGN_IN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)not logged in|please run /login").unwrap());

fn parse_reset(text: &str) -> Option<(String, Option<i64>)> {
    if let Some(dated) = parse_dated_reset(text) {
        return Some(dated);
    }
    let c = RESET.captures(text)?;
    let mut h = c[2].parse::<u32>().ok()?;
    let m = c
        .get(3)
        .and_then(|v| v.as_str().parse::<u32>().ok())
        .unwrap_or(0);
    match c.get(4).map(|v| v.as_str().to_lowercase()).as_deref() {
        Some("pm") if h < 12 => h += 12,
        Some("am") if h == 12 => h = 0,
        _ => {}
    }
    let now = Local::now();
    let date = now.date_naive();
    let at = date
        .and_hms_opt(h, m, 0)
        .and_then(|t| Local.from_local_datetime(&t).earliest())
        .and_then(|t| {
            if t > now {
                Some(t)
            } else {
                date.succ_opt()?
                    .and_hms_opt(h, m, 0)
                    .and_then(|t| Local.from_local_datetime(&t).earliest())
            }
        });
    Some((c[1].trim().into(), at.map(|v| v.timestamp())))
}

/// A reset that names its day ("resets Dec 17, 4pm"), read in the host's local time like `parse_reset`. A date already
/// past this year is next year's.
fn parse_dated_reset(text: &str) -> Option<(String, Option<i64>)> {
    let c = DATED_RESET.captures(text)?;
    let month = match c[2].get(..3)?.to_ascii_lowercase().as_str() {
        "jan" => 1, "feb" => 2, "mar" => 3, "apr" => 4, "may" => 5, "jun" => 6,
        "jul" => 7, "aug" => 8, "sep" => 9, "oct" => 10, "nov" => 11, "dec" => 12,
        _ => return None,
    };
    let day = c[3].parse::<u32>().ok()?;
    let mut h = c[4].parse::<u32>().ok()?;
    let m = c.get(5).and_then(|v| v.as_str().parse::<u32>().ok()).unwrap_or(0);
    match c.get(6).map(|v| v.as_str().to_lowercase()).as_deref() {
        Some("pm") if h < 12 => h += 12,
        Some("am") if h == 12 => h = 0,
        _ => {}
    }
    let now = Local::now();
    let at = |year: i32| {
        chrono::NaiveDate::from_ymd_opt(year, month, day)
            .and_then(|d| d.and_hms_opt(h, m, 0))
            .and_then(|t| Local.from_local_datetime(&t).earliest())
    };
    use chrono::Datelike;
    let this_year = at(now.year())?;
    let when = if this_year > now { Some(this_year) } else { at(now.year() + 1) };
    Some((c[1].trim().into(), when.map(|v| v.timestamp())))
}

/// How many times each Claude account has been refused since it last succeeded, kept in memory as
/// the reference's account selector keeps it: a rate limit and a 401 count on the same tally, so
/// each refusal of an account lengthens its next cooldown whatever turn it lands in. A successful
/// turn on the account, or its cooldown running out, starts it over.
#[derive(Clone, Default)]
pub(crate) struct RetryCounts(std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, u32>>>);

impl RetryCounts {
    fn bump(&self, id: &str) -> u32 {
        let mut counts = self.0.lock().unwrap();
        let n = counts.entry(id.to_owned()).or_default();
        *n += 1;
        *n
    }
    pub(crate) fn reset(&self, id: &str) {
        self.0.lock().unwrap().remove(id);
    }
}

/// The cooldown for an account's `n`th refusal: `base` doubled each time, at most 30 minutes.
fn backoff(base: i64, n: u32) -> i64 {
    (base << n.saturating_sub(1).min(20)).min(1800)
}

pub(crate) async fn rate_limited(s: Server, id: String) -> Result<(), api::Failure> {
    let end = chrono::Utc::now().timestamp() + backoff(1, s.account_retries.bump(&id));
    update_cooldown(s, id, Some(end), false).await
}

pub(crate) async fn auth_failed(s:Server,id:String)->Result<(),api::Failure>{
    let end = chrono::Utc::now().timestamp() + backoff(300, s.account_retries.bump(&id));
    update_cooldown(s,id,Some(end),false).await
}

/// Holds an account until `until` (an hour when the refusal named no reset): no later turn starts on it or switches to
/// it before then. `reason` is what the account card shows beside the hold.
pub(crate) async fn park(s: Server, id: String, until: Option<i64>, reason: &str) -> Result<(), api::Failure> {
    let (key, why) = (id.clone(), reason.to_owned());
    update_cooldown(s.clone(), id, until, true).await?;
    api::db(s, move |db| {
        let until = crate::basic::settings_store::get(db, &format!("claude_limit_until/{key}"))?.and_then(|v| v.as_i64());
        crate::basic::settings_store::put(db, &format!("claude_limit_reason/{key}"), &json!(why))?;
        log_info!("accounts", "claude account {key} on hold until {}: {why}", until.map_or_else(|| "unknown".to_owned(), |t| t.to_string()));
        Ok(())
    })
    .await
}

/// Why a refusal holds its account, for the account card.
pub(crate) fn hold_reason(frame: &Value) -> &'static str {
    let text = frame["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<String>();
    let errors = frame["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" ");
    if SPEND_LIMIT.is_match(&text) || SPEND_LIMIT.is_match(&errors) {
        "The organisation's spend limit is reached (an admin can raise it)"
    } else {
        "Usage limit reached"
    }
}

async fn update_cooldown(
    s: Server,
    id: String,
    until: Option<i64>,
    hard: bool,
) -> Result<(), api::Failure> {
    api::db(s, move |db| {
        let Some(mut a) = store::account(db, "claude", &id)? else {
            return Ok(());
        };
        if a["status"] != "disabled" {
            let now = chrono::Utc::now().timestamp();
            let end = until.filter(|t| *t > now).unwrap_or(now + 3600);
            if hard {
                crate::basic::settings_store::put(
                    db,
                    &format!("claude_limit_until/{id}"),
                    &json!(end),
                )?;
            }
            if crate::basic::settings_store::get(db, "account_cooldown_enabled")?
                == Some(json!(true))
            {
                a["status"] = json!("cooldown");
                a["cooldownUntil"] = json!(end);
                store::update(db, "claude", &a)?;
            }
        }
        Ok(())
    })
    .await
}
/// Moves a refused turn to another Claude account: the strategy's pick among the accounts not in
/// `exclude` (those already refused this turn), never `current`. The session is bound to it so
/// later turns start there. Answers its id, its token and the `account_retry` event to send.
pub(crate) async fn switch(
    s: Server,
    session: String,
    exclude: Vec<String>,
    current: String,
    reason: &'static str,
    fable: bool,
) -> Result<Option<(String, String, Value)>, api::Failure> {
    // A chat working for an Overnight night stays on the account the night's budget gave it: moving it could spend
    // an account the night keeps for the morning (ppm/162). The night's controller decides what happens next.
    let night = session.clone();
    if api::db(s.clone(), move |db| Ok(crate::overnight::store::binding(db, &night).ok().flatten().is_some())).await? {
        return Ok(None);
    }
    let picked = super::claude_accounts::pick_excluding(s.clone(), exclude, fable).await?;
    let Some(id) = picked["id"].as_str().filter(|id| *id != current).map(str::to_owned) else {
        return Ok(None);
    };
    let home = s.home.clone();
    api::db(s, move |db| {
        super::bind(db, &session, "claude", &id)?;
        let a = store::account(db, "claude", &id)?.unwrap_or_default();
        let token = store::tokens(db, &home, "claude", &id)?.unwrap_or_default()["accessToken"]
            .as_str()
            .ok_or_else(|| api::bad("Account login unavailable"))?
            .to_owned();
        let label = a["label"].as_str().or(a["email"].as_str()).unwrap_or("Unknown");
        let event = json!({"type":"account_retry","reason":reason,"accountId":id,"accountLabel":label});
        Ok(Some((id, token, event)))
    })
    .await
}

/// Moves a refused Codex turn to another account: never `current`, nor one already signed out
/// or at its limit. The thread is bound to it. Answers its id, its Codex home and the
/// `account_retry` event to send.
pub(crate) async fn codex_switch(
    s: Server,
    thread: String,
    current: String,
    reason: &'static str,
) -> Result<Option<(String, String, Value)>, api::Failure> {
    let picked = super::codex_fallback::select(&s, &thread, &current).await?;
    let Some(id) = picked["id"].as_str().map(str::to_owned) else {
        return Ok(None);
    };
    api::db(s, move |db| {
        let tx=db.unchecked_transaction()?;
        let a = super::codex_fallback::authorize(&tx,&thread,&id)?;
        super::bind(&tx, &thread, "codex", &id)?;
        let home = a["home"]
            .as_str()
            .ok_or_else(|| api::bad("Account login is unavailable."))?
            .to_owned();
        let event = json!({"type":"account_retry","reason":reason,"accountId":id,"accountLabel":a["label"]});
        tx.commit()?;
        Ok(Some((id, home, event)))
    })
    .await
}

pub(crate) async fn renew(
    s: Server,
    id: String,
    old: &str,
) -> Result<(String, Value), api::Failure> {
    async fn read(s: Server, id: String) -> Result<(String, Value), api::Failure> {
        let home = s.home.clone();
        api::db(s,move|db|{
            let a=store::account(db,"claude",&id)?.filter(|a|a["status"]=="active").ok_or_else(||api::bad("Account unavailable"))?;
            let t=store::tokens(db,&home,"claude",&id)?.unwrap_or_default();
            Ok((t["accessToken"].as_str().ok_or_else(||api::bad("Account login unavailable"))?.to_owned(),json!({"type":"account_retry","reason":"Token refreshed","accountId":id,"accountLabel":a["label"].as_str().or(a["email"].as_str()).unwrap_or("Unknown")})))
        }).await
    }
    super::oauth::refresh_if_current(s.clone(), id.clone(), true, Some(old)).await?;
    read(s, id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

    fn assistant(text: &str) -> Value {
        json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}})
    }

    fn result(errors: &[&str]) -> Value {
        json!({"type":"result","subtype":"error_during_execution","errors":errors})
    }

    #[test]
    fn cooldowns_double_per_refusal_up_to_thirty_minutes() {
        assert_eq!([1, 2, 3, 11, 12].map(|n| backoff(1, n)), [1, 2, 4, 1024, 1800]);
        assert_eq!([1, 2, 3, 4].map(|n| backoff(300, n)), [300, 600, 1200, 1800]);
        let counts = RetryCounts::default();
        assert_eq!([counts.bump("a"), counts.bump("a"), counts.bump("b")], [1, 2, 1]);
        counts.reset("a");
        assert_eq!(counts.bump("a"), 1);
    }

    #[test]
    fn result_errors_read_as_the_reference_reads_them() {
        // The reference's detectResultErrorCode: 429 for these, 401 for the next group.
        for text in ["API Error: 429 rate limited", "Rate limit exceeded", "Overloaded", "You've hit your session limit"] {
            assert!(matches!(classify(&result(&[text])), Some(Failure::Transient)), "{text}");
        }
        for text in ["API Error: 401 Unauthorized", "Invalid API key"] {
            assert!(matches!(classify(&result(&[text])), Some(Failure::Auth)), "{text}");
        }
        // With no `errors`, the `error` field is read instead.
        let bare = json!({"type":"result","subtype":"error_during_execution","errors":[],"error":"429"});
        assert!(matches!(classify(&bare), Some(Failure::Transient)));
        assert!(classify(&result(&["tool failed"])).is_none());
        // Only error_during_execution results count.
        assert!(classify(&json!({"type":"result","subtype":"success","errors":["429"]})).is_none());
    }

    #[test]
    fn an_image_refusal_is_only_the_cli_error_record_with_the_image_wording() {
        let refusal = |flag: Value, error: Value, text: &str| {
            json!({"type":"assistant","isApiErrorMessage":flag,"error":error,"message":{"content":[{"type":"text","text":text}]}})
        };
        let big = "An image in the conversation exceeds the dimension limit for many-image requests (2000px). Start a new session with fewer images.";
        // Both phrasings in use, with or without a code (the API reports it as invalid_request).
        assert!(is_image_limit_rejection(&refusal(json!(true), json!("invalid_request"), big)));
        assert!(is_image_limit_rejection(&refusal(json!(true), Value::Null, "The image could not be processed and was removed.")));
        assert!(is_image_limit_rejection(&refusal(json!(true), json!("invalid_request"), "Image too large: 12 MB")));
        assert!(is_image_limit_rejection(&refusal(json!(true), json!("invalid_request"), "Try again with fewer images")));
        // Prose about an image is not a refusal: only the synthetic error record carries `isApiErrorMessage`.
        assert!(!is_image_limit_rejection(&refusal(Value::Null, Value::Null, big)));
        assert!(!is_image_limit_rejection(&refusal(json!(false), Value::Null, big)));
        // Other API errors keep their own path, and an error with no text or no content is not one.
        assert!(!is_image_limit_rejection(&refusal(json!(true), json!("billing_error"), "Credit balance is too low")));
        assert!(!is_image_limit_rejection(&refusal(json!(true), json!("invalid_request"), "")));
        assert!(!is_image_limit_rejection(&json!({"type":"assistant","isApiErrorMessage":true,"error":"invalid_request"})));
        // The text blocks are read together, as TS joins them.
        let split = json!({"type":"assistant","isApiErrorMessage":true,"message":{"content":[{"type":"text","text":"image "},{"type":"tool_use"},{"type":"text","text":"is too large"}]}});
        assert!(is_image_limit_rejection(&split));
    }

    #[test]
    fn assistant_errors_pick_switch_or_wait() {
        let flagged = |error: &str| json!({"type":"assistant","error":error,"message":{"content":[]}});
        assert!(matches!(classify(&flagged("rate_limit")), Some(Failure::Transient)));
        assert!(matches!(classify(&flagged("authentication_failed")), Some(Failure::Auth)));
        assert!(matches!(classify(&flagged("server_error")), Some(Failure::Overloaded)));
        assert!(matches!(classify(&assistant("Failed to authenticate. API Error: 401 x")), Some(Failure::Auth)));
        assert!(matches!(classify(&assistant("API Error: 529 Overloaded")), Some(Failure::Overloaded)));
        // A limit with no reset time is a rate limit; with one, a usage limit that switches at once.
        assert!(matches!(classify(&assistant("You've hit your limit")), Some(Failure::Transient)));
        assert!(matches!(classify(&assistant("You've hit your session limit · resets at 10:10am")), Some(Failure::Limit(..))));
    }

    /// ppm/206, the frames of CLI 2.1.354: an image it removed itself, then the same words when it gives up.
    #[test]
    fn an_image_the_cli_removed_itself_is_its_to_recover_from_until_it_gives_up() {
        let words = "API Error: an image in the conversation could not be processed and was removed. Re-read the file with a different approach if you still need it.";
        let frame = |stop: &str| {
            json!({"type":"assistant","error":"invalid_request","is_api_error_message":true,"api_error":"media_removed",
                "message":{"model":"<synthetic>","stop_reason":stop,"content":[{"type":"text","text":words}]}})
        };
        assert!(image_removed_and_resumed(&frame("tool_use")));
        assert!(!image_removed_and_resumed(&frame("stop_sequence")));
        assert!(!image_removed_and_resumed(&api_error("invalid_request", "tool_use", words)));
        // PPM's own strip and retry stays out of both.
        assert!(!is_image_limit_rejection(&frame("tool_use")) && !is_image_limit_rejection(&frame("stop_sequence")));
        assert_eq!(api_error_hint("invalid_request", &frame("stop_sequence"), std::path::Path::new("/p"), false), words);
    }

    #[test]
    fn codex_refusals_name_the_switch() {
        let auth = json!({"error":{"message":"Reconnecting...","additionalDetails":"401 Unauthorized"},"willRetry":true});
        assert_eq!(codex_refusal(&auth), Some("Account signed out — switching account"));
        let limit = json!({"error":{"message":"You have hit your usage limit. Try again in 3 minutes"}});
        assert_eq!(codex_refusal(&limit), Some("Usage limit reached — switching account"));
        // The limit wording is read from the headline only, as the reference does.
        let detail_only = json!({"error":{"message":"stream error","additionalDetails":"hit your usage limit"}});
        assert_eq!(codex_refusal(&detail_only), None);
        assert_eq!(codex_refusal(&json!({"error":{"message":"stream disconnected"}})), None);
    }

    #[test]
    fn reset_uses_next_local_occurrence() {
        for (label, hour) in [("12am", 0), ("12pm", 12), ("3:15PM", 15)] {
            let before = Local::now();
            let Some(Failure::Limit(raw, Some(at))) = classify(&assistant(&format!(
                "You hit your session limit; resets at {label}"
            ))) else {
                panic!("missing reset for {label}")
            };
            assert_eq!(raw, label);
            let reset = Local.timestamp_opt(at, 0).unwrap();
            assert_eq!(reset.hour(), hour);
            assert_eq!(reset.minute(), if hour == 15 { 15 } else { 0 });
            assert!(reset > before && reset - before <= chrono::Duration::hours(25));
        }
        assert!(matches!(
            classify(&assistant("hit your limit resets 29:80")),
            Some(Failure::Limit(_, None))
        ));
        assert!(classify(&assistant("file size limit reached")).is_none());
    }

    /// The refusal the API sent on 15/12 (ppm/339), as the CLI's synthetic record carries it.
    fn spend_refusal(reset: &str) -> Value {
        api_error("rate_limit", "stop_sequence", &format!(
            "You've hit your org's monthly spend limit · ask your admin to raise it at https://claude.ai/admin-settings/usage · your weekly limit resets {reset} (Asia/Ho_Chi_Minh)"
        ))
    }

    #[test]
    fn a_spend_limit_holds_the_account_until_its_reset_instead_of_a_rate_limit_retry() {
        let before = Local::now();
        let Some(Failure::Limit(label, Some(at))) = classify(&spend_refusal("Dec 17, 4pm")) else {
            panic!("a spend limit is a hold, not a rate limit")
        };
        assert_eq!(label, "Dec 17, 4pm");
        let reset = Local.timestamp_opt(at, 0).unwrap();
        use chrono::Datelike;
        assert_eq!((reset.month(), reset.day(), reset.hour(), reset.minute()), (12, 17, 16, 0));
        assert!(reset > before && reset - before <= chrono::Duration::days(366));
        // A time with no date is read as today's or tomorrow's.
        let Some(Failure::Limit(_, Some(at))) = classify(&spend_refusal("9pm")) else { panic!("9pm") };
        assert_eq!(Local.timestamp_opt(at, 0).unwrap().hour(), 21);
        // No reset at all still holds (an hour, `update_cooldown`), never a per-turn retry.
        assert!(matches!(classify(&api_error("rate_limit", "", "You've hit your org's monthly spend limit")), Some(Failure::Limit(_, None))));
        assert_eq!(hold_reason(&spend_refusal("9pm")), "The organisation's spend limit is reached (an admin can raise it)");
        assert_eq!(hold_reason(&assistant("You've hit your session limit · resets at 10:10am")), "Usage limit reached");
        // A plain rate limit keeps its retry, and a reply that only talks about spend limits is not a refusal at all.
        assert!(matches!(classify(&api_error("rate_limit", "", "Rate limited")), Some(Failure::Transient)));
        assert!(classify(&assistant("The org spend limit explains the four copies.")).is_none());
    }

    fn api_error(code: &str, stop: &str, text: &str) -> Value {
        json!({"type":"assistant","error":code,"isApiErrorMessage":true,
               "message":{"stop_reason":stop,"content":[{"type":"text","text":text}]}})
    }

    #[test]
    fn an_api_error_is_shown_as_ts_shows_it() {
        let cwd = std::path::Path::new("/work/app");
        // A refusal says what the CLI wrote, whatever its code.
        let refusal = api_error("invalid_request", "refusal", "Claude Code is unable to respond to this request.");
        assert_eq!(api_error_hint("invalid_request", &refusal, cwd, false), "Claude Code is unable to respond to this request.");
        // Not a refusal: the code's hint, not the text.
        let billing = api_error("billing_error", "stop_sequence", "Credit balance is too low");
        assert_eq!(api_error_hint("billing_error", &billing, cwd, false), "Billing error on this account. Check your subscription status.");
        assert_eq!(api_error_hint("invalid_request", &billing, cwd, false), "Invalid request sent to the API.");
        assert_eq!(api_error_hint("rate_limit", &billing, cwd, false), "Rate limited by the API. Retried 3 times without success.");
        assert_eq!(api_error_hint("image_limit", &billing, cwd, false), "API error: image_limit");
        let unknown = api_error_hint("unknown", &billing, cwd, false);
        assert!(unknown.starts_with("API error in project \"/work/app\". Debug:\n1. Run: `cd /work/app && claude -p \"hi\"`"), "{unknown}");
        // A refused image keeps the API's words: the image is the cause, and TS's strip-and-retry is not ported (G20).
        let image = api_error("invalid_request", "stop_sequence", "messages.3.content.1.image.source.base64: image exceeds 5 MB maximum: 6291456 bytes > 5242880 bytes. The image is too large");
        assert_eq!(api_error_hint("invalid_request", &image, cwd, false), image["message"]["content"][0]["text"].as_str().unwrap());
        // A refusal with no text falls back to the code's hint.
        assert_eq!(api_error_hint("invalid_request", &api_error("invalid_request", "refusal", ""), cwd, false), "Invalid request sent to the API.");
    }

    #[test]
    fn autocompact_thrashing_keeps_the_cli_s_own_words() {
        // The CLI stops a turn whose context refills right after every compaction with this text (seen on Opus 5.6,
        // 23/12/2026); "Invalid request sent to the API." told the user nothing about the cause or what to do.
        let cwd = std::path::Path::new("/work/app");
        let said = "Autocompact is thrashing: the context refilled to the limit within 3 turns of the previous compact, 3 times in a row. A file being read or a tool output is likely too large for the context window. Try reading in smaller chunks, or use /clear to start fresh.";
        for code in ["invalid_request", "unknown"] {
            let frame = api_error(code, "stop_sequence", said);
            assert_eq!(api_error_hint(code, &frame, cwd, false), said, "{code}");
        }
        // Only the CLI's own error record counts: a chat that merely quotes the words keeps the code's hint.
        let quoted = json!({"type":"assistant","error":"invalid_request","message":{"stop_reason":"stop_sequence","content":[{"type":"text","text":said}]}});
        assert_eq!(api_error_hint("invalid_request", &quoted, cwd, false), "Invalid request sent to the API.");
    }

    /// An account without long-context access refusing a `[1m]` request is no rate limit: as one it cooled the whole
    /// pool down, account after account, each refusing the same request (review S1, 23/12/2026).
    #[test]
    fn a_long_context_refusal_is_its_own_failure_not_a_rate_limit() {
        // The CLI's error record for the headerless 429 (`extra-usage-required`, code `rate_limit`), as the CLI writes it
        // and with the API's JSON body it may carry.
        // Every phrasing CLI 2.1.357 carries: the API's two (a subscription's, and an API key's or a login the CLI does
        // not count as a subscriber's, which passes through unchanged), the CLI's rewrite of either, and its own line.
        for text in [
            "Usage credits are required for long context requests.",
            "API Error: 429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"Usage credits are required for long context requests.\"}}",
            "Usage credits required for 1M context",
            "Extra usage is required for long context requests.",
            "API Error: 429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"Extra usage is required for long context requests.\"}}",
            "1M context is not available for your account",
        ] {
            assert!(matches!(classify(&api_error("rate_limit", "stop_sequence", text)), Some(Failure::LongContext)), "{text}");
        }
        // The 400 for a subscription the long-context beta is not open to.
        let beta = api_error("invalid_request", "stop_sequence", "API Error: 400 The long context beta is not yet available for this subscription.");
        assert!(matches!(classify(&beta), Some(Failure::LongContext)));
        // The same words at the end of a failed run.
        assert!(matches!(classify(&result(&["Usage credits are required for long context requests."])), Some(Failure::LongContext)));
        // A real rate limit is still one, and a reply that only talks about long context is no error at all.
        assert!(matches!(classify(&api_error("rate_limit", "stop_sequence", "Rate limited")), Some(Failure::Transient)));
        assert!(classify(&assistant("Usage credits are required for long context requests, the docs say.")).is_none());
    }

    #[test]
    fn an_account_without_long_context_is_kept_off_1m_for_a_while() {
        let id = "acct-no-1m-test";
        assert!(!no_long_context(id));
        mark_no_long_context(id);
        assert!(no_long_context(id));
        assert!(!no_long_context("acct-other-test"), "only that account");
        // Past its time the account is tried with 1M again.
        NO_LONG_CONTEXT.lock().unwrap().insert(id.to_owned(), chrono::Utc::now().timestamp() - 1);
        assert!(!no_long_context(id));
    }

    #[test]
    fn a_signed_out_cli_is_named_only_on_its_own_sign_in() {
        let cwd = std::path::Path::new("/work/app");
        let asked = api_error("authentication_failed", "stop_sequence", "Not logged in ·  Please run /login");
        assert_eq!(
            api_error_hint("authentication_failed", &asked, cwd, true),
            "Claude Code on this computer is signed out.\nClaude said: “Not logged in · Please run /login”. Add an account in Settings → Accounts, or run `claude auth login` on the computer running PPM, then press Continue."
        );
        // With a PPM account or token the CLI's sign-in is not the one at fault.
        assert_eq!(api_error_hint("authentication_failed", &asked, cwd, false), "API authentication failed. Check your account credentials in Settings → Accounts.");
        let other = api_error("authentication_failed", "stop_sequence", "Invalid API key");
        assert_eq!(api_error_hint("authentication_failed", &other, cwd, true), "API authentication failed. Check your account credentials in Settings → Accounts.");
    }
}
