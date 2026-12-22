use crate::{
    api,
    basic::settings_store,
    network::{
        named_tunnel_core::{
            assert_mutation_allowed, auth_enabled, create_tunnel_args, current_cert_state,
            fetch_dns_records, fetch_tunnel_by_name, fetch_zone_name, pins_match,
            read_origin_cert_state, route_dns_args, run_cloudflared, share_tunnel_name_for_host,
            token_shape_valid, tunnel_name_for_host, tunnel_token_args, validate_hostname,
            OriginCertState, SetupError,
        },
        share_host_serve::{self, ServerShareHost},
        supervisor_state::{
            read_status, request_share_host_reload, value_pid_alive, SHARE_HOST_BLOCKED, SHARE_HOST_OWNER,
        },
        tunnel_service::resolve_tunnel_config,
    },
    supervisor::ServeOpts,
    Server,
};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Router,
};
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::Duration,
};
use url::Url;

const GUARD_LABEL: &str = "a public review address";
const RELOAD_RETRY_DELAY_MS: u64 = 2_000;
pub const NOT_SUPERVISED_MESSAGE: &str =
    "Review addresses run under `ppm start`; this PPM was started without it.";
pub const OUTDATED_SUPERVISOR_MESSAGE: &str =
    "This PPM was started before review addresses existed. Run `ppm restart` to apply.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedShareHostConfig {
    pub enabled: bool,
    pub mode: String, // "quick" | "named" | "shared"
    pub hostname: Option<String>,
    pub tunnel_name: Option<String>,
    pub token: Option<String>,
    pub zone_id: Option<String>,
    pub account_id: Option<String>,
    pub domain_set_up: bool,
}

fn non_empty_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub fn resolve_share_host_config(raw: Option<&Value>) -> ResolvedShareHostConfig {
    let parsed_str: Option<Value> = raw
        .and_then(|v| v.as_str())
        .and_then(|s| serde_json::from_str(s).ok());
    let obj = parsed_str
        .as_ref()
        .and_then(|v| v.as_object())
        .or_else(|| raw.and_then(|v| v.as_object()));
    let enabled = obj
        .and_then(|o| o.get("enabled"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let domain_set_up = obj.and_then(|o| non_empty_str(o, "hostname")).is_some();
    let quick = ResolvedShareHostConfig {
        enabled,
        mode: "quick".to_owned(),
        hostname: None,
        tunnel_name: None,
        token: None,
        zone_id: None,
        account_id: None,
        domain_set_up,
    };
    let Some(obj) = obj else {
        return quick;
    };
    let mode = obj.get("mode").and_then(|v| v.as_str()).unwrap_or("quick");
    let hostname = non_empty_str(obj, "hostname");
    let token = non_empty_str(obj, "token");
    let zone_id = non_empty_str(obj, "zoneID");
    let account_id = non_empty_str(obj, "accountID");
    if mode == "named" {
        if let (Some(h), Some(tok), Some(z), Some(a)) = (hostname.clone(), token, zone_id.clone(), account_id.clone()) {
            return ResolvedShareHostConfig {
                enabled,
                mode: "named".to_owned(),
                hostname: Some(h),
                tunnel_name: non_empty_str(obj, "tunnelName"),
                token: Some(tok),
                zone_id: Some(z),
                account_id: Some(a),
                domain_set_up,
            };
        }
    }
    if mode == "shared" {
        if let Some(h) = hostname {
            return ResolvedShareHostConfig {
                enabled,
                mode: "shared".to_owned(),
                hostname: Some(h),
                tunnel_name: None,
                token: None,
                zone_id,
                account_id,
                domain_set_up,
            };
        }
    }
    quick
}

pub fn origin_of(val: Option<&Value>) -> Option<String> {
    let s = val.and_then(|v| v.as_str()).filter(|s| !s.is_empty())?;
    let parsed = Url::parse(s).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    if !parsed.has_host() {
        return None;
    }
    let origin = parsed.origin().ascii_serialization();
    if origin == "null" {
        None
    } else {
        Some(origin)
    }
}

/// Who keeps the share host running for this PPM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareHostRunner {
    /// This server itself (`share_host_serve`).
    Server,
    Supervisor {
        /// It takes a changed setting without a restart.
        can_reload: bool,
    },
    None,
}

pub fn share_host_runner(status: &Value) -> ShareHostRunner {
    if status[SHARE_HOST_OWNER].as_u64() == Some(u64::from(std::process::id())) {
        return ShareHostRunner::Server;
    }
    if !value_pid_alive(status.get("supervisorPid")) {
        return ShareHostRunner::None;
    }
    let can_reload = status["capabilities"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("reshare")));
    ShareHostRunner::Supervisor { can_reload }
}

