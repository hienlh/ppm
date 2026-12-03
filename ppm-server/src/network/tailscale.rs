use crate::{
    api,
    basic::settings_store,
    network::{
        named_tunnel_core::{auth_enabled, host_from_headers},
        supervisor_state::read_status,
        tailscale_cli::{is_access_denied, run_command_timeout, run_json, tailscale_binary},
        tunnel_registry::kill_process_tree,
    },
    Server,
};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};
use url::Url;

const SETTING_KEY: &str = "tailscale_service";
const DEFAULT_SERVICE_NAME: &str = "ppm";
const LOGIN_TIMEOUT_MS: u64 = 10 * 60_000;
const BACKEND_STATES: &[&str] = &[
    "NoState",
    "NeedsLogin",
    "NeedsMachineAuth",
    "Stopped",
    "Starting",
    "Running",
];

#[derive(Clone, Debug)]
pub struct TailscaleLoginSnapshot {
    pub state: String,
    pub url: Option<String>,
    pub message: Option<String>,
}

impl TailscaleLoginSnapshot {
    fn idle() -> Self {
        Self {
            state: "idle".to_owned(),
            url: None,
            message: None,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "state": self.state,
            "url": self.url,
            "message": self.message,
        })
    }
}

struct LoginSession {
    snapshot: TailscaleLoginSnapshot,
    gen_id: u64,
    pid: Option<u32>,
}

impl Default for LoginSession {
    fn default() -> Self {
        Self {
            snapshot: TailscaleLoginSnapshot::idle(),
            gen_id: 0,
            pid: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct TailscaleState {
    login: Arc<Mutex<LoginSession>>,
}

impl TailscaleState {
    pub fn snapshot(&self) -> TailscaleLoginSnapshot {
        self.login.lock().unwrap().snapshot.clone()
    }

    fn finish_gen(
        &self,
        events: &tokio::sync::broadcast::Sender<String>,
        expected_gen: Option<u64>,
        state: &str,
        message: Option<&str>,
    ) -> Option<TailscaleLoginSnapshot> {
        let snap = {
            let mut g = self.login.lock().unwrap();
            if let Some(eg) = expected_gen {
                if g.gen_id != eg {
                    return None;
                }
            } else {
                g.gen_id = g.gen_id.wrapping_add(1);
            }
            g.pid = None;
            g.snapshot = TailscaleLoginSnapshot {
                state: state.to_owned(),
                url: None,
                message: message.map(ToOwned::to_owned),
            };
            g.snapshot.clone()
        };
        announce_login(events, &snap);
        Some(snap)
    }
}

fn announce_service(events: &tokio::sync::broadcast::Sender<String>) {
    let _ = events.send(json!({ "type": "tailscale:changed" }).to_string());
}

fn announce_login(
    events: &tokio::sync::broadcast::Sender<String>,
    snap: &TailscaleLoginSnapshot,
) {
    let _ = events.send(
        json!({
            "type": "tailscale:changed",
            "login": snap.to_json(),
        })
        .to_string(),
    );
}

#[derive(Clone, Debug)]
struct ServiceSetting {
    enabled: Option<bool>,
    name: String,
    target: Option<String>,
}

#[derive(Debug)]
struct ServiceError {
    status: StatusCode,
    message: String,
    code: Option<&'static str>,
}

impl ServiceError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            code: None,
        }
    }
    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
            code: Some("conflict"),
        }
    }
    fn into_response(self) -> Response {
        let mut body = json!({ "ok": false, "error": self.message });
        if let Some(code) = self.code {
            body["code"] = json!(code);
        }
        (self.status, Json(body)).into_response()
    }
}

pub fn service_name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("Enter a name.");
    }
    if name.len() > 63 {
        return Some("Use at most 63 characters.");
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$").unwrap());
    if !re.is_match(name) {
        return Some("Use lowercase letters, digits and dashes, starting and ending with a letter or digit.");
    }
    None
}

