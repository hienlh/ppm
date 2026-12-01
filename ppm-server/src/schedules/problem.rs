//! What the Schedules window's red dot is for (`schedule-attention.ts`): only the key of the
//! current problem is needed here, to refuse a Dismiss that names a problem that has since changed.
use serde_json::Value;

const WAITING_TOO_LONG_MS: i64 = 10 * 60_000;

/// `parseStamp`: SQLite's own `YYYY-MM-DD HH:MM[:SS]` is UTC without a zone; ISO strings carry theirs.
fn stamp(ts: &str) -> i64 {
    let sqlite = (ts.len() == 16 || ts.len() == 19) && ts.as_bytes().get(10) == Some(&b' ');
    let text = if sqlite { format!("{}Z", ts.replacen(' ', "T", 1)) } else { ts.to_owned() };
    let text = if sqlite && ts.len() == 16 { text.replace('Z', ":00Z") } else { text };
    chrono::DateTime::parse_from_rfc3339(&text).map_or(i64::MIN, |d| d.timestamp_millis())
}

/// The key of the schedule's current problem (`scheduleProblem`), dismissed or not.
pub fn key(s: &Value, last_run: Option<&Value>, now_ms: i64) -> Option<String> {
    if s["enabled"].as_i64().unwrap_or(0) == 0 {
        return None;
    }
    if let Some(reason) = s["paused_reason"].as_str().filter(|r| !r.is_empty()) {
        return Some(format!("paused:{reason}@{}", s["updated_at"].as_str().unwrap_or("")));
    }
    if let Some(since) = s["pending_since"].as_str().filter(|p| !p.is_empty()) {
        if now_ms - stamp(since) >= WAITING_TOO_LONG_MS {
            return Some(format!("waiting:{since}"));
        }
    }
    let run = last_run?;
    let id = run["id"].as_i64().unwrap_or(0);
    if run["status"] == "running" && s["mode"] == "tick" {
        let ran = now_ms - run["started_at"].as_str().map_or(i64::MIN, stamp);
        if ran > s["timeout_ms"].as_i64().unwrap_or(0) {
            return Some(format!("stuck:{id}"));
        }
    }
    (run["status"] == "error").then(|| format!("failed:{id}"))
}
