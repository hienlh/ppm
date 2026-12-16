//! A manual cooldown exception is consumed persistently once per elapsed reset.
use crate::{api, basic::settings_store};
use rusqlite::Connection;
use serde_json::json;

pub(super) fn available(db: &Connection, id: &str, now: i64) -> Result<Option<i64>, api::Failure> {
    let usage = super::claude_usage::latest(db, id)?;
    let stamp = |v: &serde_json::Value| v.as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.timestamp_millis());
    let Some(read_at) = stamp(&usage["lastFetchedAt"]) else { return Ok(None) };
    let consumed = settings_store::get(db, &format!("usage_reset_retry/{id}"))?.and_then(|v| v.as_i64()).unwrap_or(0);
    Ok(["session", "weekly", "weeklyOpus", "weeklySonnet"].into_iter()
        .filter_map(|key| stamp(&usage[key]["resetsAt"]))
        .chain(usage["weeklyScoped"].as_array().into_iter().flatten().filter_map(|b| stamp(&b["resetsAt"])))
        .filter(|reset| *reset > read_at && *reset <= now && *reset > consumed).max())
}

/// Called under the same per-account sample lock as the subsequent provider request.
pub(super) fn take(db: &Connection, id: &str, now: i64) -> Result<bool, api::Failure> {
    let Some(reset) = available(db, id, now)? else { return Ok(false) };
    settings_store::put(db, &format!("usage_reset_retry/{id}"), &json!(reset))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn usage_reset_retry_once_per_elapsed_reset_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scratch.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT); CREATE TABLE managed_usage(id INTEGER PRIMARY KEY,account_id TEXT,usage TEXT);").unwrap();
        let usage = json!({"lastFetchedAt":"2026-12-16T10:00:00Z","weekly":{"resetsAt":"2026-12-16T11:00:00Z"}});
        db.execute("INSERT INTO managed_usage(account_id,usage) VALUES (?,?)", ["test", &usage.to_string()]).unwrap();
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-16T11:00:00Z").unwrap().timestamp_millis();
        assert!(!take(&db,"test",at-1).unwrap());
        assert!(take(&db,"test",at).unwrap());
        drop(db);
        let db = Connection::open(&path).unwrap();
        assert!(!take(&db,"test",at+1).unwrap());
        let fresh = json!({"lastFetchedAt":"2026-12-16T11:01:00Z","weekly":{"resetsAt":"2026-12-16T11:00:00Z"}});
        db.execute("INSERT INTO managed_usage(account_id,usage) VALUES (?,?)", ["fresh", &fresh.to_string()]).unwrap();
        assert!(!take(&db,"fresh",at+120_000).unwrap());
    }
}