fn service_url(name: &str, dns_suffix: Option<&str>) -> Option<String> {
    dns_suffix.map(|s| format!("https://{name}.{s}/"))
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn string_vec(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

struct ParsedStatus {
    backend_state: Option<String>,
    tailnet: Option<String>,
    dns_suffix: Option<String>,
    magic_dns: bool,
    cert_domains: Vec<String>,
    device: Option<DeviceInfo>,
    cap_map: serde_json::Map<String, Value>,
}

#[derive(Clone, Debug)]
struct DeviceInfo {
    name: String,
    dns_name: String,
    ips: Vec<String>,
    tags: Vec<String>,
}

fn parse_status(val: &Value) -> ParsedStatus {
    let self_obj = val.get("Self").and_then(|v| v.as_object());
    let tailnet_obj = val.get("CurrentTailnet").and_then(|v| v.as_object());
    let backend_state = val
        .get("BackendState")
        .and_then(|v| v.as_str())
        .filter(|s| BACKEND_STATES.contains(s))
        .map(ToOwned::to_owned);
    let dns_name = self_obj
        .and_then(|o| non_empty_str(o.get("DNSName")))
        .map(|s| s.trim_end_matches('.').to_owned())
        .unwrap_or_default();
    let device = self_obj.map(|o| {
        let name = non_empty_str(o.get("HostName"))
            .unwrap_or_else(|| dns_name.split('.').next().unwrap_or("").to_owned());
        DeviceInfo {
            name,
            dns_name: dns_name.clone(),
            ips: string_vec(o.get("TailscaleIPs")),
            tags: string_vec(o.get("Tags")),
        }
    });
    let cap_map = self_obj
        .and_then(|o| o.get("CapMap"))
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();

    ParsedStatus {
        backend_state,
        tailnet: tailnet_obj.and_then(|o| non_empty_str(o.get("Name"))),
        dns_suffix: tailnet_obj
            .and_then(|o| non_empty_str(o.get("MagicDNSSuffix")))
            .or_else(|| non_empty_str(val.get("MagicDNSSuffix"))),
        magic_dns: tailnet_obj
            .and_then(|o| o.get("MagicDNSEnabled"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        cert_domains: string_vec(val.get("CertDomains")),
        device,
        cap_map,
    }
}

struct ParsedPrefs {
    operator_user: Option<String>,
    advertise_services: Vec<String>,
}

fn parse_prefs(val: &Value) -> ParsedPrefs {
    ParsedPrefs {
        operator_user: non_empty_str(val.get("OperatorUser")),
        advertise_services: string_vec(val.get("AdvertiseServices")),
    }
}

fn is_approved_host(cap_map: &serde_json::Map<String, Value>, svc: &str) -> bool {
    let Some(entries) = cap_map.get("service-host").and_then(|v| v.as_array()) else {
        return false;
    };
    entries.iter().any(|e| {
        e.as_object()
            .and_then(|o| o.get(svc))
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
    })
}

fn is_service_visible(cap_map: &serde_json::Map<String, Value>, name: &str) -> bool {
    cap_map
        .get(&format!("services/{name}"))
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty())
}

fn service_target(serve_config: &Value, svc: &str) -> Option<String> {
    let web = serve_config
        .get("Services")?
        .get(svc)?
        .get("Web")?
        .as_object()?;
    for (host_port, site) in web {
        if !host_port.ends_with(":443") {
            continue;
        }
        if let Some(proxy) = site
            .get("Handlers")
            .and_then(|h| h.get("/"))
            .and_then(|r| r.get("Proxy"))
            .and_then(|p| p.as_str())
            .filter(|s| !s.is_empty())
        {
            return Some(proxy.to_owned());
        }
    }
    None
}

pub fn target_port(target: Option<&str>) -> Option<u16> {
    let t = target?.trim();
    if t.is_empty() {
        return None;
    }
    if t.bytes().all(|b| b.is_ascii_digit()) {
        return t.parse::<u16>().ok();
    }
    let with_scheme = if t.contains("://") {
        t.to_owned()
    } else {
        format!("http://{t}")
    };
    let parsed = Url::parse(&with_scheme).ok()?;
    let host = parsed.host_str()?;
    if host != "127.0.0.1" && host != "localhost" && host != "[::1]" && host != "::1" {
        return None;
    }
    parsed.port().or(match parsed.scheme() {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    })
}

#[derive(Clone, Debug)]
struct SetupState {
    installed: bool,
    backend_state: Option<String>,
    can_manage: Option<bool>,
    os_user: String,
    platform: String,
    tailnet: Option<String>,
    dns_suffix: Option<String>,
    magic_dns: bool,
    https_certificates: bool,
    device: Option<DeviceInfo>,
    service_name: String,
    service_url: Option<String>,
    service_defined: bool,
    service_approved: bool,
    service_advertised: bool,
    service_target: Option<String>,
    service_points_at_ppm: bool,
    enabled: bool,
    ppm_port: u16,
}

impl SetupState {
    fn current_setup_step(&self) -> Option<&'static str> {
        if !self.installed {
            return Some("install");
        }
        if self.backend_state.is_none() {
            return Some("start");
        }
        if self.can_manage == Some(false) {
            return Some("operator");
        }
        if self.backend_state.as_deref() != Some("Running") {
            return Some("sign-in");
        }
        if !self.magic_dns || !self.https_certificates {
            return Some("dns");
        }
        if self.device.as_ref().is_none_or(|d| d.tags.is_empty()) {
            return Some("tag");
        }
        if !self.service_defined {
            return Some("service");
        }
        None
    }

    fn missing_for_service(&self) -> Option<&'static str> {
        match self.current_setup_step() {
            Some("install") => Some("Install Tailscale on this machine first."),
            Some("start") => Some("Start Tailscale on this machine first."),
            Some("operator") => Some("Let PPM manage Tailscale first: run the operator command shown in Settings."),
            Some("sign-in") => Some("Sign this machine in to Tailscale first."),
            Some("dns") => Some("Turn on MagicDNS and HTTPS certificates for your tailnet first."),
            Some("tag") => Some("Tag this machine first: Tailscale only lets tagged machines host a service."),
            _ => None,
        }
    }

    fn with_ppm_state(&self, login: &TailscaleLoginSnapshot, auth_on: bool) -> Value {
        let device_json = self.device.as_ref().map(|d| {
            json!({
                "name": d.name,
                "dnsName": d.dns_name,
                "ips": d.ips,
                "tags": d.tags,
            })
        });
        json!({
            "installed": self.installed,
            "backendState": self.backend_state,
            "canManage": self.can_manage,
            "osUser": self.os_user,
            "platform": self.platform,
            "tailnet": self.tailnet,
            "dnsSuffix": self.dns_suffix,
            "magicDns": self.magic_dns,
            "httpsCertificates": self.https_certificates,
            "device": device_json,
            "service": {
                "name": self.service_name,
                "url": self.service_url,
                "defined": self.service_defined,
                "approved": self.service_approved,
                "advertised": self.service_advertised,
                "target": self.service_target,
                "pointsAtPpm": self.service_points_at_ppm,
            },
            "enabled": self.enabled,
            "ppmPort": self.ppm_port,
            "login": login.to_json(),
            "authEnabled": auth_on,
        })
    }
}

fn current_os_user() -> String {
    // Matches Bun's `os.userInfo().username` on Linux: reads `$USER`, else `"unknown"`.
    std::env::var("USER")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn current_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

fn build_setup_state(
    installed: bool,
    status: Option<&Value>,
    prefs: Option<&Value>,
    serve_config: Option<&Value>,
    service_name: &str,
    enabled: bool,
    ppm_port: u16,
    platform: &str,
    os_user: &str,
    is_root: bool,
) -> SetupState {
    let parsed_status = status.map(parse_status);
    let parsed_prefs = prefs.map(parse_prefs);
    let svc = format!("svc:{service_name}");
    let target = serve_config.and_then(|sc| service_target(sc, &svc));
    let dns_suffix = parsed_status.as_ref().and_then(|s| s.dns_suffix.clone());
    let defined = parsed_status
        .as_ref()
        .is_some_and(|s| is_service_visible(&s.cap_map, service_name) || is_approved_host(&s.cap_map, &svc));
    let approved = parsed_status
        .as_ref()
        .is_some_and(|s| is_approved_host(&s.cap_map, &svc));
    let advertised = parsed_prefs
        .as_ref()
        .is_some_and(|p| p.advertise_services.iter().any(|x| x == &svc));
    let points_at_ppm = target_port(target.as_deref()) == Some(ppm_port);
    let can_manage = if platform != "linux" || is_root {
        Some(true)
    } else {
        parsed_prefs
            .as_ref()
            .map(|p| p.operator_user.as_deref() == Some(os_user))
    };
    let device_name = parsed_status
        .as_ref()
        .and_then(|s| s.device.as_ref())
        .map(|d| d.dns_name.as_str())
        .unwrap_or("");
    let https_certificates = !device_name.is_empty()
        && parsed_status
            .as_ref()
            .is_some_and(|s| s.cert_domains.iter().any(|d| d == device_name));

    SetupState {
        installed,
        backend_state: parsed_status.as_ref().and_then(|s| s.backend_state.clone()),
        can_manage,
        os_user: os_user.to_owned(),
        platform: platform.to_owned(),
        tailnet: parsed_status.as_ref().and_then(|s| s.tailnet.clone()),
        dns_suffix: dns_suffix.clone(),
        magic_dns: parsed_status.as_ref().is_some_and(|s| s.magic_dns),
        https_certificates,
        device: parsed_status.and_then(|s| s.device),
        service_name: service_name.to_owned(),
        service_url: service_url(service_name, dns_suffix.as_deref()),
        service_defined: defined,
        service_approved: approved,
        service_advertised: advertised,
        service_target: target,
        service_points_at_ppm: points_at_ppm,
        enabled,
        ppm_port,
    }
}

async fn read_service_setting(s: &Server) -> ServiceSetting {
    let raw = api::db(s.clone(), |c| Ok(settings_store::get(c, SETTING_KEY).ok().flatten()))
        .await
        .ok()
        .flatten();
    let Some(Value::Object(obj)) = raw else {
        return ServiceSetting {
            enabled: None,
            name: DEFAULT_SERVICE_NAME.to_owned(),
            target: None,
        };
    };
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|n| service_name_problem(n).is_none())
        .unwrap_or(DEFAULT_SERVICE_NAME)
        .to_owned();
    let enabled = obj.get("enabled").and_then(|v| v.as_bool());
    let target = obj
        .get("target")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    ServiceSetting {
        enabled,
        name,
        target,
    }
}

async fn write_service_setting(s: &Server, setting: &ServiceSetting) -> Result<(), ServiceError> {
    let val = json!({
        "enabled": setting.enabled,
        "name": setting.name,
        "target": setting.target,
    });
    api::db(s.clone(), move |c| {
        settings_store::put(c, SETTING_KEY, &val)?;
        Ok(())
    })
    .await
    .map_err(|e| ServiceError::new(StatusCode::INTERNAL_SERVER_ERROR, e.1))
}

async fn ppm_public_port(s: &Server) -> u16 {
    if s.network.ppm_port > 0 {
        return s.network.ppm_port;
    }
    if let Some(p) = read_status(&s.home)
        .get("port")
        .and_then(|v| v.as_u64())
        .and_then(|n| u16::try_from(n).ok())
        .filter(|&p| p > 0)
    {
        return p;
    }
    api::db(s.clone(), |c| {
        Ok(settings_store::get(c, "port")
            .ok()
            .flatten()
            .and_then(|v| v.as_u64())
            .and_then(|n| u16::try_from(n).ok()))
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(8080)
}

async fn read_state(s: &Server, name: Option<&str>) -> SetupState {
    let setting = read_service_setting(s).await;
    let candidate = name
        .filter(|n| service_name_problem(n).is_none())
        .unwrap_or(&setting.name);
    let saved = candidate == setting.name;
    let port = ppm_public_port(s).await;
    let bin = tailscale_binary();
    let (installed, status, prefs, serve_cfg) = match bin {
        Some(b) => {
            let prog = b.to_string_lossy().into_owned();
            let a_status = vec![prog.clone(), "status".into(), "--json".into()];
            let a_prefs = vec![prog.clone(), "debug".into(), "prefs".into()];
            let a_serve = vec![prog, "serve".into(), "status".into(), "--json".into()];
            let (st, pr, sv) = tokio::join!(
                run_json(&a_status, 10_000),
                run_json(&a_prefs, 10_000),
                run_json(&a_serve, 10_000),
            );
            (true, st.ok(), pr.ok(), sv.ok())
        }
        None => (false, None, None, None),
    };
    let os_user = current_os_user();
    let is_root = crate::platform::is_root_user();
    let mut state = build_setup_state(
        installed,
        status.as_ref(),
        prefs.as_ref(),
        serve_cfg.as_ref(),
        candidate,
        saved && setting.enabled == Some(true),
        port,
        current_platform(),
        &os_user,
        is_root,
    );
    if saved && setting.enabled.is_none() && state.service_points_at_ppm {
        state.enabled = true;
    }
    state
}

/// PPM's Tailscale Service address while the service is on, approved and pointing at PPM.
pub async fn active_service_url(s: &Server) -> Option<String> {
    let setting = read_service_setting(s).await;
    if setting.enabled == Some(false) || tailscale_binary().is_none() {
        return None;
    }
    // On Linux, if tailscaled's local socket is absent (e.g. tailscaled stopped or sandboxed),
    // avoid spawning CLI probes that only wait to fail.
    #[cfg(target_os = "linux")]
    if std::env::var_os("PPM_TAILSCALE_BIN").is_none()
        && !std::path::Path::new("/run/tailscale/tailscaled.sock").exists()
        && !std::path::Path::new("/var/run/tailscale/tailscaled.sock").exists()
    {
        return None;
    }
    let state = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        read_state(s, None),
    )
    .await
    .ok()?;
    if state.enabled && state.service_approved && state.service_points_at_ppm {
        state.service_url
    } else {
        None
    }
}

#[derive(Debug, PartialEq, Eq)]
enum StartupAction {
    Retry,
    Ok,
    Foreign,
    Unavailable,
    Apply(String),
}

fn decide_startup_action(setting: &ServiceSetting, state: &SetupState) -> StartupAction {
    if state.backend_state.as_deref() != Some("Running") {
        return StartupAction::Retry;
    }
    if state.service_points_at_ppm {
        return StartupAction::Ok;
    }
    if state.service_target.is_some() && state.service_target != setting.target {
        return StartupAction::Foreign;
    }
    if state.missing_for_service().is_some() {
        return StartupAction::Unavailable;
    }
    StartupAction::Apply(format!("http://127.0.0.1:{}", state.ppm_port))
}

/// Re-applies `svc:<name> -> http://127.0.0.1:<port>` on server startup when the Tailscale
/// Service is enabled and went missing, without overwriting a foreign target (`ensureServiceOnStartup`).
pub async fn ensure_service_on_startup_with(
    s: &Server,
    attempts: usize,
    delay: std::time::Duration,
) -> &'static str {
    let setting = read_service_setting(s).await;
    if setting.enabled != Some(true) || tailscale_binary().is_none() {
        return "off";
    }
    let mut last_backend: Option<String> = None;
    for attempt in 0..attempts {
        if attempt > 0 {
            tokio::time::sleep(delay).await;
        }
        let current = read_service_setting(s).await;
        if current.enabled != Some(true) {
            return "off";
        }
        let state = read_state(s, Some(&current.name)).await;
        last_backend = state.backend_state.clone();
        match decide_startup_action(&current, &state) {
            StartupAction::Retry => continue,
            StartupAction::Ok => return "ok",
            StartupAction::Foreign => {
                eprintln!(
                    "[tailscale] svc:{} now serves {}; leaving it alone",
                    current.name,
                    state.service_target.as_deref().unwrap_or("")
                );
                return "foreign";
            }
            StartupAction::Unavailable => {
                eprintln!(
                    "[tailscale] svc:{} not re-applied at startup: {}",
                    current.name,
                    state.missing_for_service().unwrap_or("unavailable")
                );
                return "unavailable";
            }
            StartupAction::Apply(target) => {
                let args = [
                    format!("--service=svc:{}", current.name),
                    "--https=443".into(),
                    "--bg".into(),
                    "--yes".into(),
                    target.clone(),
                ];
                if let Err(err) = run_serve(&args).await {
                    eprintln!(
                        "[tailscale] Could not point svc:{} at {target}: {}",
                        current.name, err.message
                    );
                    return "failed";
                }
                let latest = read_service_setting(s).await;
                let _ = write_service_setting(
                    s,
                    &ServiceSetting {
                        enabled: latest.enabled,
                        name: latest.name,
                        target: Some(target),
                    },
                )
                .await;
                announce_service(&s.events);
                return "applied";
            }
        }
    }
    eprintln!(
        "[tailscale] svc:{} not re-applied at startup: tailscaled not Running after {} checks (last state: {})",
        setting.name,
        attempts,
        last_backend.as_deref().unwrap_or("unknown")
    );
    "unavailable"
}

pub async fn ensure_service_on_startup(s: Server) {
    let _ = ensure_service_on_startup_with(&s, 40, std::time::Duration::from_secs(15)).await;
}

fn reject_cross_origin(headers: &HeaderMap) -> Result<(), Response> {
    let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) else {
        return Ok(());
    };
    let origin_host = Url::parse(origin)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
    let req_host = host_from_headers(headers).and_then(|h| {
        Url::parse(&format!("http://{h}"))
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
    });
    match (origin_host, req_host) {
        (Some(oh), Some(rh)) if oh == rh => Ok(()),
        _ => Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "cross-origin request rejected" })),
        )
            .into_response()),
    }
}

