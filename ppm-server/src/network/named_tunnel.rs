use crate::{
    api,
    basic::settings_store,
    network::{
        cloudflared,
        named_tunnel_core::{
            assert_mutation_allowed, auth_enabled, create_tunnel_args, current_cert_state,
            extract_login_url, fetch_dns_records, fetch_tunnel_by_name, fetch_zone_name,
            is_login_success, pins_match, propose_hostname, read_origin_cert_state,
            rename_cert_aside, route_dns_args, run_cloudflared, token_shape_valid,
            tunnel_name_for_host, tunnel_token_args, validate_hostname, verify_cert_live,
            CertLiveCheck, OriginCertState, SetupError,
        },
        supervisor_state::{read_status, request_tunnel_reload},
        tunnel_registry::kill_process_tree,
        tunnel_service::{mask_token, resolve_tunnel_config},
    },
    Server,
};
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Router,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

const LOGIN_SLOW_MS: u64 = 60_000;
const LOGIN_TIMEOUT_MS: u64 = 300_000;
const CERT_POLL_MS: u64 = 2_000;
const CONFIRM_POLL_BUDGET_MS: u64 = 45_000;
const CONFIRM_POLL_INTERVAL_MS: u64 = 1_000;

#[derive(Clone, Debug)]
pub struct LoginSnapshot {
    pub state: String,
    pub url: Option<String>,
    pub message: Option<String>,
}

impl LoginSnapshot {
    pub fn to_json(&self) -> Value {
        json!({
            "state": self.state,
            "url": self.url,
            "message": self.message,
        })
    }
}

struct LoginSession {
    gen: u64,
    state: String,
    url: Option<String>,
    message: Option<String>,
    pid: Option<u32>,
}

impl Default for LoginSession {
    fn default() -> Self {
        Self {
            gen: 0,
            state: "idle".into(),
            url: None,
            message: None,
            pid: None,
        }
    }
}

#[derive(Default)]
struct ConfirmState {
    gen: u64,
    hostname: Option<String>,
    deadline: Option<Instant>,
}

#[derive(Clone, Default)]
pub struct NamedTunnelState {
    login: Arc<Mutex<LoginSession>>,
    login_gen: Arc<AtomicU64>,
    setup_in_flight: Arc<AtomicBool>,
    confirm: Arc<Mutex<ConfirmState>>,
}

impl NamedTunnelState {
    pub fn login_snapshot(&self) -> LoginSnapshot {
        let g = self.login.lock().unwrap();
        LoginSnapshot {
            state: g.state.clone(),
            url: g.url.clone(),
            message: g.message.clone(),
        }
    }

    fn set_terminal(&self, events: &tokio::sync::broadcast::Sender<String>, expected_gen: Option<u64>, state: &str, message: Option<&str>) {
        let mut g = self.login.lock().unwrap();
        if let Some(eg) = expected_gen {
            if g.gen != eg || g.pid.is_none() {
                return;
            }
        }
        g.pid = None;
        g.state = state.to_owned();
        g.message = message.map(str::to_owned);
        drop(g);
        let mut ev = json!({ "type": "tunnel:login_state", "state": state });
        if let Some(m) = message {
            ev["message"] = json!(m);
        }
        let _ = events.send(ev.to_string());
    }

    fn is_confirmation_running(&self, hostname: &str) -> bool {
        let g = self.confirm.lock().unwrap();
        g.hostname.as_deref() == Some(hostname)
            && g.deadline.is_some_and(|d| Instant::now() < d)
    }

