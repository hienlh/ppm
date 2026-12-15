//! P10 Remote Desktop family: all 12 `/api/remote-desktop/*` HTTP routes and
//! `/ws/remote-desktop` WebSocket endpoint (`src/server/routes/remote-desktop.ts`,
//! `src/server/ws/remote-desktop.ts`, `src/services/remote-desktop/*`).
pub(crate) mod backend;
#[cfg(any(target_os = "macos", test))]
pub(crate) mod darwin_input;
pub(crate) mod displays_win32;
pub(crate) mod host;
pub(crate) mod quality;
pub(crate) mod relay;
#[cfg(any(windows, test))]
pub(crate) mod secure_screen;
pub(crate) mod session;
#[cfg(any(windows, test))]
pub(crate) mod win32_capture;
#[cfg(any(windows, test))]
pub(crate) mod win32_input;
#[cfg(any(windows, test))]
pub(crate) mod win32_integrity;
#[cfg(any(windows, test))]
pub(crate) mod win32_session;
#[cfg(any(windows, test))]
pub(crate) mod win32_session_row;
pub(crate) mod win32_helper;
#[cfg(any(windows, test))]
pub(crate) mod win32_host;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod x11_text;

use crate::{api, bootstrap::choices, Server};
use axum::{
    body::Body,
    extract::{
        ws::{CloseFrame, Message},
        Path as UrlPath, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct RemoteDesktopState {
    pub nonces: Arc<session::RemoteDesktopNonceStore>,
    pub hub: Arc<session::RemoteDesktopSessionHub>,
    pub whep: Arc<relay::WhepTicketRegistry>,
    pub relay_installer: Arc<relay::RelayInstallerState>,
    pub ffmpeg_installer: Arc<host::FfmpegInstallerState>,
    pub(crate) helper: Arc<win32_helper::service::HelperService>,
    pub(crate) lease: Arc<win32_helper::lease::VirtualDisplayLease>,
    pub backend: Arc<dyn backend::HostBackend>,
}

impl Default for RemoteDesktopState {
    fn default() -> Self {
        let helper: Arc<win32_helper::service::HelperService> = Arc::default();
        let lease = win32_helper::lease::VirtualDisplayLease::new(Arc::new(win32_helper::lease::RealLeaseDeps::new(helper.clone())));
        Self {
            nonces: Arc::default(),
            hub: Arc::default(),
            whep: Arc::default(),
            relay_installer: Arc::default(),
            ffmpeg_installer: Arc::default(),
            helper,
            lease,
            backend: Arc::new(backend::SystemHostBackend),
        }
    }
}

/// Server start: the helper stages into this PPM folder, and a virtual display a previous run turned
/// on and never turned off (it died mid-session) is turned off (`registerRemoteDesktopExitSweep`).
pub(crate) fn start(s: &Server) {
    s.remote_desktop.helper.bind_home(&s.home);
    if host::node_platform() == "win32" {
        let lease = s.remote_desktop.lease.clone();
        tokio::spawn(async move { lease.sweep_on_startup().await });
    }
}

pub fn routes() -> Router<Server> {
    let r = Router::new()
        .route("/capabilities", get(capabilities))
        .route(
            "/requirements/ffmpeg/install",
            get(get_ffmpeg_install).post(post_ffmpeg_install),
        )
        .route("/requirements/{id}/{action}", post(post_requirement_action))
        .route("/headless-helper", get(get_headless_helper))
        .route("/headless-helper/rescue", get(get_headless_helper_rescue))
        .route("/headless-helper/{kind}", post(post_headless_helper_kind))
        .route("/session", post(create_session))
        .route("/whep/{ticket}", post(whep_proxy))
        .route("/relay", get(get_relay))
        .route("/relay/install", post(post_relay_install))
        .route("/relay/uninstall", post(post_relay_uninstall))
        .fallback(crate::static_files::unmatched_req)
        .method_not_allowed_fallback(crate::static_files::unmatched_req);
    Router::new().nest("/api/remote-desktop", r)
}

fn err_json(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "ok": false, "error": msg }))).into_response()
}

async fn load_auth_enabled(s: &Server) -> Result<bool, Response> {
    api::db(s.clone(), |db| {
        Ok(choices::read(db, "auth")?["enabled"]
            .as_bool()
            .unwrap_or(true))
    })
    .await
    .map_err(|e| e.into_response())
}

fn host_only(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('[') {
        let end = trimmed.find(']')?;
        return Some(trimmed[..=end].to_string());
    }
    Some(trimmed.split(':').next().unwrap_or("").to_string())
}

fn assert_session_allowed(headers: &HeaderMap, auth_enabled: bool) -> Option<Response> {
    if !host::is_remote_desktop_enabled() {
        return Some(err_json(
            StatusCode::NOT_FOUND,
            "remote desktop is disabled on this host (REMOTE_DESKTOP_ENABLED=0)",
        ));
    }
    if !auth_enabled {
        return Some(err_json(
            StatusCode::FORBIDDEN,
            "remote desktop requires PPM authentication to be enabled",
        ));
    }
    if let Some(origin_hdr) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let origin_host = url::Url::parse(origin_hdr)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()));
        let req_host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .and_then(host_only);
        match (origin_host, req_host) {
            (Some(oh), Some(rh)) if oh == rh => {}
            _ => return Some(err_json(StatusCode::FORBIDDEN, "cross-origin request rejected")),
        }
    }
    None
}

async fn capabilities(State(s): State<Server>) -> Response {
    if !host::is_remote_desktop_enabled() {
        return err_json(StatusCode::NOT_FOUND, "remote desktop is disabled");
    }
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    api::ok(host::build_capabilities(auth_enabled, s.remote_desktop.backend.as_ref(), &s.remote_desktop.helper).await)
        .into_response()
}

async fn get_ffmpeg_install(State(s): State<Server>, headers: HeaderMap) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    api::ok(json!(s.remote_desktop.ffmpeg_installer.get_status())).into_response()
}

async fn post_ffmpeg_install(State(s): State<Server>, headers: HeaderMap) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    match s.remote_desktop.ffmpeg_installer.start() {
        Ok(st) => {
            let code = if st.state == "installing" {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            };
            (code, Json(json!({ "ok": true, "data": st }))).into_response()
        }
        Err(msg) => err_json(StatusCode::BAD_REQUEST, &msg),
    }
}

async fn post_requirement_action(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath((id, action)): UrlPath<(String, String)>,
) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    if !host::HOST_ACTIONS.contains(&action.as_str()) {
        return err_json(StatusCode::NOT_FOUND, "unknown action");
    }
    match host::run_host_action(&id, &action, &s.remote_desktop.helper, &s.remote_desktop.lease).await {
        Some(res) => api::ok(res).into_response(),
        None => err_json(StatusCode::NOT_FOUND, "this requirement has no host action"),
    }
}

