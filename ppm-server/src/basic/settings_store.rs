//! One setting as a JSON value in the `settings` table, and the `settings:changed` news every write to a section sends.
use crate::Server;
use axum::http::HeaderMap;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

pub fn get(c: &Connection, key: &str) -> rusqlite::Result<Option<Value>> {
    let raw: Option<String> = c.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0)).optional()?;
    Ok(raw.and_then(|t| serde_json::from_str(&t).ok()))
}

pub fn put(c: &Connection, key: &str, value: &Value) -> rusqlite::Result<()> {
    c.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", rusqlite::params![key, value.to_string()])?;
    Ok(())
}

/// `settings:changed {section}` on `/ws/global`, naming the page that wrote (its `x-ppm-settings-client` header) so it can skip its own echo.
pub fn announce(s: &Server, headers: &HeaderMap, section: &str) {
    let mut event = json!({ "type": "settings:changed", "section": section });
    let client = headers.get("x-ppm-settings-client").and_then(|v| v.to_str().ok()).filter(|v| (8..=64).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    if let Some(id) = client {
        event["clientId"] = json!(id);
    }
    let _ = s.events.send(event.to_string());
}