    fn start_background_confirm(
        &self,
        home: PathBuf,
        events: tokio::sync::broadcast::Sender<String>,
        hostname: String,
    ) {
        let my_gen = {
            let mut g = self.confirm.lock().unwrap();
            g.gen += 1;
            g.hostname = Some(hostname.clone());
            g.deadline = Some(Instant::now() + Duration::from_millis(CONFIRM_POLL_BUDGET_MS));
            g.gen
        };
        let confirm = self.confirm.clone();
        tokio::spawn(async move {
            let deadline = Instant::now() + Duration::from_millis(CONFIRM_POLL_BUDGET_MS);
            let target_url = format!("https://{hostname}");
            let mut confirmed = false;
            while Instant::now() < deadline {
                if confirm.lock().unwrap().gen != my_gen {
                    return;
                }
                let st = read_status(&home);
                if st.get("tunnelMode").and_then(|v| v.as_str()) == Some("named")
                    && st.get("shareUrl").and_then(|v| v.as_str()) == Some(target_url.as_str())
                {
                    confirmed = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(CONFIRM_POLL_INTERVAL_MS)).await;
            }
            if confirm.lock().unwrap().gen != my_gen {
                return;
            }
            if confirmed {
                let _ = events.send(
                    json!({ "type": "tunnel:setup_done", "hostname": hostname }).to_string(),
                );
            } else {
                let latest = read_status(&home);
                let warning = latest
                    .get("tunnelWarning")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned);
                let msg = warning.unwrap_or_else(|| {
                    "setup saved but the supervisor has not confirmed it yet — check again shortly"
                        .into()
                });
                let _ = events.send(
                    json!({ "type": "tunnel:setup_pending", "hostname": hostname, "message": msg })
                        .to_string(),
                );
            }
            let mut g = confirm.lock().unwrap();
            if g.gen == my_gen {
                g.deadline = None;
            }
        });
    }
}

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/named/status", get(status))
        .route("/named/dismiss", post(dismiss))
        .route("/named/zone", get(zone))
        .route("/named/login", post(login))
        .route("/named/login/cancel", post(login_cancel))
        .route("/named/setup", post(setup))
        .route("/named/disable", post(disable))
}

async fn read_tunnel_setting(s: &Server) -> Result<Option<Value>, api::Failure> {
    api::db(s.clone(), |c| Ok(settings_store::get(c, "tunnel")?)).await
}

async fn status(State(s): State<Server>) -> api::Reply {
    let raw = read_tunnel_setting(&s).await?;
    let resolved = resolve_tunnel_config(raw.as_ref());
    let live = read_status(&s.home);
    let live_mode = match live.get("tunnelMode").and_then(|v| v.as_str()) {
        Some("named") => Some("named"),
        Some("quick") => Some("quick"),
        _ => None,
    };
    let tunnel_warning = live
        .get("tunnelWarning")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let auth_on = auth_enabled(&s).await;

    Ok(api::ok(json!({
        "mode": resolved.mode,
        "liveMode": live_mode,
        "hostname": resolved.hostname,
        "tunnelName": resolved.tunnel_name,
        "tokenMasked": mask_token(resolved.token.as_deref()),
        "certState": current_cert_state(raw.as_ref()),
        "dismissed": resolved.dismissed,
        "login": s.network.named_tunnel.login_snapshot().to_json(),
        "tunnelWarning": tunnel_warning,
        "authEnabled": auth_on,
        // The first-run popup asks about a Cloudflare domain only while a public link exists; `shareUrl` is cleared when the tunnel stops.
        "tunnelRunning": live.get("shareUrl").and_then(|v| v.as_str()).is_some_and(|u| !u.is_empty()),
    })))
}

async fn dismiss(State(s): State<Server>) -> api::Reply {
    api::db(s, |c| {
        let mut current = settings_store::get(c, "tunnel")?.unwrap_or_else(|| json!({}));
        if !current.is_object() {
            current = json!({});
        }
        current["dismissed"] = json!(true);
        settings_store::put(c, "tunnel", &current)?;
        Ok(api::ok(json!({ "dismissed": true })))
    })
    .await
}

