//! `/api/web-browser` (10 HTTP routes) and `/ws/web-browser` (`routes/web-browser.ts`,
//! `ws/web-browser.ts`).
pub mod ai_control;
pub mod cdp;
pub mod egress;
pub mod files;
pub mod grant_asks;
pub mod host;
pub mod input_queue;
pub mod locate;
pub mod protocol;
pub mod settings;
pub mod video;
#[cfg(test)]
mod real_chrome_test;

pub use host::WebBrowserState;

use crate::{api, bootstrap::choices, Server};
use axum::{
    body::{Body, Bytes},
    extract::{
        ws::{CloseFrame, Message},
        Path as UrlPath, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::mpsc;

const WS_AUTH_DEADLINE: Duration = Duration::from_secs(10);

pub fn routes() -> Router<Server> {
    let wb = Router::new()
        .route("/capabilities", get(capabilities))
        .route("/settings", put(save_settings))
        .route("/ai-without-asking", put(save_ai_without_asking))
        .route("/downloads", get(list_downloads))
        .route("/downloads/{id}/ticket", post(mint_download_ticket))
        .route("/download/{ticket}", get(download_by_ticket))
        .route("/uploads", post(upload_file))
        .route("/session", post(create_session))
        .route("/start", post(start_browser))
        .route("/stop", post(stop_browser))
        .route("/clear-data", post(clear_data))
        .fallback(crate::static_files::unmatched_req)
        .method_not_allowed_fallback(crate::static_files::unmatched_req);
    Router::new().nest("/api/web-browser", wb)
}

pub fn is_download_ticket(s: &Server, ticket: &str) -> bool {
    s.web_browser.downloads.is_ticket(ticket)
}

struct AccessContext {
    auth_enabled: bool,
    settings: settings::WebBrowserSettings,
    public_hosts: Vec<String>,
}

async fn load_access_context(s: &Server) -> Result<AccessContext, Response> {
    let home = s.home.clone();
    let live_tunnel = s.network.tunnel_service.get_tunnel_url(&s.home);
    api::db(s.clone(), move |db| {
        let auth_enabled = choices::read(db, "auth")?["enabled"]
            .as_bool()
            .unwrap_or(true);
        let wb_raw = choices::read(db, "web_browser")?;
        let share_host = choices::read(db, "share_host")?;
        let mut public_hosts = settings::forwarded_public_hosts(&home, &share_host);
        if let Some(raw_url) = live_tunnel.as_deref() {
            if let Ok(u) = url::Url::parse(raw_url) {
                if let Some(h) = u.host_str() {
                    let host = match u.port() {
                        Some(p) => format!("{}:{p}", h.to_ascii_lowercase()),
                        None => h.to_ascii_lowercase(),
                    };
                    if !public_hosts.contains(&host) {
                        public_hosts.push(host);
                    }
                }
            }
        }
        Ok(AccessContext {
            auth_enabled,
            settings: settings::parse_settings(&wb_raw),
            public_hosts,
        })
    })
    .await
    .map_err(|e| e.into_response())
}

fn refuse_json(r: settings::AccessRefusal) -> Response {
    (
        r.status,
        Json(json!({
            "ok": false,
            "error": r.message,
            "code": r.code,
        })),
    )
        .into_response()
}

fn request_host(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::HOST).and_then(|v| v.to_str().ok())
}

async fn capabilities(State(s): State<Server>, headers: HeaderMap) -> Response {
    if !settings::is_allowed_by_env() {
        return api::ok(json!({ "available": false, "reason": "disabled-by-env" })).into_response();
    }
    let ctx = match load_access_context(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let browsers = locate::find_browsers().await;
    let host = request_host(&headers);
    let refused = settings::check_access(
        &headers,
        host,
        ctx.auth_enabled,
        &ctx.settings,
        &ctx.public_hosts,
        true,
    )
    .map(|r| r.code);
    let install_hint = if browsers.is_empty() {
        Some(locate::install_hint())
    } else {
        None
    };
    api::ok(json!({
        "available": !browsers.is_empty(),
        "enabled": ctx.settings.enabled,
        "browsers": browsers,
        "installHint": install_hint,
        "publicRequest": settings::is_public_tunnel_request(&headers, host, &ctx.public_hosts),
        "refused": refused,
        "state": s.web_browser.state_name(),
        "settings": ctx.settings.to_json(),
    }))
    .into_response()
}

async fn save_settings(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Response {
    let ctx = match load_access_context(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let host = request_host(&headers);
    if let Some(r) = settings::check_access(
        &headers,
        host,
        ctx.auth_enabled,
        &ctx.settings,
        &ctx.public_hosts,
        false,
    ) {
        return refuse_json(r);
    }
    let parsed_body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": "expected JSON"})),
            )
                .into_response()
        }
    };
    let next = settings::parse_settings(&parsed_body);
    if settings::is_public_tunnel_request(&headers, host, &ctx.public_hosts) {
        let cur = &ctx.settings;
        if next.allow_localhost != cur.allow_localhost
            || next.allow_lan != cur.allow_lan
            || next.allow_public_tunnel != cur.allow_public_tunnel
            || next.ai_control != cur.ai_control
            || next.browser_path != cur.browser_path
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "ok": false,
                    "error": "these settings can only be changed from the LAN or Tailscale",
                    "code": "public-access",
                })),
            )
                .into_response();
        }
    }
    if let Some(ref wanted) = next.browser_path {
        let browsers = locate::find_browsers().await;
        if !browsers.iter().any(|b| b.path == *wanted) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": "that browser was not found on this host"})),
            )
                .into_response();
        }
    }

    // `/settings` replaces the whole object, but never changes "Chats may use PPM's browser without asking": a Settings
    // page left open with an old copy of the row must not switch it back on. That switch has its own route below.
    persist_settings(&s, move |stored| settings::WebBrowserSettings { ai_without_asking: stored.ai_without_asking, ..next }).await
}

