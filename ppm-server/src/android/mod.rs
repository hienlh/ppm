//! `/api/android` (19 HTTP routes) and `/ws/android` (`routes/android.ts`, `ws/android.ts`).
pub mod h2_grpc;
pub mod ops;
pub mod registry;
pub mod sdk;
pub mod session;

use crate::{api, bootstrap::choices, Server};
use axum::{
    body::{Body, Bytes},
    extract::{
        ws::{CloseFrame, Message, WebSocketUpgrade},
        OriginalUri, Path as UrlPath, Query, State,
    },
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use chrono::Local;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::{mpsc, Notify};

const MAX_CLIPBOARD_CHARS: usize = 64 * 1024;

#[derive(Clone)]
pub struct AndroidState {
    pub ops: Arc<ops::OperationStore>,
    pub nonces: Arc<ops::AndroidNonceStore>,
    pub launcher: Arc<ops::LauncherState>,
    pub profile_cache: Arc<Mutex<Option<Vec<ops::DeviceProfile>>>>,
    pub sessions: Arc<session::AndroidSessionHub>,
}

impl Default for AndroidState {
    fn default() -> Self {
        Self {
            ops: Arc::new(ops::OperationStore::default()),
            nonces: Arc::new(ops::AndroidNonceStore::default()),
            launcher: Arc::new(ops::LauncherState::default()),
            profile_cache: Arc::new(Mutex::new(None)),
            sessions: Arc::new(session::AndroidSessionHub::default()),
        }
    }
}

async fn unmatched(
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if method == Method::GET {
        return crate::app_shell(uri, headers).await;
    }
    (StatusCode::NOT_FOUND, "404 Not Found").into_response()
}

pub fn routes() -> Router<Server> {
    let r = Router::new()
        .route("/capabilities", get(capabilities))
        .route("/devices", get(devices))
        .route("/avds/{avdId}/start", post(start_avd))
        .route("/operations/{id}", get(get_operation))
        .route("/operations/{id}/cancel", post(cancel_operation))
        .route("/devices/{deviceId}/stop", post(stop_device))
        .route("/devices/{deviceId}/log", get(device_log))
        .route("/devices/{deviceId}/sessions", post(create_session))
        .route("/devices/{deviceId}/screenshot", get(screenshot))
        .route(
            "/devices/{deviceId}/clipboard",
            get(get_clipboard_route).post(set_clipboard_route),
        )
        .route("/devices/{deviceId}/apk", post(upload_apk))
        .route("/devices/{deviceId}/apk/project", post(install_project_apk))
        .route("/projects/{project}/apks", get(list_project_apks))
        .route("/system-images", get(system_images))
        .route("/device-profiles", get(device_profiles))
        .route("/avds", post(create_avd_route))
        .route("/avds/{avdId}/wipe", post(wipe_avd_route))
        .route("/avds/{avdId}", delete(delete_avd_route))
        .fallback(unmatched)
        .method_not_allowed_fallback(unmatched);
    Router::new().nest("/api/android", r)
}

fn err_json(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "ok": false, "error": msg }))).into_response()
}

struct AndroidCfg {
    auth_enabled: bool,
    sdk_root: Option<String>,
    window_mode: String,
    gpu_mode: Option<String>,
    max_concurrent: usize,
}

async fn load_cfg(s: &Server) -> Result<AndroidCfg, Response> {
    api::db(s.clone(), |db| {
        let auth_enabled = choices::read(db, "auth")?["enabled"]
            .as_bool()
            .unwrap_or(true);
        let android = choices::read(db, "android").unwrap_or_else(|_| json!({}));
        let sdk_root = android["sdk_root"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        let window_mode = android["window_mode"]
            .as_str()
            .unwrap_or("no-window")
            .to_string();
        let gpu_mode = android["gpu_mode"]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        let max_concurrent = android["max_concurrent"]
            .as_u64()
            .map(|n| n.max(1) as usize)
            .unwrap_or(1);
        Ok(AndroidCfg {
            auth_enabled,
            sdk_root,
            window_mode,
            gpu_mode,
            max_concurrent,
        })
    })
    .await
    .map_err(|e| e.into_response())
}

fn assert_enabled() -> Option<Response> {
    if !sdk::is_android_enabled() {
        return Some(err_json(
            StatusCode::NOT_FOUND,
            "android emulator support is disabled on this host (set ANDROID_EMULATOR_ENABLED=1)",
        ));
    }
    None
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
    match trimmed.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            Some(h.to_string())
        }
        _ => Some(trimmed),
    }
}

fn assert_control_allowed(headers: &HeaderMap, auth_enabled: bool) -> Option<Response> {
    if let Some(r) = assert_enabled() {
        return Some(r);
    }
    if !auth_enabled {
        return Some(err_json(
            StatusCode::FORBIDDEN,
            "android emulator control requires PPM authentication to be enabled",
        ));
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let origin_host = url::Url::parse(origin)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()));
        let req_host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .and_then(host_only);
        if origin_host.is_none() || req_host.is_none() || origin_host != req_host {
            return Some(err_json(
                StatusCode::FORBIDDEN,
                "cross-origin request rejected",
            ));
        }
    }
    None
}