async fn zone(State(s): State<Server>) -> api::Reply {
    let raw = read_tunnel_setting(&s).await?;
    let cert = match read_origin_cert_state(None) {
        OriginCertState::Parsed(c) => c,
        _ => return Err(api::bad("Not logged in to Cloudflare")),
    };
    if !pins_match(&cert, raw.as_ref()) {
        return Err(api::bad(
            "cert belongs to a different Cloudflare account — log in again",
        ));
    }
    match fetch_zone_name(&cert.zone_id, &cert.api_token).await {
        Ok(z) => {
            let proposed = propose_hostname(&z);
            Ok(api::ok(json!({ "zone": z, "proposedHostname": proposed })))
        }
        Err(msg) => Err(api::Failure(StatusCode::INTERNAL_SERVER_ERROR, msg)),
    }
}

async fn pump_login_stream<R: AsyncRead + Unpin>(
    mut stream: R,
    nt: NamedTunnelState,
    events: tokio::sync::broadcast::Sender<String>,
    my_gen: u64,
) {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = stream.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        let active = {
            let g = nt.login.lock().unwrap();
            g.gen == my_gen && g.pid.is_some()
        };
        if !active {
            return;
        }
        let piece = String::from_utf8_lossy(&chunk[..n]).into_owned();
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > 65536 {
            let drop_len = raw.len() - 16384;
            raw.drain(..drop_len);
        }
        let buffered = String::from_utf8_lossy(&raw).into_owned();

        let has_url = nt.login.lock().unwrap().url.is_some();
        if !has_url {
            if let Some(url) = extract_login_url(&piece).or_else(|| extract_login_url(&buffered)) {
                let mut g = nt.login.lock().unwrap();
                if g.gen == my_gen && g.pid.is_some() && g.url.is_none() {
                    g.url = Some(url.clone());
                    drop(g);
                    let _ = events.send(json!({ "type": "tunnel:login_url", "url": url }).to_string());
                }
            }
        }
        if is_login_success(&piece) || is_login_success(&buffered) {
            nt.set_terminal(&events, Some(my_gen), "success", Some("logged in"));
            return;
        }
    }
}

