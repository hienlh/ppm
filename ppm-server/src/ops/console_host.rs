//! `/api/console-host/*` (TS `src/server/routes/console-host.ts`; `console-host-path-stats.ts` at `76b70b9d1`,
//! the rest at 62d8b6e2b):
//! - `GET /status`: the service's `hello` + `status` through its control pipe (`console_host_service`), with how
//!   recent openings went; `{ supported: false, service: "absent", paths }` where no service can exist (off Windows);
//! - `POST /off`: the emergency off through the control pipe; `502` with why when it is not running or not answering;
//! - `POST /path-used`: validates and persists opening-path counts in `<home>/console-host-paths.json`;
//! - `PUT /files?name=`: a file sent from a viewer, streamed into the user's Downloads (TS `saveToDownloads`),
//!   numbered when the name is taken;
//! - `GET /copied-files`: the clipboard's file list on Windows, `{ supported: false, files: [] }` elsewhere;
//! - `POST /restart-machine`: the origin/AI-chat/confirm guards, then `shutdown /r` on Windows, a `502` elsewhere.
use crate::{api::ok, Server};
use axum::{
    body::{Body, Bytes},
    extract::{RawQuery, State},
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
        .route("/off", post(off))
        .route("/path-used", post(path_used))
        .route("/copied-files", get(copied_files))
        .route("/restart-machine", post(restart_machine))
        .route("/files", put(put_files))
        .fallback(crate::static_files::unmatched_req)
        .method_not_allowed_fallback(crate::static_files::unmatched_req);
    Router::new().nest("/api/console-host", console_host)
}

fn err_json(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "ok": false, "error": message.into() }))).into_response()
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
    let paths = tokio::task::spawn_blocking(move || read_path_stats(&home))
        .await
        .unwrap_or_else(|_| empty_stats());
    let mut body = crate::ops::console_host_service::status().await;
    body["paths"] = paths;
    ok(body).into_response()
}

async fn off(headers: HeaderMap) -> Response {
    if let Some(refused) = cross_origin(&headers) {
        return refused;
    }
    match crate::ops::console_host_service::turn_off().await {
        Ok(()) => ok(json!({ "off": true })).into_response(),
        Err(e) => err_json(StatusCode::BAD_GATEWAY, e),
    }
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

/// TS `safeFileName`: the name a sent file is stored under, its last path segment with nothing a path could use.
pub(crate) fn safe_file_name(raw: &str) -> Option<String> {
    let last = raw.rsplit(['\\', '/']).next().unwrap_or("");
    // Windows refuses these characters and control codes; a trailing dot or space is dropped by it.
    let replaced: String = last.chars().map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\u{0}'..='\u{1f}') { '_' } else { c }).collect();
    let stripped = replaced.trim_end_matches(['.', ' ']);
    let trimmed = crate::basic::appearance::js_trim(stripped);
    // `.slice(0, 200)` counts UTF-16 units; a pair cut in two cannot be a Rust string and becomes U+FFFD.
    let units: Vec<u16> = trimmed.encode_utf16().take(200).collect();
    let cleaned = String::from_utf16_lossy(&units);
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return None;
    }
    // Windows device names, with or without an extension: it also treats the superscript digits ¹ ² ³ as port
    // numbers, and CONIN$ / CONOUT$ open the console. JS's `.` stops at line terminators, so the class says so.
    static DEVICE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let device = DEVICE.get_or_init(|| {
        regex::Regex::new(r"(?i)^(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]|conin\$|conout\$)(\.[^\n\r\u{2028}\u{2029}]*)?$").expect("pattern")
    });
    if device.is_match(&cleaned) {
        return Some(format!("_{cleaned}"));
    }
    Some(cleaned)
}

/// TS `numberedName`: "name.ext" → "name (n).ext"; a leading-dot name keeps its dot. The extension is Node's
/// `extname`: from the last dot, none when that dot starts the name (or the name is "..").
pub(crate) fn numbered_name(name: &str, n: u32) -> String {
    if n == 0 {
        return name.to_string();
    }
    let ext = match name.rfind('.') {
        Some(i) if i > 0 && name != ".." => &name[i..],
        _ => "",
    };
    format!("{} ({n}){ext}", &name[..name.len() - ext.len()])
}

