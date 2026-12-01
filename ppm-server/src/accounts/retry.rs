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
    if !result && LIMIT.is_match(&text) {
        if let Some(c) = RESET.captures(&text) {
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
            return Some(Failure::Limit(
                c[1].trim().into(),
                at.map(|v| v.timestamp()),
            ));
        }
    }
    if frame["error"] == "rate_limit"
        || LIMIT.is_match(&text)
        || result
            && (lower.contains("429")
                || lower.contains("rate limit")
                || lower.contains("overloaded"))
    {
        return Some(Failure::Transient);
    }
    if frame["error"] == "server_error" || SERVER_ERROR.is_match(&text) {
        return Some(Failure::Overloaded);
    }
    if frame["error"] == "authentication_failed"
        || AUTH_ERROR.is_match(&text)
        || result
            && (lower.contains("401")
                || lower.contains("unauthorized")
                || lower.contains("invalid api key"))
    {
        return Some(Failure::Auth);
    }
    None
}

pub(crate) async fn park(s: Server, id: String, until: Option<i64>) -> Result<(), api::Failure> {
    api::db(s, move |db| {
        let Some(mut a) = store::account(db, "claude", &id)? else {
            return Ok(());
        };
        if a["status"] != "disabled" {
            let now = chrono::Utc::now().timestamp();
            let end = until.filter(|t| *t > now).unwrap_or(now + 3600);
            crate::basic::settings_store::put(
                db,
                &format!("claude_limit_until/{id}"),
                &json!(end),
            )?;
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