async fn login(
    State(s): State<Server>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    assert_mutation_allowed(&s, &headers, "named-tunnel setup").await?;

    {
        let snap = s.network.named_tunnel.login_snapshot();
        if snap.state == "waiting" || snap.state == "slow" {
            return Ok(api::ok(snap.to_json()));
        }
    }

    let relogin = q.get("relogin").map(String::as_str) == Some("1");
    let raw_tunnel = read_tunnel_setting(&s).await?;
    if !relogin {
        if let OriginCertState::Parsed(cert) = read_origin_cert_state(None) {
            let live = verify_cert_live(&cert.api_token).await;
            if live == CertLiveCheck::Unreachable {
                s.network.named_tunnel.set_terminal(
                    &s.events,
                    None,
                    "error",
                    Some("could not reach Cloudflare to check the sign-in — try again"),
                );
                return Ok(api::ok(s.network.named_tunnel.login_snapshot().to_json()));
            }
            if live == CertLiveCheck::Valid && pins_match(&cert, raw_tunnel.as_ref()) {
                let mut g = s.network.named_tunnel.login.lock().unwrap();
                g.pid = None;
                g.url = None;
                g.state = "success".into();
                g.message = Some("already logged in".into());
                let snap = LoginSnapshot {
                    state: g.state.clone(),
                    url: g.url.clone(),
                    message: g.message.clone(),
                };
                return Ok(api::ok(snap.to_json()));
            }
            rename_cert_aside();
        }
    } else {
        rename_cert_aside();
    }

    let bin = cloudflared::ensure_cloudflared(&s.home)
        .await
        .map_err(|e| api::Failure(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut child = Command::new(&bin)
        .args(["tunnel", "login"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| api::Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let pid = child.id().unwrap_or(0);
    let my_gen = s.network.named_tunnel.login_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let snap = {
        let mut g = s.network.named_tunnel.login.lock().unwrap();
        g.gen = my_gen;
        g.state = "waiting".into();
        g.url = None;
        g.message = None;
        g.pid = Some(pid);
        LoginSnapshot {
            state: g.state.clone(),
            url: g.url.clone(),
            message: g.message.clone(),
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let nt = s.network.named_tunnel.clone();
    let events = s.events.clone();

    // Slow timer (60s)
    {
        let nt2 = nt.clone();
        let ev2 = events.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(LOGIN_SLOW_MS)).await;
            let mut g = nt2.login.lock().unwrap();
            if g.gen == my_gen && g.pid.is_some() && g.state == "waiting" {
                g.state = "slow".into();
                drop(g);
                let _ = ev2.send(json!({ "type": "tunnel:login_state", "state": "slow" }).to_string());
            }
        });
    }

    // Timeout timer (300s)
    {
        let nt2 = nt.clone();
        let ev2 = events.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(LOGIN_TIMEOUT_MS)).await;
            let should_kill = {
                let g = nt2.login.lock().unwrap();
                if g.gen == my_gen { g.pid } else { None }
            };
            if let Some(p) = should_kill {
                kill_process_tree(p);
                nt2.set_terminal(
                    &ev2,
                    Some(my_gen),
                    "timeout",
                    Some("login timed out after 5 minutes"),
                );
            }
        });
    }

    // Cert poll timer (2s)
    {
        let nt2 = nt.clone();
        let ev2 = events.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(CERT_POLL_MS)).await;
                let still_active = {
                    let g = nt2.login.lock().unwrap();
                    g.gen == my_gen && g.pid.is_some()
                };
                if !still_active {
                    break;
                }
                if matches!(read_origin_cert_state(None), OriginCertState::Parsed(_)) {
                    nt2.set_terminal(&ev2, Some(my_gen), "success", Some("logged in"));
                    break;
                }
            }
        });
    }

    // Stream pumps + child exit waiter
    tokio::spawn(async move {
        let p_out = stdout.map(|st| tokio::spawn(pump_login_stream(st, nt.clone(), events.clone(), my_gen)));
        let p_err = stderr.map(|st| tokio::spawn(pump_login_stream(st, nt.clone(), events.clone(), my_gen)));
        if let Some(h) = p_out {
            let _ = h.await;
        }
        if let Some(h) = p_err {
            let _ = h.await;
        }
        let code = child.wait().await.ok().and_then(|st| st.code()).unwrap_or(-1);
        if code == 0 {
            nt.set_terminal(&events, Some(my_gen), "success", Some("logged in"));
        } else {
            let msg = format!("cloudflared exited with code {code}");
            nt.set_terminal(&events, Some(my_gen), "error", Some(&msg));
        }
    });

    Ok(api::ok(snap.to_json()))
}

async fn login_cancel(State(s): State<Server>, headers: HeaderMap) -> api::Reply {
    assert_mutation_allowed(&s, &headers, "named-tunnel setup").await?;
    let pid = s.network.named_tunnel.login.lock().unwrap().pid;
    if let Some(p) = pid {
        kill_process_tree(p);
    }
    s.network
        .named_tunnel
        .set_terminal(&s.events, None, "cancelled", Some("cancelled"));
    Ok(api::ok(json!({ "state": "cancelled" })))
}