async fn avd_home(cfg: &AndroidCfg) -> PathBuf {
    let discovered = sdk::discover_sdk(cfg.sdk_root.as_deref()).await;
    PathBuf::from(discovered.avd_home)
}

async fn capabilities(State(s): State<Server>) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let data = sdk::capabilities_json(
        sdk::is_android_enabled(),
        cfg.sdk_root.as_deref(),
        cfg.auth_enabled,
    )
    .await;
    api::ok(data).into_response()
}

async fn devices(State(s): State<Server>) -> Response {
    if let Some(r) = assert_enabled() {
        return r;
    }
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let home = avd_home(&cfg).await;
    let list: Vec<Value> = registry::list_devices(&s.home, &home)
        .into_iter()
        .map(|d| d.to_public_json())
        .collect();
    api::ok(json!({ "devices": list })).into_response()
}

async fn start_avd(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(avd_id): UrlPath<String>,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let home = avd_home(&cfg).await;
    let Some(dev) = registry::list_devices(&s.home, &home)
        .into_iter()
        .find(|d| d.avd_id == avd_id)
    else {
        return err_json(StatusCode::NOT_FOUND, "no such AVD");
    };
    if dev.locked_by_another_process {
        return err_json(
            StatusCode::CONFLICT,
            &format!(
                "{} is locked by another process — it is probably open in Android Studio",
                dev.name
            ),
        );
    }
    let discovered = sdk::discover_sdk(cfg.sdk_root.as_deref()).await;
    let Some(emu_path) = discovered.emulator.path else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "no emulator binary found in the Android SDK",
        );
    };
    match ops::start_emulator(
        s.android.launcher.clone(),
        s.android.ops.clone(),
        ops::StartEmulatorOptions {
            home: (*s.home).clone(),
            avd_name: dev.name,
            avd_home: home,
            emulator_path: PathBuf::from(emu_path),
            window_mode: cfg.window_mode,
            gpu_mode: cfg.gpu_mode,
            boot_mode: "quick".into(),
            max_concurrent: cfg.max_concurrent,
        },
    ) {
        Ok(op) => api::ok(json!({
            "operationId": op.id,
            "state": op.state,
            "detail": op.detail,
        }))
        .into_response(),
        Err(msg) => err_json(StatusCode::CONFLICT, &msg),
    }
}

async fn get_operation(State(s): State<Server>, UrlPath(id): UrlPath<String>) -> Response {
    if let Some(r) = assert_enabled() {
        return r;
    }
    let Some(op) = s.android.ops.get(&id) else {
        return err_json(StatusCode::NOT_FOUND, "no such operation");
    };
    api::ok(json!({
        "id": op.id,
        "kind": op.kind,
        "state": op.state,
        "detail": op.detail,
        "startedAt": op.started_at,
        "endedAt": op.ended_at,
        "result": op.result,
        "error": op.error,
    }))
    .into_response()
}

async fn cancel_operation(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let Some(op) = s.android.ops.get(&id) else {
        return err_json(StatusCode::NOT_FOUND, "no such operation");
    };
    if !s.android.ops.cancel(&id) {
        let msg = if op.ended_at.is_some() {
            "that operation has already finished"
        } else {
            "that operation cannot be cancelled"
        };
        return err_json(StatusCode::CONFLICT, msg);
    }
    api::ok(json!({ "cancelled": true })).into_response()
}

async fn stop_device(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(device_id): UrlPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let home = avd_home(&cfg).await;
    let Some(dev) = registry::list_devices(&s.home, &home)
        .into_iter()
        .find(|d| d.runtime.as_ref().is_some_and(|r| r.device_id == device_id))
    else {
        return err_json(StatusCode::NOT_FOUND, "no such running device");
    };
    let runtime = dev.runtime.as_ref().unwrap();
    if let Some(gen_str) = q.get("generation") {
        if let Ok(claimed) = gen_str.parse::<u64>() {
            if claimed != runtime.generation {
                return err_json(
                    StatusCode::CONFLICT,
                    "this device has restarted since you last saw it; refresh and try again",
                );
            }
        }
    }
    if !runtime.owned_by_ppm {
        return err_json(
            StatusCode::FORBIDDEN,
            &format!(
                "{} was not started by PPM — disconnect instead of stopping it",
                dev.name
            ),
        );
    }
    match ops::stop_emulator(&s.home, &dev.name, &home).await {
        Ok("not-owned") => err_json(
            StatusCode::FORBIDDEN,
            &format!(
                "{} was not started by PPM — disconnect instead of stopping it",
                dev.name
            ),
        ),
        Ok(outcome) => api::ok(json!({ "outcome": outcome })).into_response(),
        Err(msg) => err_json(StatusCode::BAD_GATEWAY, &msg),
    }
}

