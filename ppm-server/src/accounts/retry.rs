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

pub(crate) enum Failure {
    Auth,
    Transient,
    Overloaded,
    Limit(String, Option<i64>),
}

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

pub(crate) async fn codex_rejection(
    s: &Server,
    id: &str,
    p: &Value,
) -> Result<Option<String>, api::Failure> {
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

fn parse_reset(text: &str) -> Option<(String, Option<i64>)> {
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

pub(crate) async fn rate_limited(s: Server, id: String, prior: usize) -> Result<(), api::Failure> {
    let end = chrono::Utc::now().timestamp() + (1_i64 << prior.min(11)).min(1800);
    update_cooldown(s, id, Some(end), false).await
}

pub(crate) async fn auth_failed(s:Server,id:String)->Result<(),api::Failure>{
    update_cooldown(s,id,Some(chrono::Utc::now().timestamp()+300),false).await
}

pub(crate) async fn park(s: Server, id: String, until: Option<i64>) -> Result<(), api::Failure> {
    update_cooldown(s, id, until, true).await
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
}