async fn run_setup_inner(s: &Server, hostname: &str) -> Result<Value, SetupError> {
    let _ = s.events.send(
        json!({ "type": "tunnel:setup_step", "step": "zone", "message": "reading Cloudflare zone" })
            .to_string(),
    );
    let cert = match read_origin_cert_state(None) {
        OriginCertState::Parsed(c) => c,
        _ => return Err(SetupError::new(StatusCode::BAD_REQUEST, "Not logged in to Cloudflare")),
    };

    let zone = fetch_zone_name(&cert.zone_id, &cert.api_token)
        .await
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    validate_hostname(hostname, &zone).map_err(|e| SetupError::new(StatusCode::BAD_REQUEST, e))?;

    let tunnel_name = tunnel_name_for_host(&s.home);

    let _ = s.events.send(
        json!({ "type": "tunnel:setup_step", "step": "precheck", "message": "checking for a DNS collision" })
            .to_string(),
    );
    let existing = fetch_tunnel_by_name(&cert.account_id, &cert.api_token, &tunnel_name)
        .await
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let raw_tunnel = read_tunnel_setting(s)
        .await
        .map_err(|e| SetupError::new(e.0, e.1))?;
    let owns_already = raw_tunnel
        .as_ref()
        .and_then(|v| v.get("namedTunnelName"))
        .and_then(|v| v.as_str())
        == Some(tunnel_name.as_str());
    if let Some(ex) = &existing {
        if ex.active_connections > 0 && !owns_already {
            return Err(SetupError::new(
                StatusCode::CONFLICT,
                format!(
                    "a tunnel named \"{tunnel_name}\" is already running elsewhere — stop that PPM instance first, or run this one with its own PPM_HOME"
                ),
            ));
        }
    }

    let records = fetch_dns_records(&cert.zone_id, &cert.api_token, hostname)
        .await
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut overwrite = false;
    if !records.is_empty() {
        let own_target = existing
            .as_ref()
            .map(|e| format!("{}.cfargotunnel.com", e.id));
        let is_own = own_target
            .as_deref()
            .is_some_and(|t| records.iter().any(|r| r == t));
        if !is_own {
            return Err(SetupError::new(
                StatusCode::BAD_REQUEST,
                "that name already points somewhere else — pick another prefix",
            ));
        }
        overwrite = true;
    }

    let _ = s.events.send(
        json!({ "type": "tunnel:setup_step", "step": "create", "message": "creating tunnel" })
            .to_string(),
    );
    let create_args = create_tunnel_args(&s.home, &tunnel_name)
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let create = run_cloudflared(&s.home, &create_args, 30_000)
        .await
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if create.code != 0 && !create.stderr.to_ascii_lowercase().contains("already exists") {
        let msg = if !create.stderr.trim().is_empty() {
            create.stderr.trim()
        } else {
            create.stdout.trim()
        };
        return Err(SetupError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cloudflared tunnel create failed: {msg}"),
        ));
    }

    let _ = s.events.send(
        json!({ "type": "tunnel:setup_step", "step": "route", "message": "routing DNS" })
            .to_string(),
    );
    let route_args = route_dns_args(&s.home, &tunnel_name, hostname, overwrite)
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let route = run_cloudflared(&s.home, &route_args, 30_000)
        .await
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if route.code != 0 {
        let msg = if !route.stderr.trim().is_empty() {
            route.stderr.trim()
        } else {
            route.stdout.trim()
        };
        return Err(SetupError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cloudflared tunnel route dns failed: {msg}"),
        ));
    }

    let _ = s.events.send(
        json!({ "type": "tunnel:setup_step", "step": "token", "message": "fetching run token" })
            .to_string(),
    );
    let token_args = tunnel_token_args(&s.home, &tunnel_name)
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let token_res = run_cloudflared(&s.home, &token_args, 30_000)
        .await
        .map_err(|e| SetupError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let token = token_res.stdout.trim().to_owned();
    if token_res.code != 0 || !token_shape_valid(&token) {
        return Err(SetupError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unexpected cloudflared output while fetching the run token",
        ));
    }

    let _ = s.events.send(
        json!({ "type": "tunnel:setup_step", "step": "apply", "message": "applying configuration" })
            .to_string(),
    );
    let enabled = resolve_tunnel_config(raw_tunnel.as_ref()).enabled;
    let saved = json!({
        "enabled": enabled,
        "mode": "named",
        "namedTunnelName": tunnel_name,
        "namedTunnelHostname": hostname,
        "namedTunnelToken": token,
        "zoneID": cert.zone_id,
        "accountID": cert.account_id,
    });
    api::db(s.clone(), move |c| {
        settings_store::put(c, "tunnel", &saved)?;
        Ok(())
    })
    .await
    .map_err(|e| SetupError::new(e.0, e.1))?;
    // A `shared` review address runs on this tunnel's token.
    s.network.share_host.reload_here();

    let make_pending = |msg: &str| {
        let _ = s.events.send(
            json!({ "type": "tunnel:setup_pending", "hostname": hostname, "message": msg })
                .to_string(),
        );
        json!({
            "hostname": hostname,
            "tunnelName": tunnel_name,
            "pending": true,
            "message": msg,
        })
    };

    let st = read_status(&s.home);
    let has_retunnel = st
        .get("capabilities")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("retunnel")));
    if !has_retunnel {
        return Ok(make_pending(
            "run `ppm restart` to apply — this PPM version needs a restart to pick up named tunnels",
        ));
    }

    let mut reload = request_tunnel_reload(&s.home);
    if reload == "busy" {
        tokio::time::sleep(Duration::from_secs(2)).await;
        reload = request_tunnel_reload(&s.home);
    }
    if reload == "busy" {
        return Ok(make_pending(
            "supervisor busy — it will pick up the new setting shortly, or run `ppm restart`",
        ));
    }
    if reload == "no-supervisor" {
        return Ok(make_pending("no supervisor detected — run `ppm restart`"));
    }

    s.network.named_tunnel.start_background_confirm(
        (*s.home).clone(),
        s.events.clone(),
        hostname.to_owned(),
    );
    Ok(make_pending(
        "reload sent — waiting for the supervisor to confirm",
    ))
}