/// `PUT /api/web-browser/ai-without-asking` `{"enabled": bool}`: only the switch "Chats may use PPM's browser without
/// asking" (ppm/541). The Settings pane and the PPM Assistant's settings tool both use it; `/settings` leaves the switch
/// as stored, and this route leaves every other field as stored.
async fn save_ai_without_asking(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Response {
    let ctx = match load_access_context(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let host = request_host(&headers);
    if let Some(r) = settings::check_access(&headers, host, ctx.auth_enabled, &ctx.settings, &ctx.public_hosts, false) {
        return refuse_json(r);
    }
    // Same rule as `aiControl`: what lets AI chats in is not changed over a public link.
    if settings::is_public_tunnel_request(&headers, host, &ctx.public_hosts) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok": false, "error": "these settings can only be changed from the LAN or Tailscale", "code": "public-access"})),
        )
            .into_response();
    }
    let Some(enabled) = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["enabled"].as_bool()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": "expected {\"enabled\": true or false}"}))).into_response();
    };
    persist_settings(&s, move |stored| settings::WebBrowserSettings { ai_without_asking: enabled, ..stored.clone() }).await
}

/// Stores what `change` makes of the row as it is stored now and applies it to the running browser. The row is read and
/// written in one database call, so a switch the user turns off at the same moment is not turned back on.
async fn persist_settings(
    s: &Server,
    change: impl FnOnce(&settings::WebBrowserSettings) -> settings::WebBrowserSettings + Send + 'static,
) -> Response {
    let saved = api::db(s.clone(), move |db| {
        let stored = settings::parse_settings(&choices::read(db, "web_browser")?);
        let next = change(&stored);
        db.execute(
            "INSERT INTO settings(key,value) VALUES('web_browser',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [next.to_json().to_string()],
        )?;
        let settled = choices::settle_decided_in_settings(db)?;
        let share_host = choices::read(db, "share_host")?;
        Ok((next, settled, share_host))
    })
    .await;
    let (next, settled, share_host) = match saved {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let next_json = next.to_json();
    s.web_browser.apply_settings(s, &next, &share_host);
    if !next.allow_public_tunnel {
        s.web_browser.drop_public_viewers();
    }
    if next.enabled == Some(false) && s.web_browser.state_name() != "stopped" {
        s.web_browser.stop().await;
    }
    if settled {
        let _ = s
            .events
            .send(json!({"type": "feature-intros:changed", "change": "settings"}).to_string());
    }
    api::ok(next_json).into_response()
}

async fn list_downloads(State(s): State<Server>, headers: HeaderMap) -> Response {
    let ctx = match load_access_context(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = settings::check_access(
        &headers,
        request_host(&headers),
        ctx.auth_enabled,
        &ctx.settings,
        &ctx.public_hosts,
        true,
    ) {
        return refuse_json(r);
    }
    api::ok(json!(s.web_browser.downloads.list())).into_response()
}

async fn mint_download_ticket(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let ctx = match load_access_context(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = settings::check_access(
        &headers,
        request_host(&headers),
        ctx.auth_enabled,
        &ctx.settings,
        &ctx.public_hosts,
        true,
    ) {
        return refuse_json(r);
    }
    let Some(ticket) = s.web_browser.downloads.mint_ticket(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": "no such download"})),
        )
            .into_response();
    };
    api::ok(json!({ "url": format!("{}{ticket}", files::DOWNLOAD_TICKET_PREFIX) })).into_response()
}

async fn download_by_ticket(
    State(s): State<Server>,
    UrlPath(ticket): UrlPath<String>,
) -> Response {
    let dl_dir = cdp::downloads_dir(&s.home);
    let Some((path, name)) = s.web_browser.downloads.spend_ticket(&ticket, &dl_dir) else {
        return (
            StatusCode::GONE,
            Json(json!({"ok": false, "error": "this download link has expired"})),
        )
            .into_response();
    };
    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(_) => {
            return (
                StatusCode::GONE,
                Json(json!({"ok": false, "error": "this download link has expired"})),
            )
                .into_response()
        }
    };
    let len = file.metadata().await.ok().map(|m| m.len());
    let stream = futures_util::stream::unfold(file, |mut f| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 64 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    let mut resp = (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_DISPOSITION, files::attachment_header(&name)),
            (
                header::HeaderName::from_static("x-content-type-options"),
                "nosniff".to_string(),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                "sandbox".to_string(),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        Body::from_stream(stream),
    )
        .into_response();
    if let Some(n) = len {
        if let Ok(v) = header::HeaderValue::from_str(&n.to_string()) {
            resp.headers_mut().insert(header::CONTENT_LENGTH, v);
        }
    }
    resp
}

async fn upload_file(State(s): State<Server>, headers: HeaderMap, body: Body) -> Response {
    let ctx = match load_access_context(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = settings::check_access(
        &headers,
        request_host(&headers),
        ctx.auth_enabled,
        &ctx.settings,
        &ctx.public_hosts,
        true,
    ) {
        return refuse_json(r);
    }
    let content_len = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());
    if let Some(len) = content_len {
        if len > files::MAX_UPLOAD_BYTES {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({
                    "ok": false,
                    "error": format!("files over {} MB are not accepted", files::MAX_UPLOAD_BYTES / 1024 / 1024),
                })),
            )
                .into_response();
        }
    }
    // Bun's Fetch sets `req.raw.body = null` when a POST has no body (Content-Length: 0 or absent).
    let has_te = headers.contains_key(header::TRANSFER_ENCODING);
    if !has_te && matches!(content_len, None | Some(0)) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "empty upload"})),
        )
            .into_response();
    }
    let raw_name = headers
        .get("x-file-name")
        .and_then(|v| v.to_str().ok())
        .map(|raw| {
            percent_encoding::percent_decode_str(raw)
                .decode_utf8()
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| raw.to_string())
        })
        .unwrap_or_else(|| "file".into());
    let up_dir = cdp::uploads_dir(&s.home);
    match files::save_upload_stream(&up_dir, body, &raw_name).await {
        Ok(id) => api::ok(json!({ "id": id })).into_response(),
        Err(msg) => (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({"ok": false, "error": msg})),
        )
            .into_response(),
    }
}