async fn device_log(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(device_id): UrlPath<String>,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let home = avd_home(&cfg).await;
    let Some(dev) = registry::list_devices(&s.home, &home)
        .into_iter()
        .find(|d| d.runtime.as_ref().is_some_and(|r| r.device_id == device_id))
    else {
        return err_json(StatusCode::NOT_FOUND, "no such running device");
    };
    api::ok(json!({ "lines": s.android.launcher.emulator_log(&dev.name) })).into_response()
}

async fn create_session(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(device_id): UrlPath<String>,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let home = avd_home(&cfg).await;
    let Some(dev) = registry::list_devices(&s.home, &home)
        .into_iter()
        .find(|d| d.runtime.as_ref().is_some_and(|r| r.device_id == device_id))
    else {
        return err_json(StatusCode::NOT_FOUND, "no such running device");
    };
    let generation = dev.runtime.as_ref().unwrap().generation;
    let nonce = s.android.nonces.mint(&device_id);
    api::ok(json!({
        "nonce": nonce,
        "deviceId": device_id,
        "generation": generation,
        "hardwareKeyboard": dev.hardware_keyboard,
    }))
    .into_response()
}

fn screenshot_filename(avd_name: &str) -> String {
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let safe: String = avd_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = safe.trim_matches('_');
    let base = if trimmed.is_empty() { "device" } else { trimmed };
    format!("{base}-{stamp}.png")
}

async fn connect_running_device(
    s: &Server,
    cfg: &AndroidCfg,
    device_id: &str,
) -> Result<(registry::DeviceEntry, Arc<h2_grpc::EmulatorChannel>), Response> {
    let home = avd_home(cfg).await;
    let dev = registry::list_devices(&s.home, &home)
        .into_iter()
        .find(|d| d.runtime.as_ref().is_some_and(|r| r.device_id == device_id));
    let emu = registry::find_running_by_device_id(device_id);
    let (Some(dev), Some(emu)) = (dev, emu) else {
        return Err(err_json(StatusCode::NOT_FOUND, "no such running device"));
    };
    match h2_grpc::EmulatorChannel::connect(emu.grpc_port, emu.grpc_token).await {
        Ok(ch) => Ok((dev, ch)),
        Err(e) => Err(err_json(StatusCode::BAD_GATEWAY, &e)),
    }
}

async fn screenshot(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(device_id): UrlPath<String>,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let (dev, ch) = match connect_running_device(&s, &cfg, &device_id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let res = h2_grpc::get_screenshot_png(&ch, Duration::from_secs(10)).await;
    ch.close();
    let img = match res {
        Ok(i) => i,
        Err(e) => return err_json(StatusCode::BAD_GATEWAY, &e),
    };
    let name = screenshot_filename(&dev.name);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/png".to_string()),
            (header::CONTENT_LENGTH, img.data.len().to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
            (
                header::HeaderName::from_static("x-android-screenshot-size"),
                format!("{}x{}", img.width, img.height),
            ),
        ],
        img.data,
    )
        .into_response()
}

