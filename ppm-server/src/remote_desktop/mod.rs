//! P10 Remote Desktop family: all 12 `/api/remote-desktop/*` HTTP routes and
//! `/ws/remote-desktop` WebSocket endpoint (`src/server/routes/remote-desktop.ts`,
//! `src/server/ws/remote-desktop.ts`, `src/services/remote-desktop/*`).
pub(crate) mod host;
pub(crate) mod quality;
pub(crate) mod relay;
pub(crate) mod session;

use crate::{api, bootstrap::choices, Server};
use axum::{
    body::Body,
    extract::{
        ws::{CloseFrame, Message, WebSocketUpgrade},
        Path as UrlPath, Query, State,
    },
    http::{header, HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::sync::mpsc;

#[derive(Clone, Default)]
pub struct RemoteDesktopState {
    pub nonces: Arc<session::RemoteDesktopNonceStore>,
    pub hub: Arc<session::RemoteDesktopSessionHub>,
    pub whep: Arc<relay::WhepTicketRegistry>,
    pub relay_installer: Arc<relay::RelayInstallerState>,
    pub ffmpeg_installer: Arc<host::FfmpegInstallerState>,
    pub headless_helper: Arc<host::HeadlessHelperState>,
}

/// Match Hono's route-fallthrough behavior: GET falls through to app shell, other methods answer 404.
async fn unmatched(method: Method, uri: Uri, headers: HeaderMap) -> Response {
    if method == Method::GET {
        return crate::app_shell(uri, headers).await;
    }
    (StatusCode::NOT_FOUND, "404 Not Found").into_response()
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
        .fallback(unmatched)
        .method_not_allowed_fallback(unmatched);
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
    api::ok(host::build_capabilities(auth_enabled).await).into_response()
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
    match host::run_host_action(&id, &action).await {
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
    api::ok(s.remote_desktop.headless_helper.get_status()).into_response()
}

async fn get_headless_helper_rescue(State(s): State<Server>, headers: HeaderMap) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(r) = assert_session_allowed(&headers, auth_enabled) {
        return r;
    }
    api::ok(s.remote_desktop.headless_helper.get_rescue()).into_response()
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
        return api::ok(s.remote_desktop.headless_helper.run_confirm()).into_response();
    }
    if kind != "install" && kind != "uninstall" {
        return err_json(StatusCode::NOT_FOUND, "unknown helper action");
    }
    match s.remote_desktop.headless_helper.start_job(&kind) {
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
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    let auth_enabled = match load_auth_enabled(&s).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if auth_enabled && !s.token.is(q.get("token").map(String::as_str)) {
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

    ws.on_upgrade(move |mut socket| async move {
        s.remote_desktop.hub.on_socket_open();
        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<session::OutboundControl>();
        let (frame_tx, mut frame_rx) =
            mpsc::channel::<Vec<u8>>(session::MAX_QUEUED_VIDEO_FRAMES);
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
                        };
                        match s
                            .remote_desktop
                            .hub
                            .start_session(
                                (*s.home).clone(),
                                handle,
                                s.remote_desktop.whep.clone(),
                                s.remote_desktop.relay_installer.active_relays.clone(),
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
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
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
}