async fn create_session(State(s): State<Server>, headers: HeaderMap) -> Response {
    let ctx = match load_access_context(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = settings::check_access(
        &headers,
        request_host(&headers),
        ctx.auth_enabled,
        &ctx.settings,
        &ctx.public_hosts,
        true,
    ) {
        return refuse_json(r);
    }
    let nonce = s.web_browser.nonces.mint();
    api::ok(json!({ "nonce": nonce, "wsPath": "/ws/web-browser" })).into_response()
}

async fn start_browser(State(s): State<Server>, headers: HeaderMap) -> Response {
    let ctx = match load_access_context(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = settings::check_access(
        &headers,
        request_host(&headers),
        ctx.auth_enabled,
        &ctx.settings,
        &ctx.public_hosts,
        true,
    ) {
        return refuse_json(r);
    }
    match s.web_browser.ensure_started(&s).await {
        Ok(()) => api::ok(json!({ "state": s.web_browser.state_name() })).into_response(),
        Err(err) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": err.message,
                "code": err.code,
            })),
        )
            .into_response(),
    }
}

async fn stop_browser(State(s): State<Server>, headers: HeaderMap) -> Response {
    let ctx = match load_access_context(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = settings::check_access(
        &headers,
        request_host(&headers),
        ctx.auth_enabled,
        &ctx.settings,
        &ctx.public_hosts,
        false,
    ) {
        return refuse_json(r);
    }
    s.web_browser.stop().await;
    api::ok(json!({ "state": s.web_browser.state_name() })).into_response()
}

async fn clear_data(State(s): State<Server>, headers: HeaderMap) -> Response {
    let ctx = match load_access_context(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = settings::check_access(
        &headers,
        request_host(&headers),
        ctx.auth_enabled,
        &ctx.settings,
        &ctx.public_hosts,
        false,
    ) {
        return refuse_json(r);
    }
    s.web_browser.stop().await;
    host::clear_data_dirs(&s.home);
    s.web_browser.downloads.clear();
    let status = s.web_browser.status_message(None);
    s.web_browser.broadcast(&status);
    api::ok(json!({ "cleared": true })).into_response()
}

/// `/ws/web-browser` upgrade handler (`src/server/index.ts` + `src/server/ws/web-browser.ts`).
pub async fn ws_upgrade(
    State(s): State<Server>,
    headers: HeaderMap,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
    ws: api::MaybeUpgrade,
) -> Response {
    let ctx = match load_access_context(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !api::ws_token_ok(&s, raw.as_deref(), ctx.auth_enabled) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }
    let host = request_host(&headers);
    if let Some(r) = settings::check_access(
        &headers,
        host,
        ctx.auth_enabled,
        &ctx.settings,
        &ctx.public_hosts,
        true,
    ) {
        return (r.status, format!("Forbidden: {}", r.message)).into_response();
    }
    let is_public = settings::is_public_tunnel_request(&headers, host, &ctx.public_hosts);
    let initial_settings = ctx.settings;
    let ws = match api::upgrade_of(ws) { Ok(w) => w, Err(r) => return r };
    ws.on_upgrade(move |mut socket| async move {
        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<host::OutboundControl>();
        let (frame_tx, mut frame_rx) = mpsc::channel::<Vec<u8>>(host::MAX_QUEUED_FRAMES);
        let mut authed = false;
        let mut viewer: Option<host::ViewerHandle> = None;
        // Input waits on Chrome; this task handles it in order while the loop keeps reading (input_queue.rs).
        let mut input: Option<(std::sync::Arc<input_queue::InputQueue>, tokio::task::JoinHandle<()>)> = None;
        let auth_deadline = tokio::time::sleep(WS_AUTH_DEADLINE);
        tokio::pin!(auth_deadline);

        loop {
            tokio::select! {
                biased;
                _ = &mut auth_deadline, if !authed => {
                    let _ = socket.send(Message::Close(Some(CloseFrame {
                        code: 1008,
                        reason: "expected auth message".into(),
                    }))).await;
                    break;
                }
                Some(ctrl) = ctrl_rx.recv() => {
                    match ctrl {
                        host::OutboundControl::Text(t) => {
                            if socket.send(Message::Text(t.into())).await.is_err() {
                                break;
                            }
                        }
                        host::OutboundControl::Close(code, reason) => {
                            let _ = socket.send(Message::Close(Some(CloseFrame {
                                code,
                                reason: reason.into(),
                            }))).await;
                            break;
                        }
                    }
                }
                Some(b) = frame_rx.recv() => {
                    if socket.send(Message::Binary(b.into())).await.is_err() {
                        break;
                    }
                }
                incoming = socket.recv() => {
                    match incoming {
                        Some(Ok(Message::Text(text))) => {
                            let parsed = protocol::parse_client_message(&text);
                            if !authed {
                                match parsed {
                                    Some(protocol::ClientMessage::Auth { nonce })
                                        if s.web_browser.nonces.consume(&nonce) =>
                                    {
                                        authed = true;
                                        let handle = host::ViewerHandle {
                                            id: uuid::Uuid::new_v4().to_string(),
                                            is_public,
                                            ctrl_tx: ctrl_tx.clone(),
                                            frame_tx: frame_tx.clone(),
                                        };
                                        s.web_browser.add_viewer(handle.clone(), &initial_settings);
                                        viewer = Some(handle.clone());
                                        let queue = std::sync::Arc::new(input_queue::InputQueue::default());
                                        let (s_in, v_in, q_in) = (s.clone(), handle.clone(), queue.clone());
                                        let worker = tokio::spawn(async move {
                                            // Closes the queue however the worker ends, a panic included,
                                            // so the reader's next push fails and the socket closes.
                                            let _closer = input_queue::CloseOnDrop(q_in.clone());
                                            while let Some(msg) = q_in.next().await {
                                                s_in.web_browser.on_client_message(&s_in.home, &v_in, msg).await;
                                            }
                                        });
                                        input = Some((queue, worker));
                                        let s_c = s.clone();
                                        tokio::spawn(async move {
                                            if let Err(err) = s_c.web_browser.ensure_started(&s_c).await {
                                                handle.send_json(&json!({
                                                    "type": "error",
                                                    "code": err.code,
                                                    "message": err.message,
                                                }));
                                            }
                                        });
                                    }
                                    _ => {
                                        let _ = socket.send(Message::Close(Some(CloseFrame {
                                            code: 1008,
                                            reason: "invalid or expired session nonce".into(),
                                        }))).await;
                                        break;
                                    }
                                }
                            } else if let (Some(msg), Some(v)) = (parsed, viewer.as_ref()) {
                                if input_queue::handled_by_reader(&msg) {
                                    s.web_browser.on_client_message(&s.home, v, msg).await;
                                } else if let Some((queue, _)) = input.as_ref() {
                                    if !queue.push(msg) {
                                        log_warn!("web-browser", "viewer input stopped being handled (backlog of {} or its task ended); closing the socket", input_queue::MAX_PENDING);
                                        let _ = socket.send(Message::Close(Some(CloseFrame {
                                            code: 1011,
                                            reason: "input backlog".into(),
                                        }))).await;
                                        break;
                                    }
                                }
                            }
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                        _ => {}
                    }
                }
            }
        }
        if let Some((queue, worker)) = input {
            // Unsent input is dropped; the message in hand finishes before the viewer goes, as when the loop awaited it.
            queue.close();
            if let Err(e) = worker.await {
                if e.is_panic() {
                    log_error!("web-browser", "viewer input task panicked: {e}");
                }
            }
        }
        if let Some(v) = viewer {
            s.web_browser.remove_viewer(&v.id);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn settings_parser_clamps_and_drops_unknown() {
        let s = settings::parse_settings(&json!({
            "enabled": true,
            "maxTabs": 99,
            "idleStopMinutes": 0,
            "autoFps": false,
            "fpsCap": 2,
            "jpegQuality": 200,
            "allowLocalhost": false,
            "browserPath": "   ",
            "extra": "ignored",
        }));
        assert_eq!(s.enabled, Some(true));
        assert_eq!(s.max_tabs, 8);
        assert_eq!(s.idle_stop_minutes, 2);
        assert!(!s.auto_fps);
        assert_eq!(s.fps_cap, 5);
        assert_eq!(s.jpeg_quality, 85);
        assert!(!s.allow_localhost);
        assert_eq!(s.browser_path, None);
    }

    #[test]
    fn public_tunnel_and_tailnet_serve_guard() {
        let mut h = HeaderMap::new();
        assert!(!settings::is_public_tunnel_request(&h, Some("127.0.0.1:8303"), &[]));

        h.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4"));
        assert!(settings::is_public_tunnel_request(&h, Some("127.0.0.1:8303"), &[]));

        // Tailscale Serve over *.ts.net is tailnet, not public.
        h.insert("tailscale-user-login", HeaderValue::from_static("alice@example"));
        assert!(!settings::is_public_tunnel_request(&h, Some("box.tail123.ts.net"), &[]));

        // Funnel header overrides Tailscale Serve.
        h.insert("tailscale-funnel-request", HeaderValue::from_static("1"));
        assert!(settings::is_public_tunnel_request(&h, Some("box.tail123.ts.net"), &[]));
    }

    #[test]
    fn nonce_is_consume_once() {
        let store = settings::NonceStore::default();
        let n = store.mint();
        assert!(store.consume(&n));
        assert!(!store.consume(&n));
        assert!(!store.consume("nonexistent"));
    }

    #[test]
    fn address_resolution_blocks_non_http_schemes() {
        assert!(matches!(protocol::resolve_address("file:///etc/passwd"), protocol::AddressResult::Scheme));
        assert!(matches!(protocol::resolve_address("javascript:alert(1)"), protocol::AddressResult::Scheme));
        assert!(matches!(protocol::resolve_address("chrome://settings"), protocol::AddressResult::Scheme));
        assert!(matches!(protocol::resolve_address("   "), protocol::AddressResult::Empty));
        match protocol::resolve_address("localhost:3000/app") {
            protocol::AddressResult::Ok(u) => assert_eq!(u, "http://localhost:3000/app"),
            _ => panic!("expected http://localhost:3000/app"),
        }
        match protocol::resolve_address("about:blank") {
            protocol::AddressResult::Ok(u) => assert_eq!(u, "about:blank"),
            _ => panic!("expected about:blank"),
        }
    }

    #[test]
    fn download_ticket_and_filename_sanitization() {
        let dm = files::DownloadManager::default();
        assert_eq!(dm.mint_ticket("missing"), None);
        dm.on_will_begin("g1".into(), "report.pdf".into());
        assert_eq!(dm.mint_ticket("g1"), None); // still in progress
        dm.on_progress("g1", 100, Some(100), "completed");
        let ticket = dm.mint_ticket("g1").unwrap();
        assert!(dm.is_ticket(&ticket));
        let dir = tempfile::tempdir().unwrap();
        let (path, name) = dm.spend_ticket(&ticket, dir.path()).unwrap();
        assert_eq!(path, dir.path().join("g1"));
        assert_eq!(name, "report.pdf");
        assert!(!dm.is_ticket(&ticket));
        assert!(dm.spend_ticket(&ticket, dir.path()).is_none());

        assert_eq!(files::clean_file_name("..\\..\\evil:name?.txt"), "evil_name_.txt");
        assert_eq!(files::clean_file_name("..."), "file");
    }

    #[test]
    fn orphan_pid_rejects_nonpositive_and_overflow() {
        assert!(cdp::parse_positive_pid(&json!(0)).is_none());
        assert!(cdp::parse_positive_pid(&json!(-5)).is_none());
        assert!(cdp::parse_positive_pid(&json!(i64::from(i32::MAX) + 1)).is_none());
        assert!(cdp::parse_positive_pid(&json!(u64::MAX)).is_none());
        assert!(cdp::parse_positive_pid(&json!("1234")).is_none());
        assert_eq!(
            cdp::parse_positive_pid(&json!(42)).map(|p| p.as_raw_nonzero().get()),
            Some(42)
        );
    }

    #[test]
    fn egress_policy_enforces_metadata_own_port_and_private_rules() {
        use std::collections::HashSet;
        use std::net::{IpAddr, Ipv4Addr};
        let opts = egress::EgressOptions {
            allow_localhost: true,
            allow_lan: false,
            blocked_local_ports: HashSet::from([8080]),
            blocked_host_names: HashSet::new(),
        };
        assert_eq!(
            egress::check_ip_policy(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 80, None, &opts),
            Err("metadata")
        );
        assert_eq!(
            egress::check_ip_policy(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080, None, &opts),
            Err("own-port")
        );
        assert_eq!(
            egress::check_ip_policy(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000, Some("evil.example"), &opts),
            Err("public-name-inward")
        );
        assert_eq!(
            egress::check_ip_policy(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)), 80, None, &opts),
            Err("private-address")
        );
        assert!(egress::check_ip_policy(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000, Some("localhost"), &opts).is_ok());
    }

    #[test]
    fn protocol_frame_ack_preserves_2_pow_32_and_env_flag_parses() {
        let parsed = protocol::parse_client_message(r#"{"type":"frame.ack","seq":4294967296}"#);
        assert!(matches!(
            parsed,
            Some(protocol::ClientMessage::FrameAck { seq: 4_294_967_296 })
        ));
        assert!(!settings::is_allowed_by_env_value(Some("0")));
        assert!(!settings::is_allowed_by_env_value(Some("false")));
        assert!(settings::is_allowed_by_env_value(Some("1")));
        assert!(settings::is_allowed_by_env_value(None));
    }

    #[test]
    fn stalled_viewer_binary_queue_is_bounded_while_control_still_delivers() {
        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel();
        let (frame_tx, mut frame_rx) = mpsc::channel(host::MAX_QUEUED_FRAMES);
        let viewer = host::ViewerHandle {
            id: "v-stalled".into(),
            is_public: false,
            ctrl_tx,
            frame_tx,
        };
        let mut accepted = 0usize;
        for i in 0..20u8 {
            if viewer.send_binary(vec![1, i]) {
                accepted += 1;
            }
        }
        assert_eq!(accepted, host::MAX_QUEUED_FRAMES);
        viewer.send_json(&json!({"type": "status", "state": "running"}));
        assert!(matches!(ctrl_rx.try_recv(), Ok(host::OutboundControl::Text(_))));
        let mut drained = 0usize;
        while frame_rx.try_recv().is_ok() {
            drained += 1;
        }
        assert_eq!(drained, host::MAX_QUEUED_FRAMES);
    }

    #[test]
    fn dropped_jpeg_does_not_charge_in_flight_and_keeps_chrome_ack_accounting() {
        let mut pacer = host::PacerState::default();
        pacer.note_chrome_frame(true, 10);
        assert_eq!(pacer.in_flight, 1);
        assert_eq!(pacer.chrome_unacked, 1);
        // Dropped frame (stalled viewer queue full): in_flight unchanged, chrome_unacked still advances.
        pacer.note_chrome_frame(false, 11);
        assert_eq!(pacer.in_flight, 1);
        assert_eq!(pacer.chrome_unacked, 2);
    }

    #[test]
    fn link_monitor_and_scale_choice_match_ts_thresholds() {
        let mut link = host::LinkMonitor::default();
        // Fast link: never limited -> None -> scale 1.0
        link.on_viewer_ack(1000);
        link.on_viewer_ack(1050);
        link.on_viewer_ack(1100);
        assert_eq!(link.link_fps(1100), None);
        assert_eq!(host::choose_scale(true, link.link_fps(1100), 30.0), 1.0);

        // Slow limited link (~4 fps): 4 / 0.57 = 7.0 < 12 -> scale 0.5 while moving, 1.0 when still
        link.reset();
        link.on_viewer_limited(1000);
        link.on_viewer_ack(1000);
        link.on_viewer_ack(1250);
        link.on_viewer_ack(1500);
        let fps = link.link_fps(1500).unwrap();
        assert!((fps - 4.0).abs() < 0.01);
        assert_eq!(host::choose_scale(true, Some(fps), 30.0), 0.5);
        assert_eq!(host::choose_scale(false, Some(fps), 30.0), 1.0);

        // Medium limited link (~8 fps): 8 / 0.57 = 14.0 >= 12 -> scale 0.75
        assert_eq!(host::choose_scale(true, Some(8.0), 30.0), 0.75);
    }
}