fn service_failure_message(stderr: &str) -> String {
    if is_access_denied(stderr) {
        return "Tailscale refused to let PPM change its settings. Run the operator command shown in Settings, then try again.".to_owned();
    }
    if stderr.to_ascii_lowercase().contains("must be tagged") {
        return "Tailscale only lets tagged machines host a service. Tag this machine, then try again.".to_owned();
    }
    let lines: Vec<&str> = stderr
        .trim()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(3)
        .collect();
    if lines.is_empty() {
        "tailscale serve failed".to_owned()
    } else {
        format!("tailscale serve failed: {}", lines.join(" "))
    }
}

async fn run_serve(args: &[String]) -> Result<(), ServiceError> {
    let Some(bin) = tailscale_binary() else {
        return Err(ServiceError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "tailscale serve failed",
        ));
    };
    let mut argv = vec![bin.to_string_lossy().into_owned(), "serve".to_owned()];
    argv.extend(args.iter().cloned());
    let res = run_command_timeout(&argv, 20_000).await;
    if res.code != Some(0) {
        let out = if !res.stderr.is_empty() {
            &res.stderr
        } else {
            &res.stdout
        };
        return Err(ServiceError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            service_failure_message(out),
        ));
    }
    Ok(())
}

async fn clear_if_ours(s: &Server, setting: &ServiceSetting) -> Result<bool, ServiceError> {
    let state = read_state(s, Some(&setting.name)).await;
    let ours = state.service_target.is_some()
        && (state.service_points_at_ppm || state.service_target == setting.target);
    if ours {
        run_serve(&["clear".into(), format!("svc:{}", setting.name)]).await?;
    }
    Ok(ours)
}