/// Why a change to the review address is not applied, or `None` when it is.
pub fn not_applied_reason(status: &Value) -> Option<&str> {
    match share_host_runner(status) {
        ShareHostRunner::Server | ShareHostRunner::Supervisor { can_reload: true } => None,
        ShareHostRunner::Supervisor { can_reload: false } => Some(OUTDATED_SUPERVISOR_MESSAGE),
        ShareHostRunner::None => Some(status[SHARE_HOST_BLOCKED].as_str().unwrap_or(NOT_SUPERVISED_MESSAGE)),
    }
}

pub struct ShareHostLive {
    pub supervised: bool,
    pub running: bool,
    pub connected: bool,
    pub url: Option<String>,
    pub warning: Option<String>,
}

pub fn read_share_host_live(config: &ResolvedShareHostConfig, status: &Value) -> ShareHostLive {
    let supervised = share_host_runner(status) != ShareHostRunner::None;
    let running = config.enabled && supervised && value_pid_alive(status.get("shareHostPid"));
    let live_url = if running && value_pid_alive(status.get("shareHostTunnelPid")) {
        origin_of(status.get("shareHostUrl"))
    } else {
        None
    };
    let stable_url = if config.mode != "quick" {
        config.hostname.as_ref().map(|h| format!("https://{h}"))
    } else {
        None
    };
    let warning = status
        .get("shareHostWarning")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    ShareHostLive {
        supervised,
        running,
        connected: live_url.is_some(),
        url: if config.enabled {
            live_url.or(stable_url)
        } else {
            None
        },
        warning: if config.enabled { warning } else { None },
    }
}

#[derive(Clone, Default)]
pub struct ShareHostState {
    setup_in_flight: Arc<AtomicBool>,
    /// Set when this server runs the share host itself.
    here: Arc<OnceLock<Arc<ServerShareHost>>>,
}

impl ShareHostState {
    pub async fn start_here(&self, home: &Path, opts: &ServeOpts, port: u16) {
        if let Some(owner) = share_host_serve::start(home, opts, port).await {
            let _ = self.here.set(owner);
        }
    }

    /// Applies the stored `share_host` and `tunnel` settings now; false when this server does not run the share host.
    pub fn reload_here(&self) -> bool {
        let Some(owner) = self.here.get() else { return false };
        owner.reload();
        true
    }

    pub async fn shutdown(&self) {
        if let Some(owner) = self.here.get() {
            owner.shutdown().await;
        }
    }
}

struct SetupGuard(Arc<AtomicBool>);
impl Drop for SetupGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn read_raw_share_host(db: &rusqlite::Connection) -> Map<String, Value> {
    let mut base = Map::new();
    base.insert("enabled".into(), json!(false));
    base.insert("mode".into(), json!("quick"));
    if let Ok(Some(Value::Object(stored))) = settings_store::get(db, "share_host") {
        for (k, v) in stored {
            base.insert(k, v);
        }
    }
    base
}

