//! Notifications: settings, the in-app feed, ntfy, Telegram alerts, Web Push, Firebase push for the Android
//! app, and the dispatcher that fans an event out to them.
pub(crate) mod chat_notify;
pub(crate) mod connect;
mod dispatcher;
pub(crate) mod feed;
pub(crate) mod format;
pub(crate) mod http;
mod ntfy;
mod push;
mod routes;
pub(crate) mod settings;
pub(crate) mod telegram;

#[allow(unused_imports)]
pub use dispatcher::{broadcast, broadcast_standalone, DetailStyle, Options, Outcome, Payload};
pub use format::{escape_html, extension_deep_link, notification_path};
pub use routes::routes;

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

/// A row of the existing `settings(key,value)` store, parsed. Absent or malformed reads as `None`.
pub(crate) fn read(db: &Connection, key: &str) -> Option<Value> {
    let raw: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    serde_json::from_str(&raw?).ok()
}

pub(crate) fn write(db: &Connection, key: &str, value: &Value) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        rusqlite::params![key, value.to_string()],
    )
    .map(|_| ())
}

pub(crate) fn device_name(db: &Connection) -> String {
    read(db, "device_name")
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "PPM".into())
}

/// The port this server listens on, for the localhost fallback link back into PPM.
pub(crate) fn port() -> u16 {
    std::env::var("PPM_RS_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8303)
}

/// The best public base URL back into PPM: active tunnel URL, else active Tailscale Service URL, else `None` (caller falls back to localhost).
pub(crate) async fn public_base_url(s: &crate::Server) -> Option<String> {
    if let Some(url) = s.network.tunnel_service.get_tunnel_url(&s.home) {
        return Some(url);
    }
    crate::network::tailscale::active_service_url(s).await
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