async fn get_clipboard_route(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(device_id): UrlPath<String>,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let (_, ch) = match connect_running_device(&s, &cfg, &device_id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let res = h2_grpc::get_clipboard(&ch, Duration::from_secs(3)).await;
    ch.close();
    match res {
        Ok(text) => api::ok(json!({ "text": text })).into_response(),
        Err(e) => err_json(StatusCode::BAD_GATEWAY, &e),
    }
}

async fn set_clipboard_route(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(device_id): UrlPath<String>,
    body: Bytes,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let parsed: Option<Value> = serde_json::from_slice(&body).ok();
    let Some(text) = parsed
        .as_ref()
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
    else {
        return err_json(StatusCode::BAD_REQUEST, "text is required");
    };
    if text.encode_utf16().count() > MAX_CLIPBOARD_CHARS {
        return err_json(
            StatusCode::PAYLOAD_TOO_LARGE,
            "that text is too long for the clipboard",
        );
    }
    let (_, ch) = match connect_running_device(&s, &cfg, &device_id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let res = h2_grpc::set_clipboard(&ch, text, Duration::from_secs(3)).await;
    ch.close();
    match res {
        Ok(()) => api::ok(json!({ "set": true })).into_response(),
        Err(e) => err_json(StatusCode::BAD_GATEWAY, &e),
    }
}

async fn begin_install(
    s: &Server,
    cfg: &AndroidCfg,
    device_id: &str,
    apk_path: PathBuf,
    label: &str,
    reinstall: bool,
    allow_downgrade: bool,
    cleanup_path: Option<PathBuf>,
) -> Result<String, (StatusCode, String)> {
    let home = avd_home(cfg).await;
    let Some(dev) = registry::list_devices(&s.home, &home)
        .into_iter()
        .find(|d| d.runtime.as_ref().is_some_and(|r| r.device_id == device_id))
    else {
        return Err((StatusCode::NOT_FOUND, "no such running device".into()));
    };
    if let Some(emu) = registry::find_running_by_device_id(device_id) {
        if let Ok(ch) = h2_grpc::EmulatorChannel::connect(emu.grpc_port, emu.grpc_token).await {
            let st = h2_grpc::get_emulator_status(&ch, Duration::from_secs(5)).await;
            ch.close();
            if let Ok(st) = st {
                if !st.booted {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!(
                            "{} has not finished booting — wait for Android to start",
                            dev.name
                        ),
                    ));
                }
            }
        }
    }
    let Some(serial) = dev.runtime.as_ref().and_then(|r| r.adb_serial.clone()) else {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "{} has no adb serial yet — wait for it to finish booting",
                dev.name
            ),
        ));
    };
    let discovered = sdk::discover_sdk(cfg.sdk_root.as_deref()).await;
    let Some(adb_path) = discovered.adb.path else {
        return Err((
            StatusCode::BAD_REQUEST,
            "no adb found; install the Android SDK platform-tools".into(),
        ));
    };

    let op = s.android.ops.create(
        "android-install",
        &format!("installing {label} on {}", dev.name),
    );
    let cancel = Arc::new(Notify::new());
    let cancel_cb = cancel.clone();
    s.android
        .ops
        .register_canceller(&op.id, move || cancel_cb.notify_waiters());
    s.android.ops.update(&op.id, Some("running"), None);

    let ops_store = s.android.ops.clone();
    let op_id = op.id.clone();
    tokio::spawn(async move {
        let res = ops::run_adb_install(
            PathBuf::from(adb_path),
            serial,
            apk_path,
            reinstall,
            allow_downgrade,
            cancel,
            ops_store.clone(),
            op_id.clone(),
        )
        .await;
        match res {
            Ok((message, code)) => ops_store.finish(
                &op_id,
                json!({ "message": message, "code": code, "package": Value::Null }),
            ),
            Err(e) => ops_store.fail(&op_id, e),
        }
        if let Some(p) = cleanup_path {
            let _ = std::fs::remove_file(p);
        }
    });

    Ok(op.id)
}

async fn upload_apk(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(device_id): UrlPath<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Body,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let home = avd_home(&cfg).await;
    let exists = registry::list_devices(&s.home, &home)
        .iter()
        .any(|d| d.runtime.as_ref().is_some_and(|r| r.device_id == device_id));
    if !exists {
        return err_json(StatusCode::NOT_FOUND, "no such running device");
    }
    let content_len = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let has_te = headers.contains_key(header::TRANSFER_ENCODING);
    if !has_te && matches!(content_len, None | Some(0)) {
        return err_json(StatusCode::BAD_REQUEST, "no file in the request body");
    }

    let (staged_path, bytes) = match ops::stage_apk_upload(&s.home, body).await {
        Ok(v) => v,
        Err(msg) => return err_json(StatusCode::BAD_REQUEST, &msg),
    };
    let raw_fname = q.get("filename").map(String::as_str).unwrap_or("app.apk");
    let filename = raw_fname
        .rsplit(['/', '\\'])
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or("app.apk")
        .to_string();
    let reinstall = q.get("reinstall").map(String::as_str) != Some("0");
    let allow_downgrade = q.get("downgrade").map(String::as_str) == Some("1");

    match begin_install(
        &s,
        &cfg,
        &device_id,
        staged_path.clone(),
        &filename,
        reinstall,
        allow_downgrade,
        Some(staged_path.clone()),
    )
    .await
    {
        Ok(operation_id) => api::ok(json!({
            "operationId": operation_id,
            "bytes": bytes,
            "filename": filename,
        }))
        .into_response(),
        Err((status, msg)) => {
            let _ = std::fs::remove_file(&staged_path);
            err_json(status, &msg)
        }
    }
}

async fn find_project_root(s: &Server, name: &str) -> Result<Option<PathBuf>, Response> {
    let want = name.to_string();
    api::db(s.clone(), move |db| {
        let mut st = db.prepare("SELECT path FROM projects WHERE name = ?1")?;
        let path: Option<String> = st.query_row([want], |r| r.get(0)).ok();
        Ok(path.map(|p| sdk::resolve_path_lexical(Path::new(&p))))
    })
    .await
    .map_err(|e| e.into_response())
}