async fn apply_settings(s: &Server) -> Value {
    if s.network.share_host.reload_here() {
        return json!({ "applied": true });
    }
    let home: &Path = &s.home;
    let mut reload = request_share_host_reload(home);
    if reload == "busy" {
        tokio::time::sleep(Duration::from_millis(RELOAD_RETRY_DELAY_MS)).await;
        reload = request_share_host_reload(home);
    }
    match reload {
        "sent" => json!({ "applied": true }),
        "busy" => json!({
            "applied": false,
            "message": "PPM is busy and picks this up shortly, or run `ppm restart`."
        }),
        "outdated" => json!({
            "applied": false,
            "message": OUTDATED_SUPERVISOR_MESSAGE
        }),
        _ => json!({
            "applied": false,
            "message": not_applied_reason(&read_status(home)).unwrap_or(NOT_SUPERVISED_MESSAGE)
        }),
    }
}

async fn status(State(s): State<Server>) -> api::Reply {
    let (raw_share, raw_tunnel) = api::db(s.clone(), |db| {
        Ok((
            settings_store::get(db, "share_host").ok().flatten(),
            settings_store::get(db, "tunnel").ok().flatten(),
        ))
    })
    .await?;
    let auth_on = auth_enabled(&s).await;

    let config = resolve_share_host_config(raw_share.as_ref());
    let status = read_status(&s.home);
    let live = read_share_host_live(&config, &status);
    let ppm = resolve_tunnel_config(raw_tunnel.as_ref());

    let tunnel_name = if config.mode == "shared" {
        ppm.tunnel_name
    } else {
        config.tunnel_name
    };

    let mut out = json!({
        "enabled": config.enabled,
        "mode": config.mode,
        "hostname": config.hostname,
        "tunnelName": tunnel_name,
        "canApply": not_applied_reason(&status).is_none(),
        "supervised": live.supervised,
        "running": live.running,
        "connected": live.connected,
        "url": live.url,
        "warning": live.warning,
        "ppmTunnel": {
            "named": ppm.mode == "named",
            "hostname": ppm.hostname,
            "enabled": ppm.enabled,
        },
        "certState": current_cert_state(raw_tunnel.as_ref()),
        "authEnabled": auth_on,
    });
    if let Some(why) = status[SHARE_HOST_BLOCKED].as_str() {
        out["blocked"] = json!(why);
    }
    Ok(api::ok(out))
}

async fn zone(State(s): State<Server>) -> api::Reply {
    let raw_tunnel = api::db(s.clone(), |db| {
        Ok(settings_store::get(db, "tunnel").ok().flatten())
    })
    .await?;
    let cert = match read_origin_cert_state(None) {
        OriginCertState::Parsed(c) => c,
        _ => {
            return Err(SetupError::new(
                StatusCode::BAD_REQUEST,
                "Not logged in to Cloudflare",
            )
            .into_failure());
        }
    };
    if !pins_match(&cert, raw_tunnel.as_ref()) {
        return Err(SetupError::new(
            StatusCode::BAD_REQUEST,
            "cert belongs to a different Cloudflare account — log in again",
        )
        .into_failure());
    }
    let zone = fetch_zone_name(&cert.zone_id, &cert.api_token)
        .await
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e).into_failure())?;
    let proposed = format!("share.{zone}");
    Ok(api::ok(json!({
        "zone": zone,
        "proposedHostname": proposed,
    })))
}

async fn set_enabled(
    State(s): State<Server>,
    headers: HeaderMap,
    body: Bytes,
) -> api::Reply {
    assert_mutation_allowed(&s, &headers, GUARD_LABEL).await?;
    let parsed: Option<Value> = serde_json::from_slice(&body).ok();
    let Some(enabled) = parsed
        .as_ref()
        .and_then(|v| v.get("enabled"))
        .and_then(|v| v.as_bool())
    else {
        return Err(api::bad("enabled must be true or false"));
    };
    api::db(s.clone(), move |db| {
        let mut merged = read_raw_share_host(db);
        merged.insert("enabled".into(), json!(enabled));
        settings_store::put(db, "share_host", &Value::Object(merged))?;
        Ok(())
    })
    .await?;
    Ok(api::ok(apply_settings(&s).await))
}

