//! `/api/console-host/*` (`src/server/routes/console-host.ts`): what PPM knows about the Console Host
//! service, behind PPM's login.
//!
//! - `GET /status`: the service's `hello` + `status` (control pipe, `console_host_status.rs`) and how
//!   recent openings went;
//! - `POST /off`: the emergency off any user may ask for (turning it back on needs an admin);
//! - `PUT /admin-unlock {mode, expect?}`: whether the owner's own Tailscale devices open admin screens without a
//!   passkey (`console_host_admin_unlock.rs`). It needs the owner's token and a same-host `Origin` (so the `ppm` CLI
//!   and a bare `curl` are turned away). That is a guardrail, not a boundary: anything running as the signed-in user
//!   can also write the service's control pipe, so the boundary is the ceiling an administrator set;
//! - `POST /path-used`: the Remote Desktop container reports which path an opening took;
//! - `PUT /files?name=`: a file sent from a viewer, streamed into the user's Downloads;
//! - `GET /copied-files`: the files the user copied on this machine, to download one by one;
//! - `POST /restart-machine`: restart this machine, as the signed-in user could.
//!
//! None of these go through the service but status and off: files and the restart use the signed-in
//! user's own rights, and control of the screen only ever goes through a session the service
//! authenticated with a passkey (the relay socket, `console_host_relay.rs`). Writes refuse a foreign
//! `Origin`, so another page cannot use the browser's stored login for them.
//!
//! Where no service exists (everything but Windows) status is `supported: false`, off answers that the
//! service is not running, and copied files and the restart are not offered.
use crate::{api::ok, Server};
use axum::{
    body::Bytes,
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

static STATS_LOCK: Mutex<()> = Mutex::new(());

const OPEN_PATHS: &[&str] = &["direct", "direct-window", "relay", "legacy", "blocked"];
const STATS_FILE: &str = "console-host-paths.json";
const MAX_REASON_CHARS: usize = 80;

pub fn routes() -> Router<Server> {
    let console_host = Router::new()
        .route("/status", get(status))
        .route("/owner-public-key", get(owner_public_key))
        .route("/passkeys", get(passkeys))
        .route("/off", post(off))
        .route("/admin-unlock", put(admin_unlock))
        .route("/path-used", post(path_used))
        .route("/files", put(files))
        .route("/copied-files", get(copied_files))
        .route("/restart-machine", post(restart_machine))
        .fallback(crate::static_files::unmatched_req)
        .method_not_allowed_fallback(crate::static_files::unmatched_req);
    Router::new().nest("/api/console-host", console_host)
}

fn err_json(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "ok": false, "error": message.into() }))).into_response()
}

fn owner_authorized(s: &Server, headers: &HeaderMap) -> bool {
    s.token.is(headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")))
}

async fn owner_public_key(State(s): State<Server>, headers: HeaderMap) -> Response {
    if !owner_authorized(&s, &headers) { return err_json(StatusCode::UNAUTHORIZED, "PPM owner authentication required"); }
    match super::console_host_passkeys::public_key(&s).await {
        Ok(v) => ok(v).into_response(),
        Err(e) => err_json(StatusCode::FORBIDDEN, e),
    }
}

async fn passkeys(State(s): State<Server>, headers: HeaderMap) -> Response {
    if !owner_authorized(&s, &headers) { return err_json(StatusCode::UNAUTHORIZED, "PPM owner authentication required"); }
    match super::console_host_passkeys::list(&s).await {
        Ok(v) => ok(json!({"passkeys":v})).into_response(),
        Err(e) => err_json(StatusCode::FORBIDDEN, e),
    }
}

fn host_only(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let end = rest.find(']')?;
        return Some(format!("[{}]", rest[..end].to_ascii_lowercase()));
    }
    let host = trimmed.split(':').next()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

/// Hostname-only check matching TS `crossOrigin` in `routes/console-host.ts`.
pub(crate) fn cross_origin(headers: &HeaderMap) -> Option<Response> {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())?;
    let origin_host = url::Url::parse(origin)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()));
    let req_host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(host_only);
    match (origin_host, req_host) {
        (Some(a), Some(b)) if a == b => None,
        _ => Some(err_json(StatusCode::FORBIDDEN, "cross-origin request rejected")),
    }
}

