//! Settings, access checks, public-tunnel detection, and single-use nonces for `/api/web-browser`
//! and `/ws/web-browser` (`web-browser-settings.ts`, `web-browser-access.ts`, `web-browser-flag.ts`,
//! `tunnel-request-guard.ts`).
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Ceiling of the Auto picture mode. Chrome renders up to 60; the viewer's acks still pace it down
/// on a slower link (ppm/90).
pub const AUTO_FPS_CAP: i64 = 60;
/// JPEG quality of the Auto picture mode, whatever `jpeg_quality` holds: 55 smeared text. Auto owns
/// quality as it owns the pace; the fixed presets keep their own (ppm/90).
pub const AUTO_JPEG_QUALITY: i64 = 72;
const NONCE_TTL: Duration = Duration::from_secs(30);

const PUBLIC_HEADERS: [&str; 6] = [
    "forwarded",
    "via",
    "x-real-ip",
    "true-client-ip",
    "cdn-loop",
    "tailscale-funnel-request",
];
const PUBLIC_PREFIXES: [&str; 2] = ["x-forwarded-", "cf-"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebBrowserSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    pub max_tabs: i64,
    pub idle_stop_minutes: i64,
    pub auto_fps: bool,
    pub fps_cap: i64,
    pub jpeg_quality: i64,
    pub allow_localhost: bool,
    pub allow_lan: bool,
    pub allow_public_tunnel: bool,
    pub audio: bool,
    pub ai_control: bool,
    /// Chats may use the browser with no card (ppm/541). Off unless the user turns it on: it is theirs, not PPM's default.
    pub ai_without_asking: bool,
    pub browser_path: Option<String>,
}

impl Default for WebBrowserSettings {
    fn default() -> Self {
        Self {
            enabled: None,
            max_tabs: 4,
            idle_stop_minutes: 10,
            auto_fps: true,
            fps_cap: 12,
            jpeg_quality: 55,
            allow_localhost: true,
            allow_lan: true,
            allow_public_tunnel: true,
            audio: true,
            ai_control: true,
            ai_without_asking: false,
            browser_path: None,
        }
    }
}

impl WebBrowserSettings {
    pub fn stream_fps_cap(&self) -> i64 {
        if self.auto_fps {
            AUTO_FPS_CAP
        } else {
            self.fps_cap
        }
    }

    pub fn stream_jpeg_quality(&self) -> i64 {
        if self.auto_fps {
            AUTO_JPEG_QUALITY
        } else {
            self.jpeg_quality
        }
    }

    pub fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("maxTabs".into(), json!(self.max_tabs));
        obj.insert("idleStopMinutes".into(), json!(self.idle_stop_minutes));
        obj.insert("autoFps".into(), json!(self.auto_fps));
        obj.insert("fpsCap".into(), json!(self.fps_cap));
        obj.insert("jpegQuality".into(), json!(self.jpeg_quality));
        obj.insert("allowLocalhost".into(), json!(self.allow_localhost));
        obj.insert("allowLan".into(), json!(self.allow_lan));
        obj.insert("allowPublicTunnel".into(), json!(self.allow_public_tunnel));
        obj.insert("audio".into(), json!(self.audio));
        obj.insert("aiControl".into(), json!(self.ai_control));
        obj.insert("aiWithoutAsking".into(), json!(self.ai_without_asking));
        obj.insert("browserPath".into(), json!(self.browser_path));
        if let Some(enabled) = self.enabled {
            obj.insert("enabled".into(), json!(enabled));
        }
        Value::Object(obj)
    }
}

fn clamp_int(v: Option<&Value>, min: i64, max: i64, fallback: i64) -> i64 {
    let Some(n) = v.and_then(Value::as_f64).filter(|n| n.is_finite()) else {
        return fallback;
    };
    let rounded = n.round() as i64;
    rounded.clamp(min, max)
}

fn opt_bool(v: Option<&Value>, fallback: bool) -> bool {
    v.and_then(Value::as_bool).unwrap_or(fallback)
}

pub fn parse_settings(raw: &Value) -> WebBrowserSettings {
    let d = WebBrowserSettings::default();
    let Some(obj) = raw.as_object() else {
        return d;
    };
    let browser_path = obj
        .get("browserPath")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 1024)
        .map(str::to_owned);
    WebBrowserSettings {
        enabled: obj.get("enabled").and_then(Value::as_bool),
        max_tabs: clamp_int(obj.get("maxTabs"), 1, 8, d.max_tabs),
        idle_stop_minutes: clamp_int(obj.get("idleStopMinutes"), 2, 120, d.idle_stop_minutes),
        auto_fps: opt_bool(obj.get("autoFps"), d.auto_fps),
        fps_cap: clamp_int(obj.get("fpsCap"), 5, 30, d.fps_cap),
        jpeg_quality: clamp_int(obj.get("jpegQuality"), 30, 85, d.jpeg_quality),
        allow_localhost: opt_bool(obj.get("allowLocalhost"), d.allow_localhost),
        allow_lan: opt_bool(obj.get("allowLan"), d.allow_lan),
        allow_public_tunnel: opt_bool(obj.get("allowPublicTunnel"), d.allow_public_tunnel),
        audio: opt_bool(obj.get("audio"), d.audio),
        ai_control: opt_bool(obj.get("aiControl"), d.ai_control),
        ai_without_asking: opt_bool(obj.get("aiWithoutAsking"), d.ai_without_asking),
        browser_path,
    }
}