/// `c.req.query("name")`: the first `name`, `+` read as a space.
fn query_name(raw: Option<&str>) -> String {
    raw.and_then(|q| url::form_urlencoded::parse(q.as_bytes()).find(|(k, _)| k == "name").map(|(_, v)| v.into_owned())).unwrap_or_default()
}

fn fs_err(status: StatusCode, message: &str, code: &str) -> Response {
    (status, Json(json!({ "ok": false, "error": message, "code": code }))).into_response()
}

/// TS `PUT /files` → `saveToDownloads`: one sent file into Downloads, numbered up to "(999)" when its name is taken.
async fn put_files(State(s): State<Server>, headers: HeaderMap, RawQuery(query): RawQuery, body: Body) -> Response {
    if let Some(refused) = cross_origin(&headers) {
        return refused;
    }
    let Some(name) = safe_file_name(&query_name(query.as_deref())) else {
        return fs_err(StatusCode::BAD_REQUEST, "A file name is required", "EINVAL");
    };
    let Some(dir) = crate::basic::system_info::downloads_folder().await else {
        return fs_err(StatusCode::CONFLICT, "This machine has no Downloads folder PPM can find", "ENOENT");
    };
    // Bun hands the handler no body at all for a request that carries none (`Content-Length: 0`, or neither it
    // nor `Transfer-Encoding`), and `uploadFile` refuses that before it looks at any name.
    let length = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).map(str::trim);
    if length == Some("0") || (length.is_none() && !headers.contains_key(header::TRANSFER_ENCODING)) {
        return fs_err(StatusCode::BAD_REQUEST, "Missing request body", "EINVAL");
    }
    let names = (0..1000).map(|n| numbered_name(&name, n)).collect();
    crate::files::system::upload_numbered(s, dir, names, body).await
}

async fn copied_files() -> Response {
    ok(crate::ops::console_host_service::read_copied_files().await).into_response()
}