async fn quick(State(s): State<Server>, headers: HeaderMap) -> api::Reply {
    assert_mutation_allowed(&s, &headers, GUARD_LABEL).await?;
    api::db(s.clone(), |db| {
        let mut merged = read_raw_share_host(db);
        merged.insert("mode".into(), json!("quick"));
        settings_store::put(db, "share_host", &Value::Object(merged))?;
        Ok(())
    })
    .await?;
    Ok(api::ok(apply_settings(&s).await))
}

async fn setup(
    State(s): State<Server>,
    headers: HeaderMap,
    body: Bytes,
) -> api::Reply {
    assert_mutation_allowed(&s, &headers, GUARD_LABEL).await?;
    let parsed: Option<Value> = serde_json::from_slice(&body).ok();
    let mode = parsed
        .as_ref()
        .and_then(|v| v.get("mode"))
        .and_then(|v| v.as_str());
    let mode = match mode {
        Some("named") => "named",
        Some("shared") => "shared",
        _ => return Err(api::bad("mode must be named or shared")),
    };
    let hostname = parsed
        .as_ref()
        .and_then(|v| v.get("hostname"))
        .and_then(|v| v.as_str())
        .map(|h| h.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if hostname.is_empty() {
        return Err(api::bad("hostname is required"));
    }

    let flag = s.network.share_host.setup_in_flight.clone();
    if flag.swap(true, Ordering::SeqCst) {
        return Err(SetupError::new(StatusCode::CONFLICT, "a setup is already running").into_failure());
    }
    let _guard = SetupGuard(flag);

    run_setup_inner(&s, mode, &hostname)
        .await
        .map(api::ok)
        .map_err(SetupError::into_failure)
}

async fn run_setup_inner(s: &Server, mode: &str, hostname: &str) -> Result<Value, SetupError> {
    let (raw_tunnel, current_raw) = api::db(s.clone(), |db| {
        Ok((
            settings_store::get(db, "tunnel").ok().flatten(),
            read_raw_share_host(db),
        ))
    })
    .await
    .map_err(|e| SetupError::new(e.0, e.1))?;
    let cert = match read_origin_cert_state(None) {
        OriginCertState::Parsed(c) => c,
        _ => {
            return Err(SetupError::new(
                StatusCode::BAD_REQUEST,
                "Not logged in to Cloudflare",
            ));
        }
    };
    if !pins_match(&cert, raw_tunnel.as_ref()) {
        return Err(SetupError::new(
            StatusCode::BAD_REQUEST,
            "cert belongs to a different Cloudflare account — log in again",
        ));
    }

    let zone = fetch_zone_name(&cert.zone_id, &cert.api_token)
        .await
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if let Err(reason) = validate_hostname(hostname, &zone) {
        return Err(SetupError::new(StatusCode::BAD_REQUEST, reason));
    }

    let ppm = resolve_tunnel_config(raw_tunnel.as_ref());
    if ppm.mode == "named" && ppm.hostname.as_deref() == Some(hostname) {
        return Err(SetupError::new(
            StatusCode::BAD_REQUEST,
            "that is PPM's own address — pick another name",
        ));
    }
    let ppm_tunnel_name = if ppm.mode == "named" {
        Some(
            ppm.tunnel_name
                .clone()
                .unwrap_or_else(|| tunnel_name_for_host(&s.home)),
        )
    } else {
        None
    };
    if mode == "shared" && ppm_tunnel_name.is_none() {
        return Err(SetupError::new(
            StatusCode::BAD_REQUEST,
            "PPM's public link is not on your domain — set it up under Public link first",
        ));
    }
    let current_tunnel_name = non_empty_str(&current_raw, "tunnelName");
    let current_hostname = non_empty_str(&current_raw, "hostname");
    let tunnel_name = if mode == "shared" {
        ppm_tunnel_name.clone().unwrap()
    } else {
        share_tunnel_name_for_host(&s.home)
    };

    let target = fetch_tunnel_by_name(&cert.account_id, &cert.api_token, &tunnel_name)
        .await
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if mode == "shared" && target.is_none() {
        return Err(SetupError::new(
            StatusCode::BAD_REQUEST,
            format!(
                "PPM's tunnel \"{tunnel_name}\" no longer exists on Cloudflare — set PPM's public link up again"
            ),
        ));
    }
    if mode == "named" {
        if let Some(ref t) = target {
            if t.active_connections > 0 && current_tunnel_name.as_deref() != Some(tunnel_name.as_str()) {
                return Err(SetupError::new(
                    StatusCode::CONFLICT,
                    format!(
                        "a tunnel named \"{tunnel_name}\" is already running elsewhere — stop that PPM instance first, or run this one with its own PPM_HOME"
                    ),
                ));
            }
        }
    }

    let records = fetch_dns_records(&cert.zone_id, &cert.api_token, hostname)
        .await
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut overwrite = false;
    if !records.is_empty() {
        let mut ours: HashSet<String> = HashSet::new();
        if let Some(ref t) = target {
            ours.insert(format!("{}.cfargotunnel.com", t.id));
        }
        if current_hostname.as_deref() == Some(hostname) {
            let other_name = if mode == "shared" {
                current_tunnel_name.as_deref()
            } else {
                ppm_tunnel_name.as_deref()
            };
            if let Some(name) = other_name {
                if let Some(other) = fetch_tunnel_by_name(&cert.account_id, &cert.api_token, name)
                    .await
                    .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?
                {
                    ours.insert(format!("{}.cfargotunnel.com", other.id));
                }
            }
        }
        if !records.iter().any(|r| ours.contains(r)) {
            return Err(SetupError::new(
                StatusCode::BAD_REQUEST,
                "that name already points somewhere else — pick another prefix",
            ));
        }
        overwrite = true;
    }

    if mode == "named" {
        let args = create_tunnel_args(&s.home, &tunnel_name)
            .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let create = run_cloudflared(&s.home, &args, 60_000)
            .await
            .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let already_exists = create.stderr.to_ascii_lowercase().contains("already exists");
        if create.code != 0 && !already_exists {
            let detail = if !create.stderr.trim().is_empty() {
                create.stderr.trim()
            } else {
                create.stdout.trim()
            };
            return Err(SetupError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("cloudflared tunnel create failed: {detail}"),
            ));
        }
    }

    let route_args = route_dns_args(&s.home, &tunnel_name, hostname, overwrite)
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let route = run_cloudflared(&s.home, &route_args, 60_000)
        .await
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if route.code != 0 {
        let detail = if !route.stderr.trim().is_empty() {
            route.stderr.trim()
        } else {
            route.stdout.trim()
        };
        return Err(SetupError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cloudflared tunnel route dns failed: {detail}"),
        ));
    }

    let own: Option<(String, String)> = if mode == "named" {
        let tok_args = tunnel_token_args(&s.home, &tunnel_name)
            .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let tok_res = run_cloudflared(&s.home, &tok_args, 60_000)
            .await
            .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let token = tok_res.stdout.trim().to_owned();
        if tok_res.code != 0 || !token_shape_valid(&token) {
            return Err(SetupError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "unexpected cloudflared output while fetching the run token",
            ));
        }
        Some((tunnel_name.clone(), token))
    } else {
        None
    };

    let mode_owned = mode.to_owned();
    let host_owned = hostname.to_owned();
    let zone_id = cert.zone_id.clone();
    let account_id = cert.account_id.clone();
    api::db(s.clone(), move |db| {
        let mut merged = read_raw_share_host(db);
        merged.insert("mode".into(), json!(mode_owned));
        merged.insert("hostname".into(), json!(host_owned));
        merged.insert("zoneID".into(), json!(zone_id));
        merged.insert("accountID".into(), json!(account_id));
        if let Some((tname, tok)) = own {
            merged.insert("tunnelName".into(), json!(tname));
            merged.insert("token".into(), json!(tok));
        }
        settings_store::put(db, "share_host", &Value::Object(merged))?;
        Ok(())
    })
    .await
    .map_err(|e| SetupError::new(e.0, e.1))?;

    let applied = apply_settings(s).await;
    Ok(json!({
        "hostname": hostname,
        "tunnelName": tunnel_name,
        "applied": applied,
    }))
}

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/status", get(status))
        .route("/zone", get(zone))
        .route("/enabled", post(set_enabled))
        .route("/quick", post(quick))
        .route("/setup", post(setup))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_share_host_modes_and_fallbacks() {
        let def = resolve_share_host_config(None);
        assert!(!def.enabled);
        assert_eq!(def.mode, "quick");
        assert!(!def.domain_set_up);

        // Named missing token falls back to quick while preserving domain_set_up
        let incomplete = resolve_share_host_config(Some(&json!({
            "enabled": true,
            "mode": "named",
            "hostname": "share.example.test",
            "zoneID": "a".repeat(32),
            "accountID": "b".repeat(32),
        })));
        assert!(incomplete.enabled);
        assert_eq!(incomplete.mode, "quick");
        assert!(incomplete.domain_set_up);
        assert!(incomplete.hostname.is_none());

        // Valid named
        let named = resolve_share_host_config(Some(&json!({
            "enabled": true,
            "mode": "named",
            "hostname": "share.example.test",
            "tunnelName": "ppm-share-host",
            "token": "eyJhbGciOiJIUzI1NiJ9.payload.sig",
            "zoneID": "a".repeat(32),
            "accountID": "b".repeat(32),
        })));
        assert_eq!(named.mode, "named");
        assert_eq!(named.tunnel_name.as_deref(), Some("ppm-share-host"));

        // Shared hides own tunnelName/token
        let shared = resolve_share_host_config(Some(&json!({
            "enabled": true,
            "mode": "shared",
            "hostname": "share.example.test",
            "tunnelName": "ppm-share-host",
            "token": "secret",
        })));
        assert_eq!(shared.mode, "shared");
        assert!(shared.tunnel_name.is_none());
        assert!(shared.token.is_none());
    }

    #[test]
    fn a_server_that_runs_it_applies_changes_like_a_supervisor_that_can_reload() {
        let me = std::process::id();
        let config = resolve_share_host_config(Some(&json!({"enabled": true, "mode": "shared", "hostname": "r.example.test"})));
        let up = json!({"shareHostOwnerPid": me, "shareHostPid": me, "shareHostTunnelPid": me, "shareHostUrl": "https://r.example.test"});
        assert_eq!(share_host_runner(&up), ShareHostRunner::Server);
        assert_eq!(not_applied_reason(&up), None);
        let live = read_share_host_live(&config, &up);
        assert!(live.supervised && live.running && live.connected);

        let reload = json!({"supervisorPid": me, "capabilities": ["retunnel", "reshare"]});
        assert_eq!(not_applied_reason(&reload), None);
        assert_eq!(not_applied_reason(&json!({"supervisorPid": me})), Some(OUTDATED_SUPERVISOR_MESSAGE));
        assert_eq!(not_applied_reason(&json!({})), Some(NOT_SUPERVISED_MESSAGE));
        assert_eq!(not_applied_reason(&json!({"shareHostBlocked": "why"})), Some("why"));
        // Another process's claim is not this server's.
        assert_eq!(share_host_runner(&json!({"shareHostOwnerPid": 1})), ShareHostRunner::None);
    }

    #[test]
    fn origin_of_filters_schemes() {
        assert_eq!(
            origin_of(Some(&json!("https://share.example.test/abc?x=1"))).as_deref(),
            Some("https://share.example.test")
        );
        assert_eq!(origin_of(Some(&json!("ftp://example.test"))), None);
        assert_eq!(origin_of(Some(&json!("not-a-url"))), None);
    }
}