async fn get_headless_helper(State(s): State<Server>, headers: HeaderMap) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    api::ok(s.remote_desktop.helper.status(false).await).into_response()
}

async fn get_headless_helper_rescue(State(s): State<Server>, headers: HeaderMap) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    let helper = &s.remote_desktop.helper;
    api::ok(json!({ "armed": helper.rescue_state(), "notice": helper.rescue_notice() })).into_response()
}

async fn post_headless_helper_kind(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(kind): UrlPath<String>,
) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    if kind == "confirm" {
        return api::ok(s.remote_desktop.helper.run_action("Confirm").await.to_json()).into_response();
    }
    if kind != "install" && kind != "uninstall" {
        return err_json(StatusCode::NOT_FOUND, "unknown helper action");
    }
    match s.remote_desktop.helper.start_job(&kind) {
        Ok(job) => (StatusCode::ACCEPTED, Json(json!({ "ok": true, "data": job }))).into_response(),
        Err(msg) => err_json(StatusCode::BAD_REQUEST, &msg),
    }
}

async fn create_session(State(s): State<Server>, headers: HeaderMap) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    let nonce = s.remote_desktop.nonces.mint();
    api::ok(json!({
        "nonce": nonce,
        "wsPath": "/ws/remote-desktop",
    }))
    .into_response()
}

async fn whep_proxy(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(ticket): UrlPath<String>,
    body: Body,
) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    let Some(target) = s.remote_desktop.whep.resolve(&ticket) else {
        return err_json(StatusCode::NOT_FOUND, "unknown or expired WebRTC ticket");
    };
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !ct.starts_with("application/sdp") {
        return err_json(StatusCode::UNSUPPORTED_MEDIA_TYPE, "expected application/sdp");
    }

    // Stream body with strict 64 KiB cap (matches TS `MAX_SDP_BYTES = 64 * 1024`).
    let mut offer = Vec::new();
    let mut stream = body.into_data_stream();
    while let Some(chunk_res) = stream.next().await {
        let Ok(chunk) = chunk_res else {
            return err_json(StatusCode::BAD_REQUEST, "failed reading SDP offer");
        };
        if offer.len() + chunk.len() > relay::MAX_SDP_BYTES {
            return err_json(StatusCode::PAYLOAD_TOO_LARGE, "SDP offer too large");
        }
        offer.extend_from_slice(&chunk);
    }

    match relay::proxy_whep_offer(&target, &offer).await {
        Ok((status, answer_body)) if (200..300).contains(&status) => (
            StatusCode::CREATED,
            [
                (header::CONTENT_TYPE, "application/sdp"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            answer_body,
        )
            .into_response(),
        Ok((status, _)) => err_json(
            StatusCode::BAD_GATEWAY,
            &format!("relay rejected the offer ({status})"),
        ),
        Err(msg) => err_json(StatusCode::BAD_GATEWAY, &msg),
    }
}

async fn get_relay(State(s): State<Server>, headers: HeaderMap) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    api::ok(s.remote_desktop.relay_installer.status(&s.home)).into_response()
}

async fn post_relay_install(State(s): State<Server>, headers: HeaderMap) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    match s
        .remote_desktop
        .relay_installer
        .start_install((*s.home).clone())
    {
        Ok(job) => api::ok(json!(job)).into_response(),
        Err(msg) => err_json(StatusCode::CONFLICT, &msg),
    }
}

async fn post_relay_uninstall(State(s): State<Server>, headers: HeaderMap) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    match s.remote_desktop.relay_installer.uninstall(&s.home) {
        Ok(true) => api::ok(json!({ "removed": true })).into_response(),
        Ok(false) => err_json(StatusCode::CONFLICT, "this copy was not installed by PPM"),
        Err(msg) => err_json(StatusCode::CONFLICT, &msg),
    }
}

// -----------------------------------------------------------------------------
// `/ws/remote-desktop` WebSocket upgrade & per-message lifecycle
// -----------------------------------------------------------------------------