async fn install_project_apk(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(device_id): UrlPath<String>,
    body: Bytes,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let parsed: Option<Value> = serde_json::from_slice(&body).ok();
    let (Some(project), Some(rel_path)) = (
        parsed.as_ref().and_then(|v| v["project"].as_str()),
        parsed.as_ref().and_then(|v| v["path"].as_str()),
    ) else {
        return err_json(StatusCode::BAD_REQUEST, "project and path are required");
    };
    let downgrade = parsed
        .as_ref()
        .and_then(|v| v["downgrade"].as_bool())
        .unwrap_or(false);

    let root = match find_project_root(&s, project).await {
        Ok(Some(r)) => r,
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "no such project"),
        Err(r) => return r,
    };
    let target = sdk::resolve_path_lexical(&root.join(rel_path));
    if !target.starts_with(&root) {
        return err_json(StatusCode::BAD_REQUEST, "that path is outside the project");
    }
    if !target
        .to_string_lossy()
        .to_ascii_lowercase()
        .ends_with(".apk")
    {
        return err_json(StatusCode::BAD_REQUEST, "that is not an .apk file");
    }
    if !target.exists() {
        return err_json(StatusCode::NOT_FOUND, "no such file");
    }
    let fname = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("app.apk")
        .to_string();
    match begin_install(&s, &cfg, &device_id, target, &fname, true, downgrade, None).await {
        Ok(operation_id) => {
            api::ok(json!({ "operationId": operation_id, "filename": fname })).into_response()
        }
        Err((status, msg)) => err_json(status, &msg),
    }
}

async fn list_project_apks(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(project): UrlPath<String>,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let root = match find_project_root(&s, &project).await {
        Ok(Some(r)) => r,
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "no such project"),
        Err(r) => return r,
    };
    let apks = tokio::task::spawn_blocking(move || ops::find_project_apks(&root))
        .await
        .unwrap_or_default();
    api::ok(json!({ "apks": apks })).into_response()
}

async fn system_images(State(s): State<Server>) -> Response {
    if let Some(r) = assert_enabled() {
        return r;
    }
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let discovered = sdk::discover_sdk(cfg.sdk_root.as_deref()).await;
    let images: Vec<Value> = sdk::list_system_images(discovered.root.as_deref())
        .into_iter()
        .map(|i| {
            let compatible = sdk::abi_matches_host(&i.abi);
            json!({
                "id": i.id,
                "apiLevel": i.api_level,
                "abi": i.abi,
                "tag": i.tag,
                "tagDisplay": i.tag_display,
                "description": i.description,
                "playStore": i.play_store,
                "bytes": i.bytes,
                "hostCompatible": compatible,
            })
        })
        .collect();
    api::ok(json!({
        "images": images,
        "canInstallMore": discovered.sdkmanager.path.is_some(),
    }))
    .into_response()
}

async fn device_profiles(State(s): State<Server>) -> Response {
    if let Some(r) = assert_enabled() {
        return r;
    }
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let discovered = sdk::discover_sdk(cfg.sdk_root.as_deref()).await;
    let Some(avdm) = discovered.avdmanager.path else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "the SDK command-line tools are not installed — no device profiles to offer",
        );
    };
    let profiles =
        ops::list_device_profiles(&s.android.profile_cache, Path::new(&avdm)).await;
    api::ok(json!({ "profiles": profiles })).into_response()
}

async fn create_avd_route(
    State(s): State<Server>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let parsed: Option<Value> = serde_json::from_slice(&body).ok();
    let (Some(name), Some(sys_img), Some(dev_prof)) = (
        parsed.as_ref().and_then(|v| v["name"].as_str()),
        parsed.as_ref().and_then(|v| v["systemImage"].as_str()),
        parsed.as_ref().and_then(|v| v["deviceProfile"].as_str()),
    ) else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "name, systemImage and deviceProfile are required",
        );
    };
    if let Some(prob) = ops::validate_avd_name(name) {
        return err_json(StatusCode::BAD_REQUEST, prob);
    }
    let discovered = sdk::discover_sdk(cfg.sdk_root.as_deref()).await;
    let Some(avdm) = discovered.avdmanager.path else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "the SDK command-line tools are not installed — PPM cannot create an AVD",
        );
    };
    let images = sdk::list_system_images(discovered.root.as_deref());
    let num_opt = |k: &str| parsed.as_ref().and_then(|v| v[k].as_f64());
    match ops::create_avd(
        name,
        sys_img,
        dev_prof,
        num_opt("ramMb"),
        num_opt("storageMb"),
        num_opt("sdCardMb"),
        Path::new(&avdm),
        Path::new(&discovered.avd_home),
        &images,
    )
    .await
    {
        Ok(avd) => api::ok(json!({ "avd": avd })).into_response(),
        Err(msg) => err_json(StatusCode::BAD_REQUEST, &msg),
    }
}

async fn assert_destructible(
    s: &Server,
    cfg: &AndroidCfg,
    avd_id: &str,
    confirm_name: Option<&str>,
) -> Result<(registry::DeviceEntry, PathBuf), Response> {
    let home = avd_home(cfg).await;
    let Some(dev) = registry::list_devices(&s.home, &home)
        .into_iter()
        .find(|d| d.avd_id == avd_id)
    else {
        return Err(err_json(StatusCode::NOT_FOUND, "no such AVD"));
    };
    if dev.runtime.is_some() {
        return Err(err_json(
            StatusCode::CONFLICT,
            &format!("{} is running — stop it first", dev.name),
        ));
    }
    if dev.locked_by_another_process {
        return Err(err_json(
            StatusCode::CONFLICT,
            &format!(
                "{} is locked by another process — it is probably open in Android Studio",
                dev.name
            ),
        ));
    }
    if confirm_name != Some(dev.name.as_str()) {
        return Err(err_json(
            StatusCode::BAD_REQUEST,
            &format!("type {} to confirm", dev.name),
        ));
    }
    let Some(summary) = sdk::list_avds(&home).into_iter().find(|a| a.avd_id == avd_id) else {
        return Err(err_json(StatusCode::NOT_FOUND, "no such AVD"));
    };
    Ok((dev, PathBuf::from(summary.dir)))
}