pub fn is_allowed_by_env_value(raw: Option<&str>) -> bool {
    let v = raw.map(|s| s.trim().to_ascii_lowercase());
    !matches!(v.as_deref(), Some("0" | "false"))
}

pub fn is_allowed_by_env() -> bool {
    is_allowed_by_env_value(std::env::var("WEB_BROWSER_ENABLED").ok().as_deref())
}

pub fn host_name(host: Option<&str>) -> String {
    let trimmed = host.unwrap_or("").trim().to_ascii_lowercase();
    if trimmed.starts_with('[') {
        if let Some(end) = trimmed.find(']') {
            return trimmed[..=end].to_string();
        }
        return trimmed;
    }
    match trimmed.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            h.to_string()
        }
        _ => trimmed,
    }
}

pub fn is_tailnet_serve_request(headers: &HeaderMap, host: Option<&str>) -> bool {
    if headers.contains_key("tailscale-funnel-request") {
        return false;
    }
    if headers.keys().any(|k| {
        let lower = k.as_str().to_ascii_lowercase();
        lower.starts_with("cf-") || lower == "cdn-loop"
    }) {
        return false;
    }
    headers.contains_key("tailscale-user-login") && host_name(host).ends_with(".ts.net")
}

pub fn is_public_tunnel_request(
    headers: &HeaderMap,
    host: Option<&str>,
    public_hosts: &[String],
) -> bool {
    let wanted = host.map(|h| h.trim().to_ascii_lowercase()).unwrap_or_default();
    if !wanted.is_empty()
        && public_hosts
            .iter()
            .any(|h| h.trim().to_ascii_lowercase() == wanted)
    {
        return true;
    }
    if is_tailnet_serve_request(headers, host) {
        return false;
    }
    headers.keys().any(|k| {
        let lower = k.as_str().to_ascii_lowercase();
        PUBLIC_HEADERS.contains(&lower.as_str())
            || PUBLIC_PREFIXES.iter().any(|p| lower.starts_with(p))
    })
}

/// Forwarded public host names from `status.json` + `share_host` setting (`getForwardedShareHosts`).
pub fn forwarded_public_hosts(home: &Path, share_host: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_url = |v: &Value| {
        if let Some(s) = v.as_str() {
            if let Ok(u) = url::Url::parse(s) {
                if let Some(h) = u.host_str() {
                    let host = match u.port() {
                        Some(p) => format!("{h}:{p}"),
                        None => h.to_string(),
                    };
                    if !out.contains(&host) {
                        out.push(host);
                    }
                }
            }
        }
    };
    let status = crate::network::supervisor_state::read_status(home);
    push_url(&status["shareUrl"]);
    push_url(&status["shareHostUrl"]);
    if let Some(h) = share_host["hostname"].as_str().filter(|s| !s.is_empty()) {
        let h = h.to_ascii_lowercase();
        if !out.contains(&h) {
            out.push(h);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessRefusal {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: &'static str,
}

pub fn check_access(
    headers: &HeaderMap,
    request_host: Option<&str>,
    auth_enabled: bool,
    settings: &WebBrowserSettings,
    public_hosts: &[String],
    require_enabled: bool,
) -> Option<AccessRefusal> {
    if !is_allowed_by_env() {
        return Some(AccessRefusal {
            status: StatusCode::NOT_FOUND,
            code: "disabled",
            message: "the web browser is disabled on this host (WEB_BROWSER_ENABLED=0)",
        });
    }
    if !auth_enabled {
        return Some(AccessRefusal {
            status: StatusCode::FORBIDDEN,
            code: "auth-required",
            message: "the web browser requires PPM authentication to be enabled",
        });
    }
    if require_enabled && settings.enabled != Some(true) {
        return Some(AccessRefusal {
            status: StatusCode::FORBIDDEN,
            code: "disabled",
            message: "the web browser is turned off in Settings",
        });
    }
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) {
        let origin_host = url::Url::parse(origin)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()));
        let req_host = {
            let h = host_name(request_host);
            if h.is_empty() {
                None
            } else {
                Some(h)
            }
        };
        if origin_host.is_none() || req_host.is_none() || origin_host != req_host {
            return Some(AccessRefusal {
                status: StatusCode::FORBIDDEN,
                code: "cross-origin",
                message: "cross-origin request rejected",
            });
        }
    }
    if !settings.allow_public_tunnel
        && is_public_tunnel_request(headers, request_host, public_hosts)
    {
        return Some(AccessRefusal {
            status: StatusCode::FORBIDDEN,
            code: "public-access",
            message: "the web browser is turned off for public links in Settings",
        });
    }
    None
}

#[derive(Default)]
pub struct NonceStore {
    inner: Mutex<HashMap<String, Instant>>,
}

impl NonceStore {
    pub fn mint(&self) -> String {
        let mut map = self.inner.lock().unwrap();
        let now = Instant::now();
        map.retain(|_, at| now.saturating_duration_since(*at) <= NONCE_TTL);
        let nonce = uuid::Uuid::new_v4().to_string();
        map.insert(nonce.clone(), now);
        nonce
    }

    pub fn consume(&self, nonce: &str) -> bool {
        let mut map = self.inner.lock().unwrap();
        let Some(at) = map.remove(nonce) else {
            return false;
        };
        Instant::now().saturating_duration_since(at) <= NONCE_TTL
    }
}