fn stats_path(home: &Path) -> PathBuf {
    home.join(STATS_FILE)
}

fn empty_stats() -> Value {
    json!({
        "counts": {
            "direct": 0,
            "direct-window": 0,
            "relay": 0,
            "legacy": 0,
            "blocked": 0,
        },
        "fallbacks": 0,
    })
}

/// `typeof n === "number" && Number.isSafeInteger(n) && n >= 0`: `1e1` and `1.0` are whole numbers, `-0` is 0.
fn non_neg_safe_int(v: &Value) -> Option<u64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n)).then_some(n as u64)
}

/// `reason.slice(0, 80)`: the first 80 UTF-16 code units (a pair cut in two cannot be a Rust string and becomes U+FFFD).
fn cap_reason(reason: &str) -> String {
    let units: Vec<u16> = reason.encode_utf16().take(MAX_REASON_CHARS).collect();
    String::from_utf16_lossy(&units)
}

pub(crate) fn read_path_stats(home: &Path) -> Value {
    let file = stats_path(home);
    // `readFileSync(file, "utf8")` replaces what is not UTF-8 instead of failing, and `JSON.parse` is the engine's own.
    let Ok(bytes) = fs::read(&file) else {
        return empty_stats();
    };
    let text = String::from_utf8_lossy(&bytes);
    let Ok((raw, _)) = crate::cli::slice_d::jsc_json::parse_exact(&text) else {
        return empty_stats();
    };
    let mut out = empty_stats();
    for &p in OPEN_PATHS {
        if let Some(n) = raw.get("counts").and_then(|c| c.get(p)).and_then(non_neg_safe_int) {
            out["counts"][p] = json!(n);
        }
    }
    if let Some(n) = raw.get("fallbacks").and_then(non_neg_safe_int) {
        out["fallbacks"] = json!(n);
    }
    if let Some(last) = raw.get("last").and_then(Value::as_object) {
        if let (Some(path), Some(at)) = (
            last.get("path").and_then(Value::as_str).filter(|p| OPEN_PATHS.contains(p)),
            last.get("at").and_then(Value::as_str),
        ) {
            let mut obj = json!({ "path": path, "at": at });
            if let Some(reason) = last.get("reason").and_then(Value::as_str) {
                obj["reason"] = json!(cap_reason(reason));
            }
            out["last"] = obj;
        }
    }
    out
}

/// `new Date().toISOString()`: always three fractional digits and a `Z`.
fn iso_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(crate) fn record_path_used(
    home: &Path,
    path: &str,
    reason: Option<&str>,
    fallback: bool,
    now_iso: &str,
) -> Result<Value, String> {
    let _guard = STATS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut stats = read_path_stats(home);
    let cur = stats["counts"][path].as_u64().unwrap_or(0);
    stats["counts"][path] = json!(cur.saturating_add(1));
    if fallback {
        let fb = stats["fallbacks"].as_u64().unwrap_or(0);
        stats["fallbacks"] = json!(fb.saturating_add(1));
    }
    let mut last = json!({ "path": path, "at": now_iso });
    if let Some(r) = reason.filter(|r| !r.is_empty()) {
        last["reason"] = json!(cap_reason(r));
    }
    stats["last"] = last;

    fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let file = stats_path(home);
    let tmp = home.join(format!("{STATS_FILE}.{}.{}.tmp", std::process::id(), &uuid::Uuid::new_v4().to_string()[..8]));
    fs::write(&tmp, stats.to_string()).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &file).map_err(|e| e.to_string())?;
    Ok(stats)
}

async fn status(State(s): State<Server>) -> Response {
    let home = s.home.clone();
    let (service, paths) = tokio::join!(
        super::console_host_status::current_status(),
        tokio::task::spawn_blocking(move || read_path_stats(&home)),
    );
    let mut body = service;
    body["paths"] = paths.unwrap_or_else(|_| empty_stats());
    ok(body).into_response()
}

async fn off(headers: HeaderMap) -> Response {
    if let Some(refused) = cross_origin(&headers) {
        return refused;
    }
    let pipes = super::console_host_pipe::pipes();
    match super::console_host_status::turn_off(&pipes, super::console_host_pipe::CONTROL_TIMEOUT).await {
        Ok(()) => ok(json!({ "off": true })).into_response(),
        Err(e) => err_json(StatusCode::BAD_GATEWAY, e),
    }
}

