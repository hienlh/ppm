//! Durable provider refusals, independent of optional local usage caps and of false credits on healthy turns.
use crate::{api, Server};
use rusqlite::Connection;
use serde_json::{json, Value};
use super::{store, codex_usage_cache};
#[cfg(test)]
#[path = "codex_credit_tests.rs"]
mod tests;

pub(crate) fn depletion(value: &Value) -> Option<&'static str> {
    if value["rateLimitReachedType"].as_str().is_some_and(|s| s.ends_with("credits_depleted")) {
        return Some("Workspace credits depleted");
    }
    if value["rateLimitReachedType"] == "usage_limit_exceeded" || value["codexErrorInfo"] == "usageLimitExceeded" || value["codexErrorInfo"] == "usage_limit_exceeded" || value["codex_error_info"] == "usage_limit_exceeded"
        || value["code"] == "usage_limit_exceeded" || value["message"].as_str().is_some_and(|s| s.contains("workspace is out of credits")) {
        return Some("Codex usage depleted");
    }
    for key in ["error", "turn", "rateLimits", "codexRateLimits"] {
        if let Some(reason) = value.get(key).and_then(depletion) { return Some(reason); }
    }
    value["rateLimitsByLimitId"].as_object().and_then(|m| m.values().find_map(depletion))
}

pub(crate) fn active(record: &Value, now: i64) -> bool {
    let hold = &record["creditHold"];
    hold.is_object() && hold["clearedAt"].is_null() && hold["until"].as_i64().is_none_or(|until| until > now)
}

/// Clearing/expiry permits a retry; cached evidence from the old incident cannot create a new one.
pub(crate) fn reading_current(account: &Value, usage: &Value, now: i64) -> bool {
    let hold=&account["creditHold"];
    let cutoff=hold["clearedAt"].as_i64().or_else(||hold["until"].as_i64().filter(|t|*t<=now));
    cutoff.is_none_or(|cutoff| usage["lastFetchedAt"].as_str().and_then(|s|s.parse::<jiff::Timestamp>().ok()).is_some_and(|t|t.as_millisecond()>cutoff*1000))
}

fn reset(usage: &Value, now: i64) -> Option<i64> {
    // A depleted included window's actual reset wins; workspace-only errors often omit it.
    let raw = &usage["codexRateLimits"];
    let buckets = std::iter::once(&raw["rateLimits"]).chain(raw["rateLimitsByLimitId"].as_object().into_iter().flat_map(|m| m.values()));
    let windows: Vec<_> = buckets.flat_map(|b| [b["primary"].clone(), b["secondary"].clone()]).collect();
    let exhausted = windows.iter().filter(|w| w["usedPercent"].as_f64().is_some_and(|p| p >= 100.0))
        .filter_map(|w| w["resetsAt"].as_i64()).filter(|t| *t > now).max();
    exhausted.or_else(|| usage["sevenDayResetsAt"].as_str().and_then(|s| s.parse::<jiff::Timestamp>().ok()).map(|t| t.as_second()).filter(|t| *t > now))
}

pub(crate) fn message(record: &Value) -> String {
    let until = record["creditHold"]["until"].as_i64().and_then(|s| jiff::Timestamp::from_second(s).ok());
    format!("Codex account held: {}. {} No allowed fallback account is available.",
        record["creditHold"]["reason"].as_str().unwrap_or("usage depleted"),
        until.map(|t| format!("Retry after {t}." )).unwrap_or_else(|| "No reset reported; clear the hold in Accounts after checking eligibility.".into()))
}

/// One metadata incident and one notice, even after dismissal/restart or repeated schedule fires.
pub(crate) fn record(db: &Connection, id: &str, session: &str, reason: &str, usage: &Value, now: i64) -> Result<Option<Value>, api::Failure> {
    let tx = db.unchecked_transaction()?;
    let db = &tx;
    let Some(mut account) = store::account(db, "codex", id)? else { return Ok(None) };
    if active(&account, now) { return Ok(None); }
    let card = uuid::Uuid::new_v4().to_string();
    let until = reset(usage, now);
    account["creditHold"] = json!({"incidentId":card,"reason":reason,"until":until,"at":now});
    store::update(db, "codex", &account)?;
    let title = "Codex account held";
    let project = super::codex_fallback::project(db, session)?;
    let label = account["label"].as_str().unwrap_or(id);
    let reset_text = until.and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map(|t| format!("Until {}.", t.with_timezone(&chrono::Local).format("%b %-d, %-I:%M %p %Z")))
        .unwrap_or_else(|| "Check Accounts before trying again.".into());
    let body = format!("{} · {}\nOn hold: {}. {}\nOnly approved fallback accounts can be used. Dismissing this notice keeps the hold.",
        label, project.as_deref().unwrap_or("No project"),
        if reason.contains("Workspace") { "workspace credits used up" } else { "usage limit reached" }, reset_text);
    let payload = json!({"detected":true,"projectName":project,"accountLabel":label,"accountId":id,"creditHold":account["creditHold"],"settingsUrl":"/?openSettings=accounts"});
    db.execute("INSERT INTO assistant_cards(id,kind,session_id,title,body,status,payload_json,wake,created_at,updated_at) VALUES(?1,'failed',?2,?3,?4,'open',?5,'none',?6,?6)",
        rusqlite::params![card,session,title,body,payload.to_string(),now*1000])?;
    let card = crate::assistant::card_store::read(db, &card)?;
    tx.commit()?;
    Ok(card)
}

pub(crate) async fn observe(s: &Server, id: &str, session: &str, event: &Value) -> Result<bool, api::Failure> {
    let Some(reason) = depletion(event) else { return Ok(false) };
    let (id,session) = (id.to_owned(),session.to_owned());
    let card = api::db(s.clone(), move |db| {
        let usage = codex_usage_cache::stored(db, &id)?;
        record(db, &id, &session, reason, &usage, chrono::Utc::now().timestamp())
    }).await?;
    if let Some(card) = card { crate::assistant::card_store::announce(s, &card, false, "created").await; }
    Ok(true)
}

pub(crate) fn clear(db: &Connection, id: &str, now: i64) -> Result<Value, api::Failure> {
    let tx = db.unchecked_transaction()?;
    let db = &tx;
    let mut account = store::account(db, "codex", id)?.ok_or_else(|| api::bad("Account not found"))?;
    if account["creditHold"].is_object() {
        account["creditHold"]["clearedAt"] = json!(now);
        let card = account["creditHold"]["incidentId"].as_str().unwrap_or("");
        db.execute("UPDATE assistant_cards SET status='resolved',updated_at=?2 WHERE id=?1 AND status='open'", rusqlite::params![card,now*1000])?;
        store::update(db, "codex", &account)?;
    }
    tx.commit()?;
    Ok(account)
}
