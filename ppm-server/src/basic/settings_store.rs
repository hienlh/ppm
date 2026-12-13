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
    let mut all = headers.get_all("x-ppm-settings-client").iter();
    let client = match (all.next(), all.next()) {
        (Some(v), None) => v.to_str().ok().filter(|v| (8..=64).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')),
        _ => None,
    };
    if let Some(id) = client {
        event["clientId"] = json!(id);
    }
    let _ = s.events.send(event.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn announce_validates_settings_client_header_like_ts() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let mut rx = server.events.subscribe();

        let mut emit = |headers: &HeaderMap| -> Value {
            announce(&server, headers, "ai");
            serde_json::from_str(&rx.try_recv().unwrap()).unwrap()
        };

        // Missing header omits clientId.
        let ev = emit(&HeaderMap::new());
        assert_eq!(ev, json!({"type": "settings:changed", "section": "ai"}));

        // Valid lengths 8 and 64 with A-Za-z0-9-.
        for id in ["Ab12-34z".to_owned(), "a".repeat(64)] {
            let mut h = HeaderMap::new();
            h.insert("x-ppm-settings-client", HeaderValue::from_str(&id).unwrap());
            let ev = emit(&h);
            assert_eq!(ev, json!({"type": "settings:changed", "section": "ai", "clientId": id}));
        }

        // Too short (7), too long (65), invalid characters, and duplicate headers omit clientId.
        for bad in ["1234567".to_owned(), "a".repeat(65), "bad_char123".to_owned(), "has space1".to_owned()] {
            let mut h = HeaderMap::new();
            h.insert("x-ppm-settings-client", HeaderValue::from_str(&bad).unwrap());
            let ev = emit(&h);
            assert_eq!(ev, json!({"type": "settings:changed", "section": "ai"}), "bad id {bad:?}");
        }

        let mut dup = HeaderMap::new();
        dup.append("x-ppm-settings-client", HeaderValue::from_static("page-1234"));
        dup.append("x-ppm-settings-client", HeaderValue::from_static("page-5678"));
        assert_eq!(emit(&dup), json!({"type": "settings:changed", "section": "ai"}));
    }
}