async fn enable_service(
    s: &Server,
    name_opt: Option<String>,
    replace: bool,
) -> Result<SetupState, ServiceError> {
    let setting = read_service_setting(s).await;
    let name = name_opt.unwrap_or_else(|| setting.name.clone());
    if let Some(problem) = service_name_problem(&name) {
        return Err(ServiceError::new(StatusCode::BAD_REQUEST, problem));
    }
    if !auth_enabled(s).await {
        return Err(ServiceError::new(
            StatusCode::FORBIDDEN,
            "Turn on PPM's password first: anyone in your tailnet could otherwise open PPM.",
        ));
    }
    let state = read_state(s, Some(&name)).await;
    if let Some(missing) = state.missing_for_service() {
        return Err(ServiceError::new(StatusCode::CONFLICT, missing));
    }
    let foreign = state.service_target.is_some()
        && !state.service_points_at_ppm
        && state.service_target != setting.target;
    if foreign && !replace {
        let existing = state.service_target.as_deref().unwrap_or("");
        return Err(ServiceError::conflict(format!(
            "svc:{name} already serves {existing}. Choose another name, or replace it."
        )));
    }
    let target = format!("http://127.0.0.1:{}", state.ppm_port);
    run_serve(&[
        format!("--service=svc:{name}"),
        "--https=443".into(),
        "--bg".into(),
        "--yes".into(),
        target.clone(),
    ])
    .await?;

    let moved = setting.enabled == Some(true) && setting.name != name;
    if moved {
        let _ = clear_if_ours(s, &setting).await;
    }
    write_service_setting(
        s,
        &ServiceSetting {
            enabled: Some(true),
            name: name.clone(),
            target: Some(target),
        },
    )
    .await?;
    announce_service(&s.events);
    Ok(read_state(s, Some(&name)).await)
}