pub async fn ws_upgrade(
    State(s): State<Server>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
    ws: api::MaybeUpgrade,
) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !api::ws_token_ok(&s, raw.as_deref(), auth_enabled) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }
    if !host::is_remote_desktop_enabled() {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    if !auth_enabled {
        return (
            StatusCode::FORBIDDEN,
            "Forbidden: remote desktop requires PPM authentication to be enabled",
        )
            .into_response();
    }
    let ws = match api::upgrade_of(ws) { Ok(w) => w, Err(r) => return r };

    ws.on_upgrade(move |mut socket| async move {
        s.remote_desktop.hub.on_socket_open();
        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<session::OutboundControl>();
        let (frame_tx, mut frame_rx) =
            mpsc::channel::<Vec<u8>>(session::MAX_QUEUED_VIDEO_FRAMES);
        let queued_bytes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let closed = Arc::new(AtomicBool::new(false));
        let mut authed = false;
        let mut active_session: Option<Arc<session::RemoteDesktopSession>> = None;

        async fn send_close(
            socket: &mut axum::extract::ws::WebSocket,
            code: u16,
            reason: &str,
        ) {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code,
                    reason: reason.to_string().into(),
                })))
                .await;
        }

        // Re-check flag & auth on open (matches TS `guardOrClose`)
        if !host::is_remote_desktop_enabled() {
            send_close(&mut socket, 1008, "remote desktop is disabled").await;
            s.remote_desktop.hub.on_socket_close();
            return;
        }
        if !load_auth_enabled(&s).await.unwrap_or(false) {
            send_close(
                &mut socket,
                1008,
                "remote desktop requires PPM authentication to be enabled",
            )
            .await;
            s.remote_desktop.hub.on_socket_close();
            return;
        }

        loop {
            tokio::select! {
                biased;
                ctrl = ctrl_rx.recv() => {
                    match ctrl {
                        Some(session::OutboundControl::Text(txt)) => {
                            if socket.send(Message::Text(txt.into())).await.is_err() {
                                break;
                            }
                        }
                        Some(session::OutboundControl::Close(code, reason)) => {
                            send_close(&mut socket, code, &reason).await;
                            break;
                        }
                        None => break,
                    }
                }
                frame = frame_rx.recv() => {
                    match frame {
                        Some(bin) => {
                            session::RemoteDesktopSocketHandle::note_dequeued(&queued_bytes, bin.len());
                            if socket.send(Message::Binary(bin.into())).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                incoming = socket.recv() => {
                    let Some(Ok(msg)) = incoming else {
                        break;
                    };
                    let text = match msg {
                        Message::Text(t) => t.to_string(),
                        Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                        Message::Close(_) => break,
                        Message::Ping(_) | Message::Pong(_) => continue,
                    };

                    if !host::is_remote_desktop_enabled() {
                        send_close(&mut socket, 1008, "remote desktop is disabled").await;
                        break;
                    }
                    if !load_auth_enabled(&s).await.unwrap_or(false) {
                        send_close(
                            &mut socket,
                            1008,
                            "remote desktop requires PPM authentication to be enabled",
                        )
                        .await;
                        break;
                    }

                    if !authed {
                        let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
                            send_close(&mut socket, 1008, "expected auth message").await;
                            break;
                        };
                        let nonce = if parsed.get("type").and_then(Value::as_str) == Some("auth") {
                            parsed.get("nonce").and_then(Value::as_str)
                        } else {
                            None
                        };
                        let Some(nonce) = nonce else {
                            send_close(&mut socket, 1008, "invalid or expired session nonce").await;
                            break;
                        };
                        if !s.remote_desktop.nonces.consume(nonce) {
                            send_close(&mut socket, 1008, "invalid or expired session nonce").await;
                            break;
                        }
                        authed = true;
                        let handle = session::RemoteDesktopSocketHandle {
                            ctrl_tx: ctrl_tx.clone(),
                            frame_tx: frame_tx.clone(),
                            queued_bytes: queued_bytes.clone(),
                            closed: closed.clone(),
                        };
                        let opts = session::CreateSessionOpts {
                            display_id: parsed
                                .get("displayId")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            show_cursor: parsed.get("cursor").and_then(Value::as_bool) != Some(false),
                            encoder: parsed
                                .get("codec")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            webrtc: parsed.get("webrtc").and_then(Value::as_bool) == Some(true),
                            display_lease: Some(s.remote_desktop.lease.clone()),
                            quality: parsed.get("quality").cloned(),
                        };
                        match s
                            .remote_desktop
                            .hub
                            .start_session(
                                (*s.home).clone(),
                                handle,
                                s.remote_desktop.whep.clone(),
                                s.remote_desktop.relay_installer.active_relays.clone(),
                                s.remote_desktop.backend.clone(),
                                opts,
                            )
                            .await
                        {
                            Ok(sess) => active_session = Some(sess),
                            Err(e) => {
                                let _ = socket
                                    .send(Message::Text(
                                        json!({ "type": "error", "message": e })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await;
                                send_close(&mut socket, 1011, "capture failed to start").await;
                                break;
                            }
                        }
                    } else if let Some(ref sess) = active_session {
                        sess.handle_message(&text).await;
                    }
                }
            }
        }

        closed.store(true, Ordering::SeqCst);
        if let Some(sess) = active_session {
            let id = sess.id.clone();
            let _ = sess.close("socket-closed");
            s.remote_desktop.hub.remove_if_current(&id);
        }
        s.remote_desktop.hub.on_socket_close();
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn quality_ladder_custom_bitrates_and_adaptive_scale() {
        assert_eq!(quality::base_bitrate_kbps(1920, 1080), 2073);
        assert_eq!(quality::base_bitrate_kbps(3440, 1440), 4000);
        assert_eq!(quality::base_bitrate_kbps(0, 0), 1);
        assert_eq!(quality::ratio_bitrate_arg(1.5, 3440, 1440), "6000k");
        assert_eq!(quality::custom_bitrate_arg(50, 1920, 1080), "2073k");
        assert_eq!(quality::clamp_custom_quality_percent(Some(9999.0), false), 100);
        assert_eq!(quality::clamp_custom_quality_percent(Some(9999.0), true), 2000);
        assert_eq!(quality::clamp_custom_fps(Some(2.0)), 5);
        assert_eq!(quality::clamp_custom_fps(Some(240.0)), 120);
        assert_eq!(quality::QualityPresetId::parse(Some("toString")), None);
        assert_eq!(
            quality::QualityPresetId::parse(Some("low")),
            Some(quality::QualityPresetId::Low)
        );

        let mut st = quality::AdaptiveState::initial(1_000);
        st.note_backpressure(12_000);
        st.note_backpressure(12_500);
        st.note_backpressure(13_000);
        let degraded = st.next_ratio_scale(1.0, 13_000).unwrap();
        assert!((degraded - 0.6).abs() < 1e-6);
        let recovered = st.next_ratio_scale(0.6, 35_000).unwrap();
        assert!((recovered - 1.0).abs() < 1e-6);
    }

    #[test]
    fn linux_session_prefers_wayland_over_x11_unless_x11_declared() {
        let mut env = HashMap::new();
        env.insert("WAYLAND_DISPLAY".into(), "wayland-0".into());
        env.insert("DISPLAY".into(), ":0".into());
        env.insert("XDG_RUNTIME_DIR".into(), "/tmp/rt".into());
        assert!(matches!(
            host::detect_linux_session_with_env(Some(&env)),
            Some(host::LinuxSession::Wayland { .. })
        ));

        env.insert("XDG_SESSION_TYPE".into(), "x11".into());
        assert!(matches!(
            host::detect_linux_session_with_env(Some(&env)),
            Some(host::LinuxSession::X11 { .. })
        ));
    }

    #[test]
    fn mediamtx_config_keeps_rtsp_and_whep_on_loopback_and_disables_other_protocols() {
        let cfg = relay::build_mediamtx_config(19001, 19002, 19003, "sdeadbeef");
        assert!(cfg.contains("rtspAddress: 127.0.0.1:19001"));
        assert!(cfg.contains("webrtcAddress: 127.0.0.1:19002"));
        assert!(cfg.contains("webrtcLocalUDPAddress: :19003"));
        assert!(cfg.contains("rtmp: no"));
        assert!(cfg.contains("hls: no"));
        assert!(cfg.contains("api: no"));
        assert!(cfg.contains("  sdeadbeef:"));
        assert!(relay::mediamtx_asset("linux", "x64").is_some());
        assert!(relay::mediamtx_asset("win32", "arm64").is_none());
    }

    #[test]
    fn ogg_opus_demuxer_parses_header_skips_tags_and_emits_packets() {
        fn make_page(header_type: u8, segments: &[&[u8]]) -> Vec<u8> {
            let mut page = Vec::new();
            page.extend_from_slice(b"OggS");
            page.push(0); // version
            page.push(header_type);
            page.extend_from_slice(&[0u8; 20]); // granule + serial + seq + crc
            page.push(segments.len() as u8);
            for s in segments {
                page.push(s.len() as u8);
            }
            for s in segments {
                page.extend_from_slice(s);
            }
            page
        }
        let mut head = Vec::from(&b"OpusHead"[..]);
        head.push(1); // version
        head.push(2); // channels
        head.extend_from_slice(&312u16.to_le_bytes());
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        let tags = b"OpusTags\x04\0\0\0test\0\0\0\0";
        let audio_pkt = b"\xfc\x01\x02\x03";

        let mut demux = host::OggOpusDemuxer::default();
        let mut stream = make_page(2, &[&head]);
        stream.extend(make_page(0, &[tags]));
        stream.extend(make_page(0, &[audio_pkt]));
        let pkts = demux.push(&stream);
        assert_eq!(demux.info.unwrap().channels, 2);
        assert_eq!(pkts, vec![audio_pkt.to_vec()]);
    }

    #[tokio::test]
    async fn whep_proxy_forwards_loopback_sdp_and_blocks_non_loopback() {
        let err = relay::proxy_whep_offer("http://192.0.2.1:8889/s1/whep", b"v=0")
            .await
            .unwrap_err();
        assert!(err.contains("loopback"));

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                // Read the whole request, body included: closing with the offer still unread makes macOS reset
                // the connection, and the proxy then reads that reset instead of the answer.
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                while !got.windows(9).any(|w| w == b"s=offer\r\n") {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                    }
                }
                let answer = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=answer\r\n";
                let resp = format!(
                    "HTTP/1.1 201 Created\r\nContent-Type: application/sdp\r\nLocation: http://127.0.0.1:{port}/secret-session\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let target = format!("http://127.0.0.1:{port}/s1/whep");
        let (status, body) = relay::proxy_whep_offer(&target, b"v=0\r\ns=offer\r\n")
            .await
            .unwrap();
        assert_eq!(status, 201);
        assert!(String::from_utf8_lossy(&body).contains("s=answer"));
    }

    #[tokio::test]
    async fn relay_installer_rejects_concurrent_start_and_refuses_uninstall_while_active() {
        let dir = std::env::temp_dir().join(format!("ppm-relay-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(relay::mediamtx_bin_dir(&dir)).unwrap();
        let fake_bin = relay::mediamtx_bin_dir(&dir).join(relay::mediamtx_binary_name());
        std::fs::write(&fake_bin, "#!/bin/sh\nexit 0\n").unwrap();

        let installer = relay::RelayInstallerState::default();
        // While an active relay counter is > 0, uninstall is refused cleanly.
        installer.active_relays.fetch_add(1, Ordering::SeqCst);
        let err = installer.uninstall(&dir).unwrap_err();
        assert!(err.contains("using the relay"));
        installer.active_relays.fetch_sub(1, Ordering::SeqCst);

        // Once inactive, bundled relay uninstalls cleanly.
        assert_eq!(installer.uninstall(&dir).unwrap(), true);
        assert!(!fake_bin.exists());
        // Second uninstall sees no bundled copy -> Ok(false).
        assert_eq!(installer.uninstall(&dir).unwrap(), false);

        // Concurrent install start: first takes the single-flight slot, second immediately gets Err.
        let j1 = installer.start_install(dir.clone()).unwrap();
        assert!(!j1.done);
        let dup = installer.start_install(dir.clone()).unwrap_err();
        assert_eq!(dup, "An install is already running");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nonces_and_whep_tickets_enforce_consume_once_and_release() {
        let nonces = session::RemoteDesktopNonceStore::default();
        let n = nonces.mint();
        assert!(nonces.consume(&n));
        assert!(!nonces.consume(&n));

        let whep = relay::WhepTicketRegistry::default();
        let t = whep.register("http://127.0.0.1:19999/s1/whep".into());
        assert_eq!(
            whep.resolve(&t).as_deref(),
            Some("http://127.0.0.1:19999/s1/whep")
        );
        whep.release(&t);
        assert_eq!(whep.resolve(&t), None);
    }

    #[cfg(unix)]
    #[derive(Debug, Clone, PartialEq)]
    enum BackendEvent {
        PortalStart { draw_mouse: bool, node_id: u32 },
        PortalStop { node_id: u32 },
        Pointer { x: f64, y: f64, button: Option<String>, down: Option<bool> },
        Wheel(f64),
        Key { code: String, down: bool },
        Text(String),
        ReleaseAllModifiers,
        ReleaseInput,
        PrivacyEngage { blanked: bool },
        PrivacyRelease,
        SetResolution(String),
    }

    #[cfg(unix)]
    struct DisposableBackendState {
        session: Option<host::LinuxSession>,
        x11_probe: host::X11Probe,
        gst: backend::GstElements,
        uinput_writable: bool,
        input_available: bool,
        next_node_id: u32,
        privacy_conflict: Option<String>,
        privacy_blanked: bool,
        output: Option<String>,
        modes: Vec<host::HostMode>,
        events: Vec<BackendEvent>,
    }

    #[cfg(unix)]
    struct TrackedDisposableBackend {
        inner: Arc<std::sync::Mutex<DisposableBackendState>>,
    }

    #[cfg(unix)]
    impl TrackedDisposableBackend {
        fn new(inner: Arc<std::sync::Mutex<DisposableBackendState>>) -> Arc<Self> {
            Arc::new(Self { inner })
        }

        fn events(&self) -> Vec<BackendEvent> {
            self.inner.lock().unwrap().events.clone()
        }
    }

    #[cfg(unix)]
    impl backend::HostBackend for TrackedDisposableBackend {
        fn detect_session(&self) -> Option<host::LinuxSession> {
            self.inner.lock().unwrap().session.clone()
        }
        fn probe_x11(&self, _display: &str) -> host::X11Probe {
            self.inner.lock().unwrap().x11_probe.clone()
        }
        fn list_displays(&self) -> Vec<host::RemoteDisplay> {
            let g = self.inner.lock().unwrap();
            if !g.x11_probe.displays.is_empty() {
                return g.x11_probe.displays.clone();
            }
            if let Some(cur) = g.modes.iter().find(|m| m.current) {
                return vec![host::RemoteDisplay {
                    id: g.output.clone().unwrap_or_else(|| "DP-1".into()),
                    label: g.output.clone().unwrap_or_else(|| "DP-1".into()),
                    primary: true,
                    x: 0,
                    y: 0,
                    width: cur.width,
                    height: cur.height,
                    capture_index: 0,
                }];
            }
            Vec::new()
        }
        fn uinput_writable(&self) -> bool {
            self.inner.lock().unwrap().uinput_writable
        }
        fn probe_gst_elements(&self) -> backend::BoxFuture<'_, backend::GstElements> {
            let gst = self.inner.lock().unwrap().gst.clone();
            Box::pin(async move { gst })
        }
        fn start_wayland_portal(
            &self,
            _home: &std::path::Path,
            draw_mouse: bool,
        ) -> backend::BoxFuture<'_, Result<backend::PortalHandle, String>> {
            let inner = self.inner.clone();
            let nid = {
                let mut g = inner.lock().unwrap();
                let n = g.next_node_id;
                g.next_node_id += 1;
                g.events.push(BackendEvent::PortalStart {
                    draw_mouse,
                    node_id: n,
                });
                n
            };
            Box::pin(async move {
                Ok(backend::PortalHandle::new(nid, move || {
                    inner.lock().unwrap().events.push(BackendEvent::PortalStop { node_id: nid });
                }))
            })
        }
        fn input_available(&self) -> bool {
            self.inner.lock().unwrap().input_available
        }
        fn inject_pointer(
            &self,
            x_frac: f64,
            y_frac: f64,
            button: Option<&str>,
            down: Option<bool>,
            _display: Option<&host::RemoteDisplay>,
        ) -> Result<(), String> {
            self.inner.lock().unwrap().events.push(BackendEvent::Pointer {
                x: x_frac,
                y: y_frac,
                button: button.map(str::to_string),
                down,
            });
            Ok(())
        }
        fn inject_wheel(&self, dy: f64) -> Result<(), String> {
            self.inner.lock().unwrap().events.push(BackendEvent::Wheel(dy));
            Ok(())
        }
        fn inject_key(&self, code: &str, down: bool) -> Result<bool, String> {
            self.inner.lock().unwrap().events.push(BackendEvent::Key {
                code: code.to_string(),
                down,
            });
            Ok(backend::code_to_evdev(code).is_some())
        }
        fn inject_text(&self, text: &str) -> Result<bool, String> {
            self.inner
                .lock()
                .unwrap()
                .events
                .push(BackendEvent::Text(text.to_string()));
            Ok(true)
        }
        fn release_all_modifiers(&self) -> Result<(), String> {
            self.inner
                .lock()
                .unwrap()
                .events
                .push(BackendEvent::ReleaseAllModifiers);
            Ok(())
        }
        fn release_input(&self) {
            self.inner
                .lock()
                .unwrap()
                .events
                .push(BackendEvent::ReleaseInput);
        }
        fn engage_privacy(&self) -> Result<backend::PrivacyGuard, String> {
            let inner = self.inner.clone();
            let blanked = {
                let mut g = inner.lock().unwrap();
                if let Some(ref reason) = g.privacy_conflict {
                    return Err(reason.clone());
                }
                let b = g.privacy_blanked;
                g.events.push(BackendEvent::PrivacyEngage { blanked: b });
                b
            };
            Ok(backend::PrivacyGuard::new(blanked, move || {
                inner.lock().unwrap().events.push(BackendEvent::PrivacyRelease);
            }))
        }
        fn list_resolutions(&self) -> host::HostResolutions {
            let g = self.inner.lock().unwrap();
            host::HostResolutions {
                output: g.output.clone(),
                modes: g.modes.clone(),
                reason: if g.modes.is_empty() {
                    Some("No connected output with a CRTC.".into())
                } else {
                    None
                },
            }
        }
        fn set_resolution(&self, mode_id: &str) -> backend::SetResolutionResult {
            let mut g = self.inner.lock().unwrap();
            g.events
                .push(BackendEvent::SetResolution(mode_id.to_string()));
            let Some(pos) = g.modes.iter().position(|m| m.id == mode_id) else {
                return backend::SetResolutionResult {
                    ok: false,
                    width: 0,
                    height: 0,
                    error: Some("That mode is not one this host advertises.".into()),
                };
            };
            let (w, h) = (g.modes[pos].width, g.modes[pos].height);
            for (i, m) in g.modes.iter_mut().enumerate() {
                m.current = i == pos;
            }
            backend::SetResolutionResult {
                ok: true,
                width: w,
                height: h,
                error: None,
            }
        }
    }

    #[cfg(unix)]
    fn write_fake_gst(dir: &std::path::Path, argv_log: &std::path::Path) -> String {
        let path = dir.join("fake-gst-launch.sh");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\ntrap 'exit 0' INT TERM\nprintf '\\000\\000\\000\\001\\147\\102\\300\\037\\215\\150\\000\\000\\000\\001\\150\\316\\070\\200\\000\\000\\000\\001\\145\\210\\204\\000\\021\\042\\000\\000\\000\\001\\147\\102\\300\\037\\215\\150\\000\\000\\000\\001\\150\\316\\070\\200\\000\\000\\000\\001\\145\\210\\204\\000\\021\\042\\000\\000\\000\\001'\nwhile true; do sleep 0.05; done\n",
            argv_log.display()
        );
        crate::test_fakes::write_fake(&path, &script);
        path.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    fn make_tracked_wayland(fake_gst: String) -> (Arc<std::sync::Mutex<DisposableBackendState>>, Arc<TrackedDisposableBackend>) {
        let state = Arc::new(std::sync::Mutex::new(DisposableBackendState {
            session: Some(host::LinuxSession::Wayland {
                display: "wayland-fake".into(),
                runtime_dir: "/tmp".into(),
            }),
            x11_probe: host::X11Probe {
                connected: false,
                has_xtest: false,
                #[cfg(target_os = "linux")]
                has_xrandr: false,
                has_dpms: false,
                displays: Vec::new(),
            },
            gst: backend::GstElements {
                launch: Some(fake_gst),
                pipewiresrc: true,
                vapostproc: false,
                vah264enc: false,
                x264enc: true,
            },
            uinput_writable: true,
            input_available: true,
            next_node_id: 77,
            privacy_conflict: None,
            privacy_blanked: true,
            output: Some("DP-1".into()),
            modes: vec![
                host::HostMode {
                    id: "101".into(),
                    width: 1920,
                    height: 1080,
                    refresh: 60.0,
                    current: true,
                    preferred: true,
                },
                host::HostMode {
                    id: "102".into(),
                    width: 1280,
                    height: 720,
                    refresh: 60.0,
                    current: false,
                    preferred: false,
                },
            ],
            events: Vec::new(),
        }));
        let backend = TrackedDisposableBackend::new(state.clone());
        (state, backend)
    }

    #[test]
    fn backend_pure_helpers_cover_evdev_wayland_argv_and_resolution_planner() {
        assert_eq!(backend::code_to_evdev("ControlLeft"), Some(29));
        assert_eq!(backend::code_to_evdev("KeyA"), Some(30));
        assert_eq!(backend::code_to_evdev("NonExistentKey"), None);

        assert_eq!(backend::bitrate_kbps("4M"), 4000);
        assert_eq!(backend::bitrate_kbps("1500k"), 1500);
        assert_eq!(backend::bitrate_kbps("800000"), 800);
        assert_eq!(backend::bitrate_kbps("0"), 1);

        let gpu_els = backend::GstElements {
            launch: Some("/usr/bin/gst-launch-1.0".into()),
            pipewiresrc: true,
            vapostproc: true,
            vah264enc: true,
            x264enc: true,
        };
        let (bin, gpu_args) = backend::build_wayland_capture_args(
            42,
            &gpu_els,
            &quality::QualityPreset {
                fps: 30,
                bitrate: "2M".into(),
            },
        );
        assert_eq!(bin, "/usr/bin/gst-launch-1.0");
        assert!(gpu_args.contains(&"path=42".to_string()));
        assert!(gpu_args.contains(&"vapostproc".to_string()));
        assert!(gpu_args.contains(&"vah264enc".to_string()));
        assert!(gpu_args.contains(&"bitrate=2000".to_string()));

        let sw_els = backend::GstElements {
            vapostproc: false,
            vah264enc: false,
            ..gpu_els
        };
        let (_, sw_args) = backend::build_wayland_capture_args(
            42,
            &sw_els,
            &quality::QualityPreset {
                fps: 24,
                bitrate: "1500k".into(),
            },
        );
        assert!(sw_args.contains(&"x264enc".to_string()));
        assert!(sw_args.contains(&"tune=zerolatency".to_string()));
        assert!(sw_args.contains(&"video/x-raw,framerate=24/1".to_string()));

        let pub_args = backend::build_wayland_publish_args("rtsp://127.0.0.1:19001/s1");
        assert!(pub_args.contains(&"-c:v".to_string()));
        assert!(pub_args.contains(&"rtsp://127.0.0.1:19001/s1".to_string()));

        assert_eq!(
            backend::plan_resolution_switch(1920, 1080, 1920, 1080),
            backend::ResolutionSwitchPlan {
                noop: true,
                grow: None,
                final_size: (1920, 1080)
            }
        );
        assert_eq!(
            backend::plan_resolution_switch(1280, 720, 1920, 1080),
            backend::ResolutionSwitchPlan {
                noop: false,
                grow: Some((1920, 1080)),
                final_size: (1920, 1080)
            }
        );
        assert_eq!(
            backend::plan_resolution_switch(1920, 1080, 1280, 720),
            backend::ResolutionSwitchPlan {
                noop: false,
                grow: None,
                final_size: (1280, 720)
            }
        );
        assert_eq!(
            backend::plan_resolution_switch(1920, 1200, 2560, 1080),
            backend::ResolutionSwitchPlan {
                noop: false,
                grow: Some((2560, 1200)),
                final_size: (2560, 1080)
            }
        );
        assert!((backend::mode_refresh(148_500_000, 2200, 1125, 0) - 60.0).abs() < 0.1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn disposable_backend_exercises_wayland_capture_input_privacy_and_resolution_transitions() {
        let tmp = tempfile::tempdir().unwrap();
        let argv_log = tmp.path().join("gst-argv.log");
        let fake_gst = write_fake_gst(tmp.path(), &argv_log);
        let (state, backend) = make_tracked_wayland(fake_gst);

        let hub = session::RemoteDesktopSessionHub::default();
        let whep = Arc::new(relay::WhepTicketRegistry::default());
        let active_relays = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel();
        let (frame_tx, mut frame_rx) = mpsc::channel(session::MAX_QUEUED_VIDEO_FRAMES);
        let ws = session::RemoteDesktopSocketHandle {
            ctrl_tx,
            frame_tx,
            queued_bytes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            closed: Arc::new(AtomicBool::new(false)),
        };

        // 1. Wayland capture starts portal + fake gst-launch-1.0, emits config + framed keyframe.
        let sess = hub
            .start_session(
                tmp.path().to_path_buf(),
                ws,
                whep,
                active_relays,
                backend.clone(),
                session::CreateSessionOpts {
                    display_id: None,
                    show_cursor: true,
                    encoder: None,
                    webrtc: false,
                    display_lease: None,
                    quality: None,
                },
            )
            .await
            .expect("wayland session should start via disposable backend");

        let cfg_msg = tokio::time::timeout(std::time::Duration::from_secs(3), ctrl_rx.recv())
            .await
            .expect("config msg timeout")
            .expect("config msg");
        match cfg_msg {
            session::OutboundControl::Text(txt) => {
                let v: Value = serde_json::from_str(&txt).unwrap();
                assert_eq!(v["type"], "config");
                assert_eq!(v["codec"], "avc1.42c01f");
                assert_eq!(v["preset"], "balanced");
            }
            other => panic!("expected config text, got {other:?}"),
        }
        let frame = tokio::time::timeout(std::time::Duration::from_secs(3), frame_rx.recv())
            .await
            .expect("video frame timeout")
            .expect("video frame");
        assert_eq!(frame[0], session::FRAME_VIDEO_KEY);
        assert!(frame.len() > 10);

        let recorded_argv = std::fs::read_to_string(&argv_log).unwrap();
        assert!(recorded_argv.contains("pipewiresrc path=77"));
        assert!(recorded_argv.contains("videorate"));
        assert!(recorded_argv.contains("x264enc"));
        assert!(recorded_argv.contains("fdsink fd=1"));

        // 2. Input dispatch: pointer, wheel, key down/up, text, releaseAll.
        sess.handle_message(r#"{"type":"pointer","xFrac":0.25,"yFrac":0.75,"button":"left","down":true}"#).await;
        sess.handle_message(r#"{"type":"wheel","dy":120}"#).await;
        sess.handle_message(r#"{"type":"key","code":"ControlLeft","down":true}"#).await;
        sess.handle_message(r#"{"type":"key","code":"KeyA","down":true}"#).await;
        sess.handle_message(r#"{"type":"text","text":"hello"}"#).await;
        sess.handle_message(r#"{"type":"releaseAll"}"#).await;

        let evs = backend.events();
        assert!(evs.contains(&BackendEvent::Pointer {
            x: 0.25,
            y: 0.75,
            button: Some("left".into()),
            down: Some(true),
        }));
        assert!(evs.contains(&BackendEvent::Wheel(120.0)));
        assert!(evs.contains(&BackendEvent::Key { code: "ControlLeft".into(), down: true }));
        assert!(evs.contains(&BackendEvent::Key { code: "KeyA".into(), down: true }));
        assert!(evs.contains(&BackendEvent::Text("hello".into())));
        assert!(evs.contains(&BackendEvent::Key { code: "ControlLeft".into(), down: false }));
        assert!(evs.contains(&BackendEvent::Key { code: "KeyA".into(), down: false }));
        assert!(evs.contains(&BackendEvent::ReleaseAllModifiers));

        // 3. Privacy mode transitions: engage -> release -> conflict -> re-engage for teardown test.
        sess.handle_message(r#"{"type":"privacy","enabled":true}"#).await;
        let priv_on = match ctrl_rx.recv().await.unwrap() {
            session::OutboundControl::Text(t) => serde_json::from_str::<Value>(&t).unwrap(),
            other => panic!("expected privacy on, got {other:?}"),
        };
        assert_eq!(priv_on, json!({ "type": "privacy", "enabled": true, "blanked": true }));

        sess.handle_message(r#"{"type":"privacy","enabled":false}"#).await;
        let priv_off = match ctrl_rx.recv().await.unwrap() {
            session::OutboundControl::Text(t) => serde_json::from_str::<Value>(&t).unwrap(),
            other => panic!("expected privacy off, got {other:?}"),
        };
        assert_eq!(priv_off, json!({ "type": "privacy", "enabled": false, "blanked": false }));
        assert!(backend.events().contains(&BackendEvent::PrivacyRelease));

        // Conflict path reports reason cleanly without engaging.
        state.lock().unwrap().privacy_conflict =
            Some("Another program already holds the keyboard (a screen lock, or an open menu).".into());
        sess.handle_message(r#"{"type":"privacy","enabled":true}"#).await;
        let priv_conflict = match ctrl_rx.recv().await.unwrap() {
            session::OutboundControl::Text(t) => serde_json::from_str::<Value>(&t).unwrap(),
            other => panic!("expected privacy conflict, got {other:?}"),
        };
        assert_eq!(priv_conflict["enabled"], false);
        assert!(priv_conflict["reason"].as_str().unwrap().contains("keyboard"));

        // Re-engage privacy so teardown verifies auto-release.
        state.lock().unwrap().privacy_conflict = None;
        sess.handle_message(r#"{"type":"privacy","enabled":true}"#).await;
        let _ = ctrl_rx.recv().await.unwrap();

        // 4. Resolution transitions: switch 101 -> 102 (respawns capture, remembers original 101),
        //    reject bogus 999 with resolutionError.
        sess.handle_message(r#"{"type":"resolution","modeId":"102"}"#).await;
        let mut res_msg = None;
        for _ in 0..4 {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(3), ctrl_rx.recv())
                .await
                .expect("resolution reply timeout")
                .unwrap();
            if let session::OutboundControl::Text(t) = msg {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["type"] == "resolution" {
                    res_msg = Some(v);
                    break;
                }
            }
        }
        let res_msg = res_msg.expect("must emit resolution message");
        assert_eq!(
            res_msg,
            json!({
                "type": "resolution",
                "output": "DP-1",
                "modeId": "102",
                "width": 1280,
                "height": 720,
                "original": "101",
            })
        );
        // Old portal 77 was stopped during respawn and new portal 78 started.
        assert!(backend.events().contains(&BackendEvent::PortalStop { node_id: 77 }));
        assert!(backend.events().contains(&BackendEvent::PortalStart { draw_mouse: true, node_id: 78 }));

        // Unknown mode returns resolutionError.
        sess.handle_message(r#"{"type":"resolution","modeId":"999"}"#).await;
        let err_msg = loop {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(3), ctrl_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if let session::OutboundControl::Text(t) = msg {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["type"] == "resolutionError" {
                    break v;
                }
            }
        };
        assert_eq!(err_msg["message"], "That mode is not one this host advertises.");

        // 5. Hold a key before closing -> close() releases privacy, restores original mode 101,
        //    releases held keys + modifiers, releases input, stops gst, and stops portal 78.
        sess.handle_message(r#"{"type":"key","code":"ShiftLeft","down":true}"#).await;
        let cap = sess.close("test-done");
        sess.wait_exited(cap, std::time::Duration::from_secs(3)).await;

        let final_evs = backend.events();
        let release_count = final_evs.iter().filter(|e| **e == BackendEvent::PrivacyRelease).count();
        assert_eq!(release_count, 2, "privacy must auto-release on session close");
        assert_eq!(
            final_evs.iter().filter(|e| matches!(e, BackendEvent::SetResolution(id) if id == "101")).count(),
            1,
            "close() must restore original resolution mode 101"
        );
        assert!(final_evs.contains(&BackendEvent::Key { code: "ShiftLeft".into(), down: false }));
        assert!(final_evs.contains(&BackendEvent::ReleaseInput));
        assert!(final_evs.contains(&BackendEvent::PortalStop { node_id: 78 }));
    }

    #[cfg(unix)]
    #[tokio::test]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "build_capabilities checks compile-time node_platform() == \"linux\""
    )]
    async fn capabilities_reflect_backend_wayland_and_x11_implementations() {
        let tmp = tempfile::tempdir().unwrap();
        let argv_log = tmp.path().join("gst.log");
        let fake_gst = write_fake_gst(tmp.path(), &argv_log);

        // Wayland with gst + encoder + uinput -> videoReady=true (if ffmpeg present or gst ok),
        // inputReady=true, gst-pipewire ok, uinput ok.
        let (state, backend) = make_tracked_wayland(fake_gst);
        let caps = host::build_capabilities(true, backend.as_ref(), &Default::default()).await;
        assert_eq!(caps["platformSupported"], true);
        assert_eq!(caps["inputReady"], true);
        let reqs = caps["requirements"].as_array().unwrap();
        assert!(reqs.iter().any(|r| r["id"] == "gst-pipewire" && r["ok"] == true));
        assert!(reqs.iter().any(|r| r["id"] == "uinput" && r["ok"] == true));
        assert!(!reqs.iter().any(|r| r["id"] == "gst-h264"));

        // Wayland missing H.264 encoder -> videoReady=false and gst-h264 row emitted.
        state.lock().unwrap().gst.x264enc = false;
        let caps_no_enc = host::build_capabilities(true, backend.as_ref(), &Default::default()).await;
        assert_eq!(caps_no_enc["videoReady"], false);
        assert!(caps_no_enc["requirements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == "gst-h264" && r["ok"] == false));

        // Connected X11 with XTEST + DPMS + XRandR -> privacy available+canBlank, modes advertised.
        {
            let mut g = state.lock().unwrap();
            g.session = Some(host::LinuxSession::X11 {
                display: ":99".into(),
                xauthority: None,
            });
            g.x11_probe = host::X11Probe {
                connected: true,
                has_xtest: true,
                #[cfg(target_os = "linux")]
                has_xrandr: true,
                has_dpms: true,
                displays: vec![host::RemoteDisplay {
                    id: "DP-1".into(),
                    label: "DP-1".into(),
                    primary: true,
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                    capture_index: 0,
                }],
            };
        }
        let caps_x11 = host::build_capabilities(true, backend.as_ref(), &Default::default()).await;
        assert_eq!(caps_x11["inputReady"], true);
        assert_eq!(caps_x11["privacy"]["available"], true);
        assert_eq!(caps_x11["privacy"]["canBlank"], true);
        // A host that cannot minimise its windows says so, and the viewer hides the button.
        assert_eq!(caps_x11["showDesktop"]["available"], false);
        assert_eq!(caps_x11["resolutions"]["output"], "DP-1");
        assert_eq!(caps_x11["resolutions"]["modes"].as_array().unwrap().len(), 2);
        assert_eq!(caps_x11["displays"].as_array().unwrap().len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn portal_restore_token_writes_and_replaces_atomically_with_0600() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("remote-desktop");
        let tok_path = dir.join("portal-restore-token");

        // 1. First write creates parent dir + private 0600 file atomically with no temp remnants.
        backend::write_private_token_atomic(&tok_path, "grant-token-v1").unwrap();
        assert_eq!(std::fs::read_to_string(&tok_path).unwrap(), "grant-token-v1");
        let meta1 = std::fs::metadata(&tok_path).unwrap();
        assert_eq!(meta1.permissions().mode() & 0o777, 0o600);
        let entries1: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries1, vec!["portal-restore-token"]);

        // Relax perms artificially to simulate a pre-existing file and verify replacement publishes
        // a brand-new 0600 inode via rename rather than overwriting in place.
        std::fs::set_permissions(&tok_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        backend::write_private_token_atomic(&tok_path, "grant-token-v2-rotated").unwrap();
        assert_eq!(
            std::fs::read_to_string(&tok_path).unwrap(),
            "grant-token-v2-rotated"
        );
        let meta2 = std::fs::metadata(&tok_path).unwrap();
        assert_eq!(meta2.permissions().mode() & 0o777, 0o600);
        assert_ne!(
            meta1.ino(),
            meta2.ino(),
            "replacement must atomically publish a new inode via rename"
        );
        let entries2: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries2, vec!["portal-restore-token"]);

        // 2. Errors are propagated, never silently ignored (parent path is a regular file).
        let blocked = tmp.path().join("not-a-dir");
        std::fs::write(&blocked, "file").unwrap();
        assert!(backend::write_private_token_atomic(&blocked.join("token"), "x").is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dpms_reassert_and_teardown_serialize_so_on_is_guaranteed_final() {
        use std::sync::{Condvar, Mutex};

        let ops: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(vec!["off"]));
        let entered_pair = Arc::new((Mutex::new(false), Condvar::new()));
        let proceed_pair = Arc::new((Mutex::new(false), Condvar::new()));
        let paused_once = Arc::new(AtomicBool::new(false));

        let ops_tick = ops.clone();
        let entered_tick = entered_pair.clone();
        let proceed_tick = proceed_pair.clone();
        let paused_flag = paused_once.clone();

        let ctrl = Arc::new(backend::DpmsBlankController::start(
            std::time::Duration::from_millis(5),
            move || {
                // Pause the first in-flight reassert tick after passing the stop check.
                if !paused_flag.swap(true, Ordering::SeqCst) {
                    {
                        let (m, cv) = &*entered_tick;
                        *m.lock().unwrap() = true;
                        cv.notify_all();
                    }
                    let (m, cv) = &*proceed_tick;
                    let mut go = m.lock().unwrap();
                    while !*go {
                        go = cv.wait(go).unwrap();
                    }
                }
                ops_tick.lock().unwrap().push("off");
            },
        ));

        let ctrl_guard = ctrl.clone();
        let ops_on = ops.clone();
        let guard = Arc::new(backend::PrivacyGuard::new(true, move || {
            ctrl_guard.release(|| {
                ops_on.lock().unwrap().push("on");
            });
        }));

        // Wait deterministically until the reassert tick is mid-flight inside its callback.
        tokio::task::spawn_blocking({
            let entered = entered_pair.clone();
            move || {
                let (m, cv) = &*entered;
                let mut ready = m.lock().unwrap();
                while !*ready {
                    ready = cv.wait(ready).unwrap();
                }
            }
        })
        .await
        .unwrap();

        // Start releasing the guard while the in-flight tick is still paused.
        let guard_rel = guard.clone();
        let release_started = Arc::new(AtomicBool::new(false));
        let rs_flag = release_started.clone();
        let release_done = Arc::new(AtomicBool::new(false));
        let rd_flag = release_done.clone();
        let rel_task = tokio::task::spawn_blocking(move || {
            rs_flag.store(true, Ordering::SeqCst);
            guard_rel.release();
            rd_flag.store(true, Ordering::SeqCst);
        });

        // Give release() time to contend on the lock; it must wait for the in-flight tick.
        while !release_started.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(
            !release_done.load(Ordering::SeqCst),
            "teardown must serialize behind the in-flight DPMS tick"
        );
        assert_eq!(
            *ops.lock().unwrap(),
            vec!["off"],
            "On must not bypass the paused in-flight Off tick"
        );

        // Unblock the in-flight tick; teardown must run On strictly after it finishes.
        {
            let (m, cv) = &*proceed_pair;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
        rel_task.await.unwrap();

        // Wait several more tick intervals to confirm no late Off ever fires after On.
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        let final_ops = ops.lock().unwrap().clone();
        assert_eq!(final_ops, vec!["off", "off", "on"]);
        assert_eq!(final_ops.last(), Some(&"on"));
    }

    #[test]
    fn socket_handle_tracks_queued_bytes_across_enqueue_and_dequeue() {
        let (ctrl_tx, _ctrl_rx) = mpsc::unbounded_channel();
        let (frame_tx, mut frame_rx) = mpsc::channel(2);
        let queued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ws = session::RemoteDesktopSocketHandle {
            ctrl_tx,
            frame_tx,
            queued_bytes: queued.clone(),
            closed: Arc::new(AtomicBool::new(false)),
        };

        assert_eq!(ws.queued_bytes(), 0);
        assert!(ws.try_send_binary(vec![0u8; 300_000]));
        assert_eq!(ws.queued_bytes(), 300_000);
        assert!(ws.try_send_binary(vec![0u8; 300_000]));
        assert_eq!(ws.queued_bytes(), 600_000);
        // Channel full: rejected frame must not inflate queued_bytes.
        assert!(!ws.try_send_binary(vec![0u8; 100_000]));
        assert_eq!(ws.queued_bytes(), 600_000);

        // Sustained >= 250ms above 512 KiB triggers congestion; draining clears it.
        let (since, congested) = quality::congestion_state(None, ws.queued_bytes(), 1_000);
        assert!(!congested);
        let (_, congested_later) = quality::congestion_state(since, ws.queued_bytes(), 1_250);
        assert!(congested_later);

        let first = frame_rx.try_recv().unwrap();
        session::RemoteDesktopSocketHandle::note_dequeued(&queued, first.len());
        assert_eq!(ws.queued_bytes(), 300_000);
        assert_eq!(quality::congestion_state(since, ws.queued_bytes(), 1_300), (None, false));

        let second = frame_rx.try_recv().unwrap();
        session::RemoteDesktopSocketHandle::note_dequeued(&queued, second.len());
        assert_eq!(ws.queued_bytes(), 0);
    }
}