async fn setup(State(s): State<Server>, headers: HeaderMap, raw: Bytes) -> api::Reply {
    assert_mutation_allowed(&s, &headers, "named-tunnel setup").await?;

    let body: Value = serde_json::from_slice(&raw).map_err(|_| api::bad("invalid JSON body"))?;
    let hostname = body
        .get("hostname")
        .and_then(|v| v.as_str())
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if hostname.is_empty() {
        return Err(api::bad("hostname is required"));
    }

    if s.network
        .named_tunnel
        .setup_in_flight
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        let msg = "a setup is already running";
        let _ = s.events.send(json!({ "type": "tunnel:setup_error", "message": msg }).to_string());
        return Err(api::Failure(StatusCode::CONFLICT, msg.into()));
    }
    if s.network.named_tunnel.is_confirmation_running(&hostname) {
        s.network
            .named_tunnel
            .setup_in_flight
            .store(false, Ordering::SeqCst);
        let msg = "a setup for this hostname is already confirming — check again shortly";
        let _ = s.events.send(json!({ "type": "tunnel:setup_error", "message": msg }).to_string());
        return Err(api::Failure(StatusCode::CONFLICT, msg.into()));
    }

    let res = run_setup_inner(&s, &hostname).await;
    s.network
        .named_tunnel
        .setup_in_flight
        .store(false, Ordering::SeqCst);

    match res {
        Ok(data) => Ok(api::ok(data)),
        Err(err) => {
            let _ = s.events.send(
                json!({ "type": "tunnel:setup_error", "message": err.message }).to_string(),
            );
            Err(err.into_failure())
        }
    }
}

async fn disable(State(s): State<Server>, headers: HeaderMap) -> api::Reply {
    assert_mutation_allowed(&s, &headers, "named-tunnel setup").await?;
    api::db(s.clone(), |c| {
        let mut current = settings_store::get(c, "tunnel")?.unwrap_or_else(|| json!({}));
        if !current.is_object() {
            current = json!({});
        }
        current["mode"] = json!("quick");
        settings_store::put(c, "tunnel", &current)?;
        Ok(())
    })
    .await?;
    request_tunnel_reload(&s.home);
    s.network.share_host.reload_here();
    Ok(api::ok(json!({ "mode": "quick" })))
}