/// `PUT /admin-unlock {mode, expect?}`: the owner sets what the signed-in user prefers, inside the ceiling an
/// administrator allowed on the machine. It lowers protection when the mode is `tailscale-device`, so it is offered
/// only from PPM's own page (a request with no `Origin`, a foreign one, or one that says it comes from an AI chat is
/// refused); the Assistant has its own tool, which asks for a card. A program that forges those headers, or writes the
/// control pipe itself, gets the same result: only the ceiling holds against it. `expect`: an Undo's way to say "only
/// if the setting still is what the card left" (409 otherwise).
async fn admin_unlock(State(s): State<Server>, headers: HeaderMap, ext: axum::http::Extensions, raw: Bytes) -> Response {
    use super::console_host_admin_unlock::{set, Refusal};
    if let Some(refused) = cross_origin(&headers) {
        return refused;
    }
    if !owner_authorized(&s, &headers) {
        return err_json(StatusCode::UNAUTHORIZED, "PPM owner authentication required");
    }
    // `cross_origin` lets a request with no `Origin` through (the CLI, curl): not this one.
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()).is_none_or(str::is_empty) {
        return err_json(StatusCode::FORBIDDEN, "Changing how admin screens open is only offered from PPM's own page");
    }
    if crate::chat_cli_token::from_ai_chat(&headers, &ext) {
        return err_json(StatusCode::FORBIDDEN, "Changing how admin screens open is not offered to an AI chat; ask the PPM Assistant, which shows a card first");
    }
    let body = serde_json::from_slice::<Value>(&raw).ok();
    let field = |k: &str| body.as_ref().and_then(|b| b.get(k)).and_then(Value::as_str).map(str::to_owned);
    let Some(mode) = field("mode") else {
        return err_json(StatusCode::BAD_REQUEST, "expected { mode }");
    };
    match set(&super::console_host_pipe::pipes(), &mode, field("expect").as_deref(), super::console_host_pipe::CONTROL_TIMEOUT).await {
        Ok(v) => ok(v).into_response(),
        Err(Refusal::BadMode) => err_json(StatusCode::BAD_REQUEST, Refusal::BadMode.message()),
        Err(r @ (Refusal::AboveCeiling | Refusal::NeedsUpdate | Refusal::Changed)) => err_json(StatusCode::CONFLICT, r.message()),
        Err(r) => err_json(StatusCode::BAD_GATEWAY, r.message()),
    }
}

async fn files(
    State(s): State<Server>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    body: axum::body::Body,
) -> Response {
    if let Some(refused) = cross_origin(&headers) {
        return refused;
    }
    let name = q.get("name").map(String::as_str).unwrap_or("");
    // Bun hands TS's handler no body at all for a request that carries none (`Content-Length: 0`, or neither it nor
    // `Transfer-Encoding`), and `uploadFile` refuses that after the name and the folder (rust-rewrite ffa896c82).
    let length = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).map(str::trim);
    let empty = length == Some("0") || (length.is_none() && !headers.contains_key(header::TRANSFER_ENCODING));
    super::console_host_files::save_to_downloads(s, name, body, empty).await
}