async fn disable_service(s: &Server) -> Result<SetupState, ServiceError> {
    let setting = read_service_setting(s).await;
    if tailscale_binary().is_some() {
        clear_if_ours(s, &setting).await?;
    }
    let mut latest = read_service_setting(s).await;
    latest.enabled = Some(false);
    write_service_setting(s, &latest).await?;
    announce_service(&s.events);
    Ok(read_state(s, Some(&setting.name)).await)
}

async fn rename_service(s: &Server, name: String) -> Result<SetupState, ServiceError> {
    if let Some(problem) = service_name_problem(&name) {
        return Err(ServiceError::new(StatusCode::BAD_REQUEST, problem));
    }
    let current = read_service_setting(s).await;
    if current.name != name && read_state(s, None).await.enabled {
        return Err(ServiceError::new(
            StatusCode::CONFLICT,
            "Turn the address off before renaming it.",
        ));
    }
    let mut latest = read_service_setting(s).await;
    latest.name = name.clone();
    write_service_setting(s, &latest).await?;
    Ok(read_state(s, Some(&name)).await)
}

// --- Tailscale login (`tailscale up --json`) ---

pub fn split_shell_words(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\'' {
            i += 1;
            while i < chars.len() && chars[i] != '\'' {
                word.push(chars[i]);
                i += 1;
            }
            in_word = true;
            if i < chars.len() {
                i += 1;
            }
        } else if ch == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                }
                word.push(chars[i]);
                i += 1;
            }
            in_word = true;
            if i < chars.len() {
                i += 1;
            }
        } else if ch == '\\' && i + 1 < chars.len() {
            i += 1;
            word.push(chars[i]);
            in_word = true;
            i += 1;
        } else if ch.is_whitespace() {
            if in_word {
                words.push(std::mem::take(&mut word));
                in_word = false;
            }
            i += 1;
        } else {
            word.push(ch);
            in_word = true;
            i += 1;
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

pub fn flags_from_revert_refusal(stderr: &str) -> Option<Vec<String>> {
    static RE_REQ: OnceLock<Regex> = OnceLock::new();
    static RE_LINE: OnceLock<Regex> = OnceLock::new();
    if !RE_REQ
        .get_or_init(|| Regex::new(r"requires mentioning all\s+non-default flags").unwrap())
        .is_match(stderr)
    {
        return None;
    }
    let cap = RE_LINE
        .get_or_init(|| Regex::new(r"\n\s*tailscale up([^\n]*)").unwrap())
        .captures(stderr)?;
    let line = cap.get(1)?.as_str();
    let mut flags: Vec<String> = split_shell_words(line)
        .into_iter()
        .filter(|w| w.starts_with("--"))
        .collect();
    if !flags.iter().any(|f| f == "--json") {
        flags.insert(0, "--json".to_owned());
    }
    Some(flags)
}

pub fn take_json_objects(buffer: &str) -> (Vec<Value>, String) {
    let mut objects = Vec::new();
    let mut depth: usize = 0;
    let mut start: Option<usize> = None;
    let mut in_string = false;
    let mut escape = false;
    let mut consumed: usize = 0;

    for (idx, ch) in buffer.char_indices() {
        if in_string {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    start = Some(idx);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if let Some(s) = start.take() {
                        let end = idx + ch.len_utf8();
                        if let Ok(val) = serde_json::from_str::<Value>(&buffer[s..end]) {
                            objects.push(val);
                        }
                        consumed = end;
                    }
                }
            }
            _ => {}
        }
    }
    (objects, buffer[consumed..].to_owned())
}

