//! Notifications: settings, the in-app feed, ntfy, Telegram alerts, Web Push, Firebase push for the Android
//! app, and the dispatcher that fans an event out to them.
pub(crate) mod chat_notify;
pub(crate) mod connect;
pub(crate) mod dispatcher;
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
use std::sync::atomic::{AtomicU16, Ordering};

static BOUND_PORT: AtomicU16 = AtomicU16::new(0);

/// Records the server's public listening port (or bound port when unproxied) so localhost
/// fallback links in notifications and Telegram point at the real port instead of 8303.
pub(crate) fn set_port(port: u16) {
    BOUND_PORT.store(port, Ordering::Relaxed);
}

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

fn resolve_port(bound: u16, public_env: Option<&str>, rs_env: Option<&str>) -> u16 {
    if bound != 0 {
        return bound;
    }
    public_env
        .and_then(|v| v.parse().ok())
        .filter(|&p| p != 0)
        .or_else(|| rs_env.and_then(|v| v.parse().ok()).filter(|&p| p != 0))
        .unwrap_or(8303)
}

/// The port this server listens on, for the localhost fallback link back into PPM.
pub(crate) fn port() -> u16 {
    resolve_port(
        BOUND_PORT.load(Ordering::Relaxed),
        std::env::var("PPM_PUBLIC_PORT").ok().as_deref(),
        std::env::var("PPM_RS_PORT").ok().as_deref(),
    )
}

/// The best public base URL back into PPM: active tunnel URL, else active Tailscale Service URL, else `None` (caller falls back to localhost).
pub(crate) async fn public_base_url(s: &crate::Server) -> Option<String> {
    if let Some(url) = s.network.tunnel_service.get_tunnel_url(&s.home) {
        return Some(url);
    }
    crate::network::tailscale::active_service_url(s).await
}

/// Non-blocking origin for links built inside synchronous callbacks (`ppmLinkBase`): active tunnel
/// URL immediately, else the last cached Tailscale Service URL (refreshed in the background every
/// 5 minutes), else `http://localhost:<port>`.
pub(crate) fn cached_link_base(s: &crate::Server) -> String {
    use std::{
        collections::HashMap,
        path::PathBuf,
        sync::{Mutex, OnceLock},
        time::{Duration, Instant},
    };
    const TTL: Duration = Duration::from_secs(5 * 60);
    struct Entry {
        at: Option<Instant>,
        url: Option<String>,
        refreshing: bool,
    }
    static TS_CACHE: OnceLock<Mutex<HashMap<PathBuf, Entry>>> = OnceLock::new();

    if let Some(url) = s.network.tunnel_service.get_tunnel_url(&s.home) {
        let trimmed = url.trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }

    let home = (*s.home).clone();
    let cache = TS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let (cached_url, should_refresh) = {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(home.clone()).or_insert(Entry {
            at: None,
            url: None,
            refreshing: false,
        });
        let stale = entry.at.is_none_or(|t| t.elapsed() >= TTL);
        let start = stale && !entry.refreshing;
        if start {
            entry.refreshing = true;
        }
        (entry.url.clone(), start)
    };
    if should_refresh {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let server = s.clone();
            handle.spawn(async move {
                let ts_url = crate::network::tailscale::active_service_url(&server)
                    .await
                    .map(|u| u.trim_end_matches('/').to_owned())
                    .filter(|u| !u.is_empty());
                let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                guard.insert(
                    home,
                    Entry {
                        at: Some(Instant::now()),
                        url: ts_url,
                        refreshing: false,
                    },
                );
            });
        } else {
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get_mut(&home) {
                entry.refreshing = false;
            }
        }
    }
    cached_url.unwrap_or_else(|| format!("http://localhost:{}", port()))
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
mod port_tests {
    use super::*;

    #[test]
    fn resolve_port_prefers_bound_then_public_then_rs_then_8303() {
        assert_eq!(resolve_port(3210, Some("9999"), Some("8333")), 3210);
        assert_eq!(resolve_port(0, Some("3210"), Some("8333")), 3210);
        assert_eq!(resolve_port(0, Some("0"), Some("8333")), 8333);
        assert_eq!(resolve_port(0, None, Some("8333")), 8333);
        assert_eq!(resolve_port(0, None, None), 8303);
    }
}