async fn wipe_avd_route(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(avd_id): UrlPath<String>,
    body: Bytes,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let parsed: Option<Value> = serde_json::from_slice(&body).ok();
    let confirm = parsed.as_ref().and_then(|v| v["confirmName"].as_str());
    let (_, dir) = match assert_destructible(&s, &cfg, &avd_id, confirm).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    match ops::wipe_avd_data(&dir) {
        Ok((removed, freed, message)) => api::ok(json!({
            "removed": removed,
            "freedBytes": freed,
            "message": message,
        }))
        .into_response(),
        Err(msg) => err_json(StatusCode::BAD_REQUEST, &msg),
    }
}

async fn delete_avd_route(
    State(s): State<Server>,
    headers: HeaderMap,
    UrlPath(avd_id): UrlPath<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Some(r) = assert_control_allowed(&headers, cfg.auth_enabled) {
        return r;
    }
    let parsed: Option<Value> = serde_json::from_slice(&body).ok();
    let confirm = parsed
        .as_ref()
        .and_then(|v| v["confirmName"].as_str())
        .or_else(|| q.get("confirmName").map(String::as_str));
    let (dev, _) = match assert_destructible(&s, &cfg, &avd_id, confirm).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let discovered = sdk::discover_sdk(cfg.sdk_root.as_deref()).await;
    let Some(avdm) = discovered.avdmanager.path else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "the SDK command-line tools are not installed — PPM cannot delete an AVD",
        );
    };
    if let Err(msg) =
        ops::delete_avd(Path::new(&avdm), &dev.name, Path::new(&discovered.avd_home)).await
    {
        return err_json(StatusCode::BAD_REQUEST, &msg);
    }
    registry::release_ownership(&s.home, &dev.name);
    api::ok(json!({ "deleted": dev.name })).into_response()
}