fn login_failure(stderr: &str) -> (&'static str, String) {
    if is_access_denied(stderr) {
        return (
            "needs-operator",
            "Tailscale refused to let PPM sign this machine in.".to_owned(),
        );
    }
    let lines: Vec<&str> = stderr
        .trim()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(3)
        .collect();
    let msg = if lines.is_empty() {
        "tailscale up exited without signing in".to_owned()
    } else {
        lines.join(" ")
    };
    ("error", msg)
}

/// Streaming UTF-8 decoder matching JS `TextDecoder({ stream: true })`:
/// permanently invalid bytes (`error_len() == Some(n)`) are replaced with U+FFFD and skipped;
/// incomplete trailing multi-byte sequences (`error_len() == None`) stay buffered for the next chunk.
pub fn decode_utf8_stream(raw_acc: &mut Vec<u8>) -> String {
    let mut out = String::new();
    while !raw_acc.is_empty() {
        match std::str::from_utf8(raw_acc) {
            Ok(s) => {
                out.push_str(s);
                raw_acc.clear();
                break;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                if valid > 0 {
                    out.push_str(std::str::from_utf8(&raw_acc[..valid]).unwrap_or(""));
                    raw_acc.drain(..valid);
                }
                match e.error_len() {
                    Some(len) => {
                        out.push('\u{FFFD}');
                        raw_acc.drain(..len);
                    }
                    None => break,
                }
            }
        }
    }
    out
}

fn spawn_interactive(
    ts: TailscaleState,
    events: tokio::sync::broadcast::Sender<String>,
    bin: String,
    flags: Vec<String>,
    my_gen: u64,
    retried: bool,
) {
    tokio::spawn(async move {
        let mut args = vec!["up".to_owned()];
        args.extend(flags);
        let Ok(mut child) = Command::new(&bin)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        else {
            ts.finish_gen(
                &events,
                Some(my_gen),
                "error",
                Some("tailscale up exited without signing in"),
            );
            return;
        };

        let pid = child.id();
        let stale = {
            let mut g = ts.login.lock().unwrap();
            if g.gen_id != my_gen {
                true
            } else {
                g.pid = pid;
                false
            }
        };
        if stale {
            if let Some(p) = pid {
                kill_process_tree(p);
            }
            let _ = child.kill().await;
            return;
        }

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let ts_out = ts.clone();
        let ev_out = events.clone();
        let out_task = tokio::spawn(async move {
            let Some(mut st) = stdout else { return };
            let mut buf = [0u8; 4096];
            let mut raw_acc: Vec<u8> = Vec::new();
            let mut pending = String::new();
            loop {
                match st.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        raw_acc.extend_from_slice(&buf[..n]);
                        let text = decode_utf8_stream(&mut raw_acc);
                        pending.push_str(&text);
                        let (objs, rest) = take_json_objects(&pending);
                        pending = rest;
                        for obj in objs {
                            if let Some(url) = obj
                                .get("AuthURL")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                            {
                                let snap_opt = {
                                    let mut g = ts_out.login.lock().unwrap();
                                    if g.gen_id != my_gen {
                                        return;
                                    }
                                    g.snapshot.state = "waiting".to_owned();
                                    g.snapshot.url = Some(url.to_owned());
                                    Some(g.snapshot.clone())
                                };
                                if let Some(snap) = snap_opt {
                                    announce_login(&ev_out, &snap);
                                }
                            } else if obj.get("BackendState").and_then(|v| v.as_str())
                                == Some("Running")
                            {
                                ts_out.finish_gen(&ev_out, Some(my_gen), "success", Some("Signed in"));
                            } else if obj.get("BackendState").and_then(|v| v.as_str())
                                == Some("NeedsMachineAuth")
                            {
                                ts_out.finish_gen(
                                    &ev_out,
                                    Some(my_gen),
                                    "needs-approval",
                                    Some("An admin has to approve this machine in Tailscale."),
                                );
                            } else if let Some(err) = obj
                                .get("Error")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                            {
                                ts_out.finish_gen(&ev_out, Some(my_gen), "error", Some(err));
                            }
                        }
                    }
                }
            }
        });

        let err_task = tokio::spawn(async move {
            let Some(mut st) = stderr else {
                return String::new();
            };
            let mut acc = Vec::new();
            let _ = st.read_to_end(&mut acc).await;
            String::from_utf8_lossy(&acc).into_owned()
        });

        let code = child.wait().await.ok().and_then(|st| st.code()).unwrap_or(-1);
        let _ = out_task.await;
        let err_text = err_task.await.unwrap_or_default();

        // Check if this gen is still active (and wasn't already finished/cancelled).
        let still_active = {
            let g = ts.login.lock().unwrap();
            g.gen_id == my_gen && g.pid == pid
        };
        if !still_active {
            return;
        }
        if code == 0 {
            ts.finish_gen(&events, Some(my_gen), "success", Some("Signed in"));
            return;
        }
        if !retried {
            if let Some(retry_flags) = flags_from_revert_refusal(&err_text) {
                spawn_interactive(ts, events, bin, retry_flags, my_gen, true);
                return;
            }
        }
        let (st, msg) = login_failure(&err_text);
        ts.finish_gen(&events, Some(my_gen), st, Some(&msg));
    });
}