async fn path_used(State(s): State<Server>, headers: HeaderMap, raw: Bytes) -> Response {
    if let Some(refused) = cross_origin(&headers) {
        return refused;
    }
    let Ok(body) = serde_json::from_slice::<Value>(&raw) else {
        return err_json(StatusCode::BAD_REQUEST, "expected JSON");
    };
    let Some(path) = body.get("path").and_then(Value::as_str).filter(|p| OPEN_PATHS.contains(p)) else {
        return err_json(StatusCode::BAD_REQUEST, "unknown path");
    };
    let path_owned = path.to_owned();
    let reason = body.get("reason").and_then(Value::as_str).map(str::to_owned);
    let fallback = body.get("fallback").and_then(Value::as_bool) == Some(true);
    let home = s.home.clone();
    let now = iso_now();
    match tokio::task::spawn_blocking(move || {
        record_path_used(&home, &path_owned, reason.as_deref(), fallback, &now)
    })
    .await
    {
        Ok(Ok(stats)) => ok(stats).into_response(),
        Ok(Err(e)) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn copied_files() -> Response {
    ok(super::console_host_files::read_copied_files().await).into_response()
}

fn restart_refusal(headers: &HeaderMap, ext: &axum::http::Extensions, body: Option<&Value>) -> Option<(StatusCode, &'static str)> {
    if crate::chat_cli_token::from_ai_chat(headers, ext) {
        return Some((
            StatusCode::FORBIDDEN,
            "Restarting the machine is not available from an AI chat; ask the user to press Restart in PPM",
        ));
    }
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()).is_none_or(str::is_empty) {
        return Some((
            StatusCode::FORBIDDEN,
            "Restarting the machine is only offered from PPM's own page",
        ));
    }
    let confirmed = body
        .and_then(Value::as_object)
        .and_then(|o| o.get("confirm"))
        .and_then(Value::as_bool)
        == Some(true);
    if !confirmed {
        return Some((StatusCode::BAD_REQUEST, "Expected { confirm: true }"));
    }
    None
}

async fn restart_machine(headers: HeaderMap, ext: axum::http::Extensions, raw: Bytes) -> Response {
    if let Some(refused) = cross_origin(&headers) {
        return refused;
    }
    let body = serde_json::from_slice::<Value>(&raw).ok();
    if let Some((status, error)) = restart_refusal(&headers, &ext, body.as_ref()) {
        return err_json(status, error);
    }
    match super::console_host_files::restart_machine().await {
        Ok(()) => ok(json!({ "restarting": true, "inSeconds": 5 })).into_response(),
        Err(e) => err_json(StatusCode::BAD_GATEWAY, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    /// A request that came in on a chat token carries `Caller::Chat` and no header: still an AI chat's.
    #[test]
    fn ai_chat_checks_honour_caller_without_header() {
        let mut chat = axum::http::Extensions::new();
        chat.insert(crate::chat_cli_token::Caller::Chat { session: "s".into(), project: "p".into() });
        let (status, why) = restart_refusal(&HeaderMap::new(), &chat, None).expect("refused");
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(why.contains("AI chat"), "{why}");
        let plain = restart_refusal(&HeaderMap::new(), &axum::http::Extensions::new(), None);
        assert_ne!(plain.map(|(_, w)| w), Some(why), "without a chat mark another check answers");
    }

    async fn read_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, val)
    }

    #[tokio::test]
    async fn admin_unlock_needs_the_owner_a_known_mode_and_never_an_ai_chat() {
        let tmp = tempfile::tempdir().unwrap();
        let app = routes().with_state(crate::test_server(tmp.path()));
        let put = |headers: &[(&str, &str)], body: &str| {
            let mut r = Request::put("/api/console-host/admin-unlock").header("host", "ppm.local:3210");
            for (k, v) in headers {
                r = r.header(*k, *v);
            }
            r.body(Body::from(body.to_owned())).unwrap()
        };
        let owner = ("authorization", "Bearer test-token");
        let own_page = ("origin", "http://ppm.local:5173");
        let (st, _) = read_json(app.clone().oneshot(put(&[], r#"{"mode":"passkey"}"#)).await.unwrap()).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        let (st, _) = read_json(app.clone().oneshot(put(&[("authorization", "Bearer other")], r#"{"mode":"passkey"}"#)).await.unwrap()).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        let (st, _) = read_json(app.clone().oneshot(put(&[owner, ("origin", "https://evil.example")], r#"{"mode":"passkey"}"#)).await.unwrap()).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        // The owner's token with no Origin (the `ppm` CLI, a bare curl) is turned away too.
        let (st, body) = read_json(app.clone().oneshot(put(&[owner], r#"{"mode":"tailscale-device"}"#)).await.unwrap()).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert!(body["error"].as_str().unwrap().contains("PPM's own page"));
        let (st, body) = read_json(app.clone().oneshot(put(&[owner, own_page, ("x-ppm-ai-chat", "1")], r#"{"mode":"tailscale-device"}"#)).await.unwrap()).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert!(body["error"].as_str().unwrap().contains("Assistant"));
        let (st, _) = read_json(app.clone().oneshot(put(&[owner, own_page], "{not json")).await.unwrap()).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, body) = read_json(app.clone().oneshot(put(&[owner, own_page], r#"{"mode":"root"}"#)).await.unwrap()).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("tailscale-device"));
        // No service on this host: the owner's valid request is answered, not crashed.
        let (st, body) = read_json(app.oneshot(put(&[owner, own_page], r#"{"mode":"passkey"}"#)).await.unwrap()).await;
        assert_eq!(st, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"], "the service is not running");
    }

    #[tokio::test]
    async fn linux_console_host_routes_match_ts_76b70b9d1_shape_and_guards() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let app = routes().with_state(server.clone());

        // GET /status starts unsupported/absent with zeroed path counts.
        let (st, body) = read_json(
            app.clone()
                .oneshot(Request::get("/api/console-host/status").body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            body,
            json!({
                "ok": true,
                "data": {
                    "supported": false,
                    "service": "absent",
                    "paths": {
                        "counts": {
                            "direct": 0,
                            "direct-window": 0,
                            "relay": 0,
                            "legacy": 0,
                            "blocked": 0,
                        },
                        "fallbacks": 0,
                    },
                },
            })
        );

        // POST /path-used rejects cross-origin, malformed JSON, and unknown paths.
        let (st, body) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/console-host/path-used")
                        .header("host", "ppm.local:3210")
                        .header("origin", "https://evil.example")
                        .body(Body::from(r#"{"path":"legacy"}"#))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "cross-origin request rejected");

        let (st, body) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/console-host/path-used")
                        .body(Body::from("{not-json"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "expected JSON");

        let (st, body) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/console-host/path-used")
                        .body(Body::from(r#"{"path":"teleport"}"#))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "unknown path");

        // Same-host origin records count, fallback, and caps reason at 80 Unicode chars.
        let long_reason = "ế".repeat(95);
        let payload = json!({ "path": "legacy", "reason": long_reason, "fallback": true }).to_string();
        let (st, body) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/console-host/path-used")
                        .header("host", "ppm.local:3210")
                        .header("origin", "http://ppm.local:5173")
                        .body(Body::from(payload))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["counts"]["legacy"], 1);
        assert_eq!(body["data"]["fallbacks"], 1);
        assert_eq!(body["data"]["last"]["path"], "legacy");
        assert_eq!(
            body["data"]["last"]["reason"].as_str().unwrap().chars().count(),
            MAX_REASON_CHARS
        );

        // Subsequent GET /status surfaces the persisted stats.
        let (st, body) = read_json(
            app.clone()
                .oneshot(Request::get("/api/console-host/status").body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["paths"]["counts"]["legacy"], 1);
        assert_eq!(body["data"]["paths"]["fallbacks"], 1);

        // POST /off returns 502 on Linux.
        let (st, body) = read_json(
            app.clone()
                .oneshot(Request::post("/api/console-host/off").body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"], "the service is not running");

        // GET /copied-files reports unsupported on Linux.
        let (st, body) = read_json(
            app.clone()
                .oneshot(Request::get("/api/console-host/copied-files").body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"], json!({ "supported": false, "files": [] }));

        // POST /restart-machine enforces AI-chat, Origin, and confirm guards, then returns 502 on Linux.
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/console-host/restart-machine")
                        .header("host", "ppm.local:3210")
                        .header("origin", "http://ppm.local:3210")
                        .header("x-ppm-ai-chat", "1")
                        .body(Body::from(r#"{"confirm":true}"#))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/console-host/restart-machine")
                        .body(Body::from(r#"{"confirm":true}"#))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let (st, body) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/console-host/restart-machine")
                        .header("host", "ppm.local:3210")
                        .header("origin", "http://ppm.local:3210")
                        .body(Body::from(r#"{"confirm":false}"#))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Expected { confirm: true }");

        let (st, body) = read_json(
            app.oneshot(
                Request::post("/api/console-host/restart-machine")
                    .header("host", "ppm.local:3210")
                    .header("origin", "http://ppm.local:3210")
                    .body(Body::from(r#"{"confirm":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"], "restarting from PPM is only offered on Windows");
    }
}