/// `/ws/android` upgrade handler (`src/server/index.ts` + `src/server/ws/android.ts`).
pub async fn ws_upgrade(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    let cfg = match load_cfg(&s).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if cfg.auth_enabled && !s.token.is(q.get("token").map(String::as_str)) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }
    if !sdk::is_android_enabled() {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    if !cfg.auth_enabled {
        return (
            StatusCode::FORBIDDEN,
            "Forbidden: android emulator control requires PPM authentication to be enabled",
        )
            .into_response();
    }

    ws.on_upgrade(move |mut socket| async move {
        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<session::OutboundControl>();
        let (frame_tx, mut frame_rx) =
            mpsc::channel::<Vec<u8>>(session::MAX_QUEUED_VIDEO_FRAMES);
        let closed = Arc::new(AtomicBool::new(false));
        let viewer_id = uuid::Uuid::new_v4().to_string();
        let mut authed = false;
        let mut attached_session: Option<Arc<session::DeviceSession>> = None;

        loop {
            tokio::select! {
                biased;
                Some(ctrl) = ctrl_rx.recv() => {
                    match ctrl {
                        session::OutboundControl::Text(t) => {
                            if socket.send(Message::Text(t.into())).await.is_err() {
                                break;
                            }
                        }
                        session::OutboundControl::Close(code, reason) => {
                            let _ = socket.send(Message::Close(Some(CloseFrame {
                                code,
                                reason: reason.into(),
                            }))).await;
                            break;
                        }
                    }
                }
                Some(bin) = frame_rx.recv() => {
                    if socket.send(Message::Binary(bin.into())).await.is_err() {
                        break;
                    }
                }
                incoming = socket.recv() => {
                    match incoming {
                        Some(Ok(Message::Text(text))) => {
                            // Re-check flag and auth.enabled on every message just like TS ws/android.ts.
                            if !sdk::is_android_enabled() {
                                let _ = socket.send(Message::Close(Some(CloseFrame {
                                    code: 1008,
                                    reason: "android emulator support is disabled".into(),
                                }))).await;
                                break;
                            }
                            if let Ok(cur_cfg) = load_cfg(&s).await {
                                if !cur_cfg.auth_enabled {
                                    let _ = socket.send(Message::Close(Some(CloseFrame {
                                        code: 1008,
                                        reason: "android emulator control requires PPM authentication to be enabled".into(),
                                    }))).await;
                                    break;
                                }
                            }
                            if !authed {
                                let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
                                    let _ = socket.send(Message::Close(Some(CloseFrame {
                                        code: 1008,
                                        reason: "expected auth message".into(),
                                    }))).await;
                                    break;
                                };
                                let nonce = if parsed.get("type").and_then(Value::as_str) == Some("auth") {
                                    parsed.get("nonce").and_then(Value::as_str)
                                } else {
                                    None
                                };
                                let Some(device_id) = nonce.and_then(|n| s.android.nonces.consume(n)) else {
                                    let _ = socket.send(Message::Close(Some(CloseFrame {
                                        code: 1008,
                                        reason: "invalid or expired session nonce".into(),
                                    }))).await;
                                    break;
                                };
                                let Some(emu) = registry::find_running_by_device_id(&device_id) else {
                                    let _ = socket.send(Message::Close(Some(CloseFrame {
                                        code: 1011,
                                        reason: "that emulator is no longer running".into(),
                                    }))).await;
                                    break;
                                };
                                authed = true;
                                let quality = session::AndroidQuality::parse(
                                    parsed.get("quality").and_then(Value::as_str),
                                );
                                let handle = session::AndroidViewerHandle {
                                    id: viewer_id.clone(),
                                    ctrl_tx: ctrl_tx.clone(),
                                    frame_tx: frame_tx.clone(),
                                    closed: closed.clone(),
                                };
                                match s.android.sessions.attach(handle, &device_id, emu, quality).await {
                                    Ok(sess) => attached_session = Some(sess),
                                    Err(err) => {
                                        let _ = socket.send(Message::Text(json!({
                                            "type": "error",
                                            "message": err,
                                            "fatal": true,
                                        }).to_string().into())).await;
                                        let _ = socket.send(Message::Close(Some(CloseFrame {
                                            code: 1011,
                                            reason: "session failed to start".into(),
                                        }))).await;
                                        break;
                                    }
                                }
                            } else if let Some(ref sess) = attached_session {
                                sess.handle_message(&viewer_id, &text).await;
                            }
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                        _ => {}
                    }
                }
            }
        }
        closed.store(true, Ordering::SeqCst);
        if let Some(sess) = attached_session {
            s.android.sessions.detach(&sess, &viewer_id).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hpack_huffman_decodes_rfc7541_vectors() {
        // RFC 7541 C.4.1: "www.example.com"
        let www = [0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab, 0x90, 0xf4, 0xff];
        assert_eq!(
            h2_grpc::huffman_decode(&www).as_deref(),
            Some(b"www.example.com".as_slice())
        );
        // RFC 7541 C.4.2: "no-cache"
        let nocache = [0xa8, 0xeb, 0x10, 0x64, 0x9c, 0xbf];
        assert_eq!(
            h2_grpc::huffman_decode(&nocache).as_deref(),
            Some(b"no-cache".as_slice())
        );
    }

    #[test]
    fn avd_name_validation_and_lock_pid_bounds() {
        assert!(ops::validate_avd_name("Pixel_9.API-35").is_none());
        assert!(ops::validate_avd_name("").is_some());
        assert!(ops::validate_avd_name("-bad").is_some());
        assert!(ops::validate_avd_name("has space").is_some());
        assert!(ops::validate_avd_name(&"a".repeat(64)).is_some());

        // Checked positive i32 PID parser
        assert!(sdk::parse_positive_pid_str("0\0").is_none());
        assert!(sdk::parse_positive_pid_str("-10").is_none());
        assert!(sdk::parse_positive_pid_str("99999999999999").is_none());
        assert_eq!(
            sdk::parse_positive_pid_str("519772\0").map(|p| p.as_raw_nonzero().get()),
            Some(519772)
        );
    }

    #[test]
    fn wipe_avd_uses_strict_allowlist_and_keeps_config_and_factory_image() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.ini"), "AvdId=Pixel_9\n").unwrap();
        std::fs::write(dir.path().join("userdata.img"), "factory").unwrap();
        std::fs::write(dir.path().join("custom.keep"), "keep").unwrap();
        std::fs::write(dir.path().join("userdata-qemu.img.qcow2"), "12345").unwrap();
        std::fs::create_dir_all(dir.path().join("snapshots")).unwrap();
        std::fs::write(dir.path().join("snapshots/s1"), "snap").unwrap();

        let (removed, freed, _) = ops::wipe_avd_data(dir.path()).unwrap();
        assert!(removed.contains(&"userdata-qemu.img.qcow2".to_string()));
        assert!(removed.contains(&"snapshots/".to_string()));
        assert_eq!(freed, 9);
        assert!(dir.path().join("config.ini").exists());
        assert!(dir.path().join("userdata.img").exists());
        assert!(dir.path().join("custom.keep").exists());
        assert!(!dir.path().join("userdata-qemu.img.qcow2").exists());
        assert!(!dir.path().join("snapshots").exists());
    }

    #[test]
    fn video_frame_header_and_logcat_parser_match_protocol() {
        let frame = session::encode_video_frame(true, false, 2, 3, 42, 123.5, &[0, 0, 0, 1, 0x65]);
        assert_eq!(frame.len(), 27);
        assert_eq!(frame[0], 1);
        assert_eq!(frame[1], session::VIDEO_FLAG_KEYFRAME);
        assert_eq!(u16::from_le_bytes([frame[2], frame[3]]), 2);
        assert_eq!(u16::from_le_bytes([frame[4], frame[5]]), 3);
        assert_eq!(u32::from_le_bytes([frame[6], frame[7], frame[8], frame[9]]), 42);
        assert_eq!(u32::from_le_bytes([frame[18], frame[19], frame[20], frame[21]]), 5);

        let parsed = session::parse_logcat_line("12-01 10:11:12.345  1234  5678 E ActivityManager: boom", 7).unwrap();
        assert_eq!(parsed.id, 7);
        assert_eq!(parsed.pid, 1234);
        assert_eq!(parsed.tid, 5678);
        assert_eq!(parsed.level, "error");
        assert_eq!(parsed.tag, "ActivityManager");
        assert_eq!(parsed.message, "boom");
    }

    #[test]
    fn device_profiles_parser_and_android_nonces() {
        let sample = "id: 46 or \"pixel_9\"\n    Name: Pixel 9\n    OEM : Google\n---------\nid: 47 or \"tv_1080p\"\n    Name: Android TV (1080p)\n    OEM : Google\n    Tag : android-tv\n---------\n";
        let profs = ops::parse_device_profiles(sample);
        assert_eq!(profs.len(), 2);
        assert_eq!(profs[0].id, "pixel_9");
        assert_eq!(profs[0].kind, "phone");
        assert_eq!(profs[0].tag, None);
        assert_eq!(profs[1].id, "tv_1080p");
        assert_eq!(profs[1].kind, "tv");
        assert_eq!(profs[1].tag.as_deref(), Some("android-tv"));

        let nonces = ops::AndroidNonceStore::default();
        let n = nonces.mint("123:8554");
        assert_eq!(nonces.consume(&n).as_deref(), Some("123:8554"));
        assert_eq!(nonces.consume(&n), None);
        let n2 = nonces.mint("123:8554");
        nonces.revoke_all();
        assert_eq!(nonces.consume(&n2), None);
    }

    #[test]
    fn h264_nal_splitter_and_au_assembler_extract_avc1() {
        let mut asm = crate::media_h264::AccessUnitAssembler::default();
        let stream: Vec<u8> = vec![
            0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f, // SPS -> avc1.42c01f
            0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x01, 0x02, // IDR (first_mb_in_slice=0 -> bit7=1)
            0, 0, 0, 1, 0x41, 0x9a, 0x03, 0x04, // non-IDR slice starting next picture
            0, 0, 0, 1, 0x41, 0x9a, 0x05, 0x06, // next picture flushes previous
            0, 0, 0, 1, 0x09, 0x10,             // trailing delimiter so splitter yields slice 2
        ];
        let aus = asm.push(&stream);
        assert_eq!(aus.len(), 2);
        assert!(aus[0].is_key);
        assert!(!aus[1].is_key);
        assert_eq!(
            asm.cached_sps().and_then(crate::media_h264::avc1_codec_string).as_deref(),
            Some("avc1.42c01f")
        );
    }

    #[tokio::test]
    async fn stage_apk_upload_checks_zip_limit_and_cleans_on_drop() {
        let dir = std::env::temp_dir().join(format!("ppm-apk-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        // Non-zip rejected and leaves no staged file.
        let err = ops::stage_apk_upload(&dir, Body::from("NOT-A-ZIP")).await.unwrap_err();
        assert_eq!(err, "that file is not an APK (no zip header)");
        assert_eq!(
            std::fs::read_dir(ops::apk_staging_dir(&dir)).unwrap().count(),
            0
        );

        // Over-limit rejected and leaves no staged file.
        let err = ops::stage_apk_upload_with_limit(
            &dir,
            Body::from(b"PK\x03\x040123456789".to_vec()),
            8,
        )
        .await
        .unwrap_err();
        assert!(err.contains("limit"));
        assert_eq!(
            std::fs::read_dir(ops::apk_staging_dir(&dir)).unwrap().count(),
            0
        );

        // Cancelled mid-stream drops StagedFileGuard and removes partial file.
        use futures_util::stream::{self, StreamExt as _};
        {
            let s = stream::once(async {
                Ok::<Bytes, std::io::Error>(Bytes::from_static(b"PK\x03\x04partial"))
            })
            .chain(stream::pending());
            let fut = ops::stage_apk_upload(&dir, Body::from_stream(s));
            tokio::pin!(fut);
            let _ = tokio::time::timeout(Duration::from_millis(50), &mut fut).await;
        }
        assert_eq!(
            std::fs::read_dir(ops::apk_staging_dir(&dir)).unwrap().count(),
            0
        );

        // Valid zip succeeds and returns staged path.
        let (staged, n) = ops::stage_apk_upload(&dir, Body::from(b"PK\x03\x04ok".to_vec()))
            .await
            .unwrap();
        assert_eq!(n, 6);
        assert!(staged.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