async fn start_login(s: &Server) -> TailscaleLoginSnapshot {
    let ts = s.network.tailscale.clone();
    // Atomic check-and-claim in one critical section so concurrent starts never double-claim.
    let bin_opt = tailscale_binary();
    let (my_gen, bin) = {
        let mut g = ts.login.lock().unwrap();
        if g.snapshot.state == "starting" || g.snapshot.state == "waiting" {
            return g.snapshot.clone();
        }
        let Some(bin_path) = bin_opt else {
            g.gen_id = g.gen_id.wrapping_add(1);
            g.pid = None;
            g.snapshot = TailscaleLoginSnapshot {
                state: "error".to_owned(),
                url: None,
                message: Some("Tailscale is not installed on this machine.".to_owned()),
            };
            let snap = g.snapshot.clone();
            drop(g);
            announce_login(&s.events, &snap);
            return snap;
        };
        g.gen_id = g.gen_id.wrapping_add(1);
        g.pid = None;
        g.snapshot = TailscaleLoginSnapshot {
            state: "starting".to_owned(),
            url: None,
            message: None,
        };
        let snap = g.snapshot.clone();
        let gen_id = g.gen_id;
        drop(g);
        announce_login(&s.events, &snap);
        (gen_id, bin_path.to_string_lossy().into_owned())
    };

    let status_argv = vec![bin.clone(), "status".into(), "--json".into()];
    let backend = run_json(&status_argv, 10_000)
        .await
        .ok()
        .and_then(|v| parse_status(&v).backend_state);

    if ts.login.lock().unwrap().gen_id != my_gen {
        return ts.snapshot();
    }

    match backend.as_deref() {
        Some("Running") => {
            ts.finish_gen(&s.events, Some(my_gen), "success", Some("Already signed in"));
            return ts.snapshot();
        }
        Some("NeedsMachineAuth") => {
            ts.finish_gen(
                &s.events,
                Some(my_gen),
                "needs-approval",
                Some("An admin has to approve this machine in Tailscale."),
            );
            return ts.snapshot();
        }
        Some("Stopped") => {
            let res = run_command_timeout(&[bin, "up".into()], 30_000).await;
            if ts.login.lock().unwrap().gen_id != my_gen {
                return ts.snapshot();
            }
            if res.code == Some(0) {
                ts.finish_gen(&s.events, Some(my_gen), "success", Some("Tailscale is on"));
            } else {
                let (st, msg) = login_failure(&res.stderr);
                ts.finish_gen(&s.events, Some(my_gen), st, Some(&msg));
            }
            return ts.snapshot();
        }
        _ => {}
    }

    // Timeout guard
    let ts_timer = ts.clone();
    let ev_timer = s.events.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(LOGIN_TIMEOUT_MS)).await;
        let pid = {
            let g = ts_timer.login.lock().unwrap();
            if g.gen_id != my_gen {
                return;
            }
            g.pid
        };
        if let Some(p) = pid {
            kill_process_tree(p);
        }
        ts_timer.finish_gen(
            &ev_timer,
            Some(my_gen),
            "timeout",
            Some("The sign-in link expired. Start again for a new one."),
        );
    });

    spawn_interactive(
        ts.clone(),
        s.events.clone(),
        bin,
        vec!["--json".into()],
        my_gen,
        false,
    );
    ts.snapshot()
}

fn cancel_login(s: &Server) -> TailscaleLoginSnapshot {
    let pid = s.network.tailscale.login.lock().unwrap().pid;
    if let Some(p) = pid {
        kill_process_tree(p);
    }
    s.network
        .tailscale
        .finish_gen(&s.events, None, "cancelled", None);
    s.network.tailscale.snapshot()
}

// --- HTTP Handlers ---

async fn get_state(State(s): State<Server>) -> api::Reply {
    let state = read_state(&s, None).await;
    let auth_on = auth_enabled(&s).await;
    let snap = s.network.tailscale.snapshot();
    Ok(api::ok(state.with_ppm_state(&snap, auth_on)))
}

async fn post_login(State(s): State<Server>, headers: HeaderMap) -> Response {
    if let Err(resp) = reject_cross_origin(&headers) {
        return resp;
    }
    let snap = start_login(&s).await;
    Json(json!({ "ok": true, "data": snap.to_json() })).into_response()
}

async fn post_login_cancel(State(s): State<Server>, headers: HeaderMap) -> Response {
    if let Err(resp) = reject_cross_origin(&headers) {
        return resp;
    }
    let snap = cancel_login(&s);
    Json(json!({ "ok": true, "data": snap.to_json() })).into_response()
}