fn restart_refusal(headers: &HeaderMap, body: Option<&Value>) -> Option<(StatusCode, &'static str)> {
    if headers.get("x-ppm-ai-chat").and_then(|v| v.to_str().ok()) == Some("1") {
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

async fn restart_machine(headers: HeaderMap, raw: Bytes) -> Response {
    if let Some(refused) = cross_origin(&headers) {
        return refused;
    }
    let body = serde_json::from_slice::<Value>(&raw).ok();
    if let Some((status, error)) = restart_refusal(&headers, body.as_ref()) {
        return err_json(status, error);
    }
    match crate::ops::console_host_service::restart_machine().await {
        Ok(()) => ok(json!({ "restarting": true, "inSeconds": 5 })).into_response(),
        Err(e) => err_json(StatusCode::BAD_GATEWAY, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    async fn read_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, val)
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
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

    #[test]
    fn sent_file_names_match_ts_safe_file_name_and_numbered_name() {
        let cases: &[(&str, Option<&str>)] = &[
            ("", None),
            ("..", None),
            ("a/b/", None),
            (" . . ", None),
            ("C:\\Users\\x\\report.pdf", Some("report.pdf")),
            ("../../etc/passwd", Some("passwd")),
            ("a<b>:c\"d|e?f*g.txt", Some("a_b__c_d_e_f_g.txt")),
            ("tab\there.txt", Some("tab_here.txt")),
            ("notes.txt. . ", Some("notes.txt")),
            ("\u{3000}name.txt", Some("name.txt")),
            ("con", Some("_con")),
            ("CON.txt", Some("_CON.txt")),
            ("com¹.log", Some("_com¹.log")),
            ("conout$", Some("_conout$")),
            ("console.txt", Some("console.txt")),
            ("com10", Some("com10")),
            ("báo cáo.pdf", Some("báo cáo.pdf")),
        ];
        for (raw, want) in cases {
            assert_eq!(safe_file_name(raw).as_deref(), *want, "{raw:?}");
        }
        assert_eq!(safe_file_name(&"x".repeat(300)).unwrap().len(), 200);
        // A surrogate pair cut by the 200-unit slice.
        let cut = safe_file_name(&format!("{}😀z", "a".repeat(199))).unwrap();
        assert_eq!(cut, format!("{}\u{fffd}", "a".repeat(199)));

        assert_eq!(numbered_name("report.pdf", 0), "report.pdf");
        assert_eq!(numbered_name("report.pdf", 1), "report (1).pdf");
        assert_eq!(numbered_name("archive.tar.gz", 2), "archive.tar (2).gz");
        assert_eq!(numbered_name(".bashrc", 1), ".bashrc (1)");
        assert_eq!(numbered_name(".env.local", 1), ".env (1).local");
        assert_eq!(numbered_name("README", 3), "README (3)");
        assert_eq!(numbered_name("a..b", 1), "a. (1).b");
        assert_eq!(query_name(Some("x=1&name=a+b%20c.txt&name=second")), "a b c.txt");
        assert_eq!(query_name(None), "");
    }

    #[tokio::test]
    async fn a_sent_file_is_numbered_never_overwrites_and_a_folder_of_that_name_refuses() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let downloads = tempfile::tempdir().unwrap();
        let dir = downloads.path().to_string_lossy().into_owned();
        let names = |n: &str| (0..1000).map(|i| numbered_name(n, i)).collect::<Vec<_>>();
        let send = |name: &str, bytes: &'static str| {
            crate::files::system::upload_numbered(server.clone(), dir.clone(), names(name), Body::from(bytes))
        };
        let (st, body) = read_json(send("report.pdf", "one").await).await;
        assert_eq!(st, StatusCode::CREATED);
        assert_eq!(body, json!({"ok": true, "data": {"path": downloads.path().join("report.pdf"), "size": 3}}));
        let (st, body) = read_json(send("report.pdf", "second").await).await;
        assert_eq!(st, StatusCode::CREATED);
        assert_eq!(body["data"]["path"], json!(downloads.path().join("report (1).pdf")));
        assert_eq!(fs::read_to_string(downloads.path().join("report.pdf")).unwrap(), "one");
        assert_eq!(fs::read_to_string(downloads.path().join("report (1).pdf")).unwrap(), "second");

        fs::create_dir(downloads.path().join("photos")).unwrap();
        let (st, body) = read_json(send("photos", "x").await).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().ends_with("photos is a directory"), "{body}");

        // Nothing is left behind but the two files and the folder.
        let mut left: Vec<String> = fs::read_dir(downloads.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["photos", "report (1).pdf", "report.pdf"]);

        // The PPM home is never a Downloads folder.
        let (st, _) = read_json(
            crate::files::system::upload_numbered(server.clone(), tmp.path().to_string_lossy().into_owned(), names("x.txt"), Body::from("x")).await,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn put_files_refuses_an_empty_body_after_the_name_and_the_folder_like_bun() {
        let tmp = tempfile::tempdir().unwrap();
        let app = routes().with_state(crate::test_server(tmp.path()));
        let req = |name: &str, len: Option<&str>| {
            let mut b = Request::put(format!("/api/console-host/files?name={name}"));
            if let Some(len) = len {
                b = b.header(header::CONTENT_LENGTH, len);
            }
            b.body(Body::empty()).unwrap()
        };
        let (st, body) = read_json(app.clone().oneshot(req("..", Some("0"))).await.unwrap()).await;
        assert_eq!((st, body["error"].clone()), (StatusCode::BAD_REQUEST, json!("A file name is required")));
        // The folder lookup runs on the real home here, so only the body refusal's shape is asserted when one exists.
        let (st, body) = read_json(app.clone().oneshot(req("a.txt", None)).await.unwrap()).await;
        assert!(
            body == json!({"ok": false, "error": "Missing request body", "code": "EINVAL"})
                || body == json!({"ok": false, "error": "This machine has no Downloads folder PPM can find", "code": "ENOENT"}),
            "{st} {body}"
        );
    }
}