async fn post_service(State(s): State<Server>, headers: HeaderMap, raw: Bytes) -> Response {
    if let Err(resp) = reject_cross_origin(&headers) {
        return resp;
    }
    let body: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({}));
    let enabled = body.get("enabled").and_then(|v| v.as_bool());
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let replace = body.get("replace").and_then(|v| v.as_bool()).unwrap_or(false);

    let res = match (enabled, name) {
        (Some(true), n) => enable_service(&s, n, replace).await,
        (Some(false), _) => disable_service(&s).await,
        (None, Some(n)) => rename_service(&s, n).await,
        (None, None) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "Nothing to change." })),
            )
                .into_response();
        }
    };

    match res {
        Ok(state) => {
            let auth_on = auth_enabled(&s).await;
            let snap = s.network.tailscale.snapshot();
            Json(json!({ "ok": true, "data": state.with_ppm_state(&snap, auth_on) })).into_response()
        }
        Err(e) => e.into_response(),
    }
}

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/state", get(get_state))
        .route("/login", post(post_login))
        .route("/login/cancel", post(post_login_cancel))
        .route("/service", post(post_service))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_service_names() {
        assert!(service_name_problem("ppm").is_none());
        assert!(service_name_problem("my-ppm-1").is_none());
        assert!(service_name_problem("a").is_none());
        assert_eq!(service_name_problem(""), Some("Enter a name."));
        assert_eq!(
            service_name_problem(&"a".repeat(64)),
            Some("Use at most 63 characters.")
        );
        assert!(service_name_problem("-bad").is_some());
        assert!(service_name_problem("bad-").is_some());
        assert!(service_name_problem("Bad").is_some());
    }

    #[test]
    fn splits_shell_words_and_parses_revert_refusal() {
        assert_eq!(
            split_shell_words("--operator='alice bob' --advertise-tags=\"tag:ppm\" --ssh"),
            vec!["--operator=alice bob", "--advertise-tags=tag:ppm", "--ssh"]
        );
        let stderr = "Warning: changing settings via 'tailscale up' requires mentioning all\nnon-default flags. To proceed, either re-run your command with --reset or\nuse the command below to explicitly mention the current value of\nall non-default settings:\n\n\ttailscale up --operator=thawngho --advertise-tags=tag:ppm\n";
        assert_eq!(
            flags_from_revert_refusal(stderr),
            Some(vec![
                "--json".to_owned(),
                "--operator=thawngho".to_owned(),
                "--advertise-tags=tag:ppm".to_owned()
            ])
        );
    }

    #[test]
    fn extracts_streaming_json_objects() {
        let (objs, rest) =
            take_json_objects("{\"AuthURL\":\"https://a/{b}\"}\n{\"BackendState\":\"Running\"}{\"partial\":");
        assert_eq!(objs.len(), 2);
        assert_eq!(objs[0]["AuthURL"], json!("https://a/{b}"));
        assert_eq!(objs[1]["BackendState"], json!("Running"));
        assert_eq!(rest, "{\"partial\":");
    }

    #[test]
    fn decodes_streaming_utf8_with_invalid_bytes_and_split_multibyte() {
        // Permanently invalid 0xff before valid JSON must not stall decoding
        let mut buf = vec![0xff, b'\n'];
        buf.extend_from_slice(br#"{"AuthURL":"https://login.tailscale.com/a/ok"}"#);
        let s = decode_utf8_stream(&mut buf);
        assert!(buf.is_empty());
        assert_eq!(s, "\u{FFFD}\n{\"AuthURL\":\"https://login.tailscale.com/a/ok\"}");
        let (objs, rest) = take_json_objects(&s);
        assert_eq!(objs.len(), 1);
        assert_eq!(objs[0]["AuthURL"], json!("https://login.tailscale.com/a/ok"));
        assert!(rest.is_empty());

        // Split 3-byte UTF-8 character ('€' = E2 82 AC) across two chunks
        let mut split = vec![b'a', 0xE2, 0x82];
        assert_eq!(decode_utf8_stream(&mut split), "a");
        assert_eq!(split, vec![0xE2, 0x82]);
        split.push(0xAC);
        split.push(b'b');
        assert_eq!(decode_utf8_stream(&mut split), "€b");
        assert!(split.is_empty());
    }

    #[test]
    fn parses_loopback_target_ports() {
        assert_eq!(target_port(Some("http://127.0.0.1:3210")), Some(3210));
        assert_eq!(target_port(Some("localhost:8080")), Some(8080));
        assert_eq!(target_port(Some("3210")), Some(3210));
        assert_eq!(target_port(Some("https://localhost")), Some(443));
        assert_eq!(target_port(Some("http://10.0.0.1:3210")), None);
    }

    #[test]
    fn startup_ensure_decisions_match_ts_rules() {
        let base_status = json!({
            "BackendState": "Running",
            "CertDomains": ["box.tail.ts.net"],
            "CurrentTailnet": { "MagicDNSSuffix": "tail.ts.net", "MagicDNSEnabled": true },
            "Self": { "HostName": "box", "DNSName": "box.tail.ts.net.", "Tags": ["tag:ppm"], "CapMap": { "https": [] } }
        });
        let base_prefs = json!({ "OperatorUser": "alice" });
        let setting = ServiceSetting {
            enabled: Some(true),
            name: "ppm".into(),
            target: Some("http://127.0.0.1:3210".into()),
        };

        // 1. Not running -> Retry
        let stopped_status = json!({ "BackendState": "Starting" });
        let st_retry = build_setup_state(true, Some(&stopped_status), Some(&base_prefs), None, "ppm", true, 3210, "linux", "alice", false);
        assert_eq!(decide_startup_action(&setting, &st_retry), StartupAction::Retry);

        // 2. Missing service -> Apply
        let empty_serve = json!({ "Services": {} });
        let st_missing = build_setup_state(true, Some(&base_status), Some(&base_prefs), Some(&empty_serve), "ppm", true, 3210, "linux", "alice", false);
        assert_eq!(decide_startup_action(&setting, &st_missing), StartupAction::Apply("http://127.0.0.1:3210".into()));

        // 3. Already pointing at PPM -> Ok
        let own_serve = json!({ "Services": { "svc:ppm": { "Web": { "ppm.tail.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:3210" } } } } } } });
        let st_ok = build_setup_state(true, Some(&base_status), Some(&base_prefs), Some(&own_serve), "ppm", true, 3210, "linux", "alice", false);
        assert_eq!(decide_startup_action(&setting, &st_ok), StartupAction::Ok);

        // 4. Pointing at foreign target -> Foreign (never overwrite)
        let foreign_serve = json!({ "Services": { "svc:ppm": { "Web": { "ppm.tail.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:9999" } } } } } } });
        let st_foreign = build_setup_state(true, Some(&base_status), Some(&base_prefs), Some(&foreign_serve), "ppm", true, 3210, "linux", "alice", false);
        assert_eq!(decide_startup_action(&setting, &st_foreign), StartupAction::Foreign);
    }
}
