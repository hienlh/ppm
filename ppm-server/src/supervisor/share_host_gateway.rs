//! Share host HTTP gateway and `__share_host__ <port>` worker process
//! (`b22b8718:src/services/share-host/share-host-{gateway,worker}.ts`).
//!
//! Exposes ONLY the reviewer surface (`/s`, `/s/*`, `/assets/share-*`) to Cloudflare while
//! answering every other path with 404 so a public review host can never expose PPM's IDE or API.

use axum::{
    body::{to_bytes, Body},
    extract::Request,
    http::{HeaderName, HeaderValue, Method, StatusCode},
    response::Response,
    routing::any,
    Router,
};
use regex::Regex;
use std::{
    fs,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

use super::{edge::resolve_target_port, write_log_line};

pub const MAX_FORWARDED_BODY_BYTES: usize = 64 * 1024;
const DEFAULT_CONNECT_WINDOW_MS: u64 = 5_000;
const CONNECT_RETRY_MS: u64 = 250;
const DEFAULT_UPSTREAM_TIMEOUT_MS: u64 = 60_000;
#[cfg(not(windows))]
const DEFAULT_PARENT_CHECK_MS: u64 = 5_000;

const DROPPED_REQUEST_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "authorization",
    "cookie",
    "content-length",
    "expect",
];

const DROPPED_RESPONSE_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Where the share host worker atomically publishes its bound loopback port.
pub fn share_host_port_file(home: &Path) -> PathBuf {
    home.join(".share-host-port")
}

/// Parse `<bin> __share_host__ <port>`. Returns `None` if `__share_host__` is not in argv.
/// Returns `Some(Err(raw))` when the port argument is invalid (worker must exit 2).
pub fn parse_share_host_args(args: &[String]) -> Option<Result<u16, String>> {
    let idx = args.iter().position(|a| a == "__share_host__")?;
    let raw = args.get(idx + 1).map(String::as_str).unwrap_or("0");
    match raw.parse::<u16>() {
        Ok(port) => Some(Ok(port)),
        Err(_) => Some(Err(raw.to_owned())),
    }
}

/// Reviewer surface allowlist evaluated on an already dot-normalized URL pathname.
pub fn is_share_host_path(pathname: &str) -> bool {
    if pathname == "/s" || pathname.starts_with("/s/") {
        return true;
    }
    static ASSET_RE: OnceLock<Regex> = OnceLock::new();
    ASSET_RE
        .get_or_init(|| Regex::new(r"^/assets/share-[A-Za-z0-9_-]+(?:\.[A-Za-z0-9]+)+$").unwrap())
        .is_match(pathname)
}

fn is_allowed_method(pathname: &str, method: &Method) -> bool {
    if pathname.starts_with("/assets/") {
        matches!(*method, Method::GET | Method::HEAD)
    } else {
        matches!(
            *method,
            Method::GET | Method::HEAD | Method::POST | Method::PATCH | Method::DELETE
        )
    }
}

fn html_page(status: StatusCode, title: &str, text: &str, retry_after: Option<&str>) -> Response {
    let body = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta name=\"robots\" content=\"noindex, nofollow\"><title>{title}</title><style>body{{font:15px/1.5 system-ui,sans-serif;max-width:32rem;margin:15vh auto;padding:0 1.5rem;color:#333}}@media (prefers-color-scheme:dark){{body{{background:#111;color:#ddd}}}}</style></head><body><h1 style=\"font-size:1.25rem\">{title}</h1><p>{text}</p></body></html>"
    );
    let mut builder = Response::builder()
        .status(status)
        .header("content-type", "text/html; charset=utf-8")
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .header("x-robots-tag", "noindex, nofollow")
        .header("referrer-policy", "no-referrer")
        .header(
            "content-security-policy",
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
        );
    if let Some(ra) = retry_after {
        builder = builder.header("retry-after", ra);
    }
    builder.body(Body::from(body)).unwrap()
}

pub fn not_found_page() -> Response {
    html_page(
        StatusCode::NOT_FOUND,
        "Not found",
        "There is nothing at this address.",
        None,
    )
}

fn unavailable_page() -> Response {
    html_page(
        StatusCode::SERVICE_UNAVAILABLE,
        "Temporarily unavailable",
        "This review page cannot be reached right now. Try again in a moment.",
        Some("5"),
    )
}

fn timeout_page() -> Response {
    html_page(
        StatusCode::GATEWAY_TIMEOUT,
        "Took too long",
        "This review page did not answer in time. Try again in a moment.",
        None,
    )
}

fn too_large_page() -> Response {
    html_page(
        StatusCode::PAYLOAD_TOO_LARGE,
        "Too large",
        "That request is larger than a review page accepts.",
        None,
    )
}

#[derive(Clone)]
pub struct GatewayConfig {
    pub home: PathBuf,
    pub target_port_override: Option<Arc<dyn Fn() -> Option<u16> + Send + Sync>>,
    pub connect_window_ms: u64,
    pub upstream_timeout_ms: u64,
}

impl GatewayConfig {
    pub fn for_home(home: PathBuf) -> Self {
        Self {
            home,
            target_port_override: None,
            connect_window_ms: DEFAULT_CONNECT_WINDOW_MS,
            upstream_timeout_ms: DEFAULT_UPSTREAM_TIMEOUT_MS,
        }
    }

    fn resolve_port(&self) -> Option<u16> {
        if let Some(ref f) = self.target_port_override {
            f()
        } else {
            resolve_target_port(&self.home)
        }
    }
}

enum ForwardError {
    ConnectFailed,
    TimedOut,
    Other,
}

struct UpstreamResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn read_chunked_body<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader.read_line(&mut size_line).await.map_err(|_| ())?;
        if n == 0 {
            return Err(());
        }
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex, 16).map_err(|_| ())?;
        if chunk_len == 0 {
            // Drain trailing headers until empty line
            loop {
                let mut trailer = String::new();
                let m = reader.read_line(&mut trailer).await.map_err(|_| ())?;
                if m == 0 || trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
            break;
        }
        let mut buf = vec![0u8; chunk_len];
        reader.read_exact(&mut buf).await.map_err(|_| ())?;
        out.extend_from_slice(&buf);
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).await.map_err(|_| ())?;
    }
    Ok(out)
}

async fn forward_http1(
    port: u16,
    method: &str,
    path_and_query: &str,
    headers: &[(String, String)],
    body: &[u8],
    timeout_ms: u64,
) -> Result<UpstreamResponse, ForwardError> {
    let mut stream = match tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
    )
    .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            return match e.kind() {
                std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::ConnectionAborted => Err(ForwardError::ConnectFailed),
                _ => Err(ForwardError::Other),
            };
        }
        Err(_) => return Err(ForwardError::TimedOut),
    };

    let mut req_bytes = Vec::with_capacity(256 + body.len());
    req_bytes.extend_from_slice(format!("{method} {path_and_query} HTTP/1.1\r\n").as_bytes());
    let mut has_host = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("host") {
            has_host = true;
        }
        req_bytes.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    if !has_host {
        req_bytes.extend_from_slice(format!("Host: 127.0.0.1:{port}\r\n").as_bytes());
    }
    req_bytes.extend_from_slice(b"Connection: close\r\n");
    if !body.is_empty() || !matches!(method, "GET" | "HEAD") {
        req_bytes.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    }
    req_bytes.extend_from_slice(b"\r\n");
    req_bytes.extend_from_slice(body);

    let io_fut = async move {
        if let Err(e) = stream.write_all(&req_bytes).await {
            return match e.kind() {
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe => {
                    Err(ForwardError::ConnectFailed)
                }
                _ => Err(ForwardError::Other),
            };
        }

        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        match reader.read_line(&mut status_line).await {
            Ok(0) => return Err(ForwardError::ConnectFailed),
            Ok(_) => {}
            Err(e) => {
                return match e.kind() {
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::UnexpectedEof => {
                        Err(ForwardError::ConnectFailed)
                    }
                    _ => Err(ForwardError::Other),
                };
            }
        }

        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or(ForwardError::Other)?;

        let mut resp_headers = Vec::new();
        let mut is_chunked = false;
        let mut content_length: Option<usize> = None;

        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).await.map_err(|_| ForwardError::Other)?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((name, val)) = line.split_once(':') {
                let name = name.trim().to_owned();
                let val = val.trim().to_owned();
                if name.eq_ignore_ascii_case("transfer-encoding")
                    && val.to_ascii_lowercase().contains("chunked")
                {
                    is_chunked = true;
                }
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = val.parse::<usize>().ok();
                }
                resp_headers.push((name, val));
            }
        }

        let no_body = method == "HEAD" || status == 204 || status == 304;
        let resp_body = if no_body {
            Vec::new()
        } else if is_chunked {
            read_chunked_body(&mut reader)
                .await
                .map_err(|_| ForwardError::Other)?
        } else if let Some(len) = content_length {
            let mut buf = vec![0u8; len];
            reader
                .read_exact(&mut buf)
                .await
                .map_err(|_| ForwardError::Other)?;
            buf
        } else {
            let mut buf = Vec::new();
            reader
                .read_to_end(&mut buf)
                .await
                .map_err(|_| ForwardError::Other)?;
            buf
        };

        Ok(UpstreamResponse {
            status,
            headers: resp_headers,
            body: resp_body,
        })
    };

    match tokio::time::timeout(Duration::from_millis(timeout_ms), io_fut).await {
        Ok(res) => res,
        Err(_) => Err(ForwardError::TimedOut),
    }
}

pub fn build_gateway_router(cfg: GatewayConfig) -> Router {
    let cfg = Arc::new(cfg);
    Router::new().fallback(any(move |req: Request| {
        let cfg = cfg.clone();
        async move { handle_gateway_request(cfg, req).await }
    }))
}

async fn handle_gateway_request(cfg: Arc<GatewayConfig>, req: Request) -> Response {
    let method = req.method().clone();
    let pq = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");

    // Resolve dot segments through WHATWG-compatible URL parsing (matching JS `new URL(req.url)`),
    // and forward the exact normalized path+query that was checked.
    let Ok(parsed) = url::Url::parse(&format!("http://localhost{pq}")) else {
        return not_found_page();
    };
    let pathname = parsed.path();
    if !is_share_host_path(pathname) {
        return not_found_page();
    }
    if !is_allowed_method(pathname, &method) {
        return not_found_page();
    }

    let forward_target = match parsed.query() {
        Some(q) => format!("{pathname}?{q}"),
        None => pathname.to_owned(),
    };

    let mut fwd_headers: Vec<(String, String)> = Vec::new();
    let mut declared_content_len: Option<usize> = None;
    for (name, value) in req.headers() {
        let lower = name.as_str().to_ascii_lowercase();
        if lower == "content-length" {
            if let Ok(s) = value.to_str() {
                if let Ok(n) = s.trim().parse::<usize>() {
                    declared_content_len = Some(n);
                }
            }
        }
        if DROPPED_REQUEST_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if let Ok(val_str) = value.to_str() {
            if !val_str.contains(['\r', '\n', '\0']) {
                fwd_headers.push((name.as_str().to_owned(), val_str.to_owned()));
            }
        }
    }

    let body_bytes = if method != Method::GET && method != Method::HEAD {
        if declared_content_len.is_some_and(|n| n > MAX_FORWARDED_BODY_BYTES) {
            return too_large_page();
        }
        match to_bytes(req.into_body(), MAX_FORWARDED_BODY_BYTES).await {
            Ok(b) => b.to_vec(),
            Err(_) => return too_large_page(),
        }
    } else {
        Vec::new()
    };

    let deadline = tokio::time::Instant::now() + Duration::from_millis(cfg.connect_window_ms);
    loop {
        if let Some(port) = cfg.resolve_port() {
            match forward_http1(
                port,
                method.as_str(),
                &forward_target,
                &fwd_headers,
                &body_bytes,
                cfg.upstream_timeout_ms,
            )
            .await
            {
                Ok(up) => {
                    let status =
                        StatusCode::from_u16(up.status).unwrap_or(StatusCode::BAD_GATEWAY);
                    let mut builder = Response::builder().status(status);
                    for (name, val) in up.headers {
                        let lower = name.to_ascii_lowercase();
                        if DROPPED_RESPONSE_HEADERS.contains(&lower.as_str()) {
                            continue;
                        }
                        if let (Ok(hn), Ok(hv)) = (
                            HeaderName::from_bytes(name.as_bytes()),
                            HeaderValue::from_str(&val),
                        ) {
                            builder = builder.header(hn, hv);
                        }
                    }
                    let no_body = method == Method::HEAD || up.status == 204 || up.status == 304;
                    let body = if no_body {
                        Body::empty()
                    } else {
                        Body::from(up.body)
                    };
                    return builder.body(body).unwrap_or_else(|_| unavailable_page());
                }
                Err(ForwardError::TimedOut) => return timeout_page(),
                Err(ForwardError::Other) => return unavailable_page(),
                Err(ForwardError::ConnectFailed) => {
                    // PPM may be restarting or moving ports — re-read .server-port on next tick.
                }
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return unavailable_page();
        }
        tokio::time::sleep(Duration::from_millis(CONNECT_RETRY_MS).min(deadline - now)).await;
    }
}

fn publish_port(home: &Path, port: u16) -> std::io::Result<()> {
    let file = share_host_port_file(home);
    let tmp = home.join(format!(".share-host-port.tmp.{}", std::process::id()));
    fs::write(&tmp, port.to_string())?;
    fs::rename(&tmp, &file)?;
    Ok(())
}

/// Whether `parent` is still this process's parent on Linux (`/proc/self/stat`, avoiding cached
/// `getppid`) or alive on non-Linux Unix (`kill(parent, 0)`).
#[cfg(not(windows))]
pub fn parent_alive(parent: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Ok(stat) = fs::read_to_string("/proc/self/stat") {
            if let Some(rparen) = stat.rfind(')') {
                if let Some(ppid_str) = stat[rparen + 2..].split(' ').nth(1) {
                    if let Ok(cur_ppid) = ppid_str.parse::<u32>() {
                        return cur_ppid == parent;
                    }
                }
            }
        }
    }
    if let Some(pid_t) = crate::platform::ProcessId::from_u32(parent) {
        crate::platform::pid_exists(pid_t)
    } else {
        false
    }
}

#[cfg(not(windows))]
fn current_ppid() -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(stat) = fs::read_to_string("/proc/self/stat") {
            if let Some(rparen) = stat.rfind(')') {
                if let Some(ppid_str) = stat[rparen + 2..].split(' ').nth(1) {
                    if let Ok(cur_ppid) = ppid_str.parse::<u32>() {
                        return Some(cur_ppid);
                    }
                }
            }
        }
    }
    crate::platform::parent_pid().and_then(|p| u32::try_from(p).ok())
}

/// Main entry point for `<bin> __share_host__ <port>`.
pub async fn run_share_host_worker(
    home: PathBuf,
    port_res: Result<u16, String>,
) -> crate::storage::Result<()> {
    let preferred = match port_res {
        Ok(p) => p,
        Err(raw) => {
            write_log_line(&home, "FATAL", &format!("[share-host] Invalid port: {raw} — exiting"));
            std::process::exit(2);
        }
    };

    let listener = match TcpListener::bind(SocketAddr::V4(SocketAddrV4::new(
        Ipv4Addr::LOCALHOST,
        preferred,
    )))
    .await
    {
        Ok(l) => l,
        Err(err) if preferred != 0 => {
            write_log_line(
                &home,
                "WARN",
                &format!(
                    "[share-host] Port {preferred} is taken ({err}) — listening on a free one instead"
                ),
            );
            match TcpListener::bind(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)))
                .await
            {
                Ok(l) => l,
                Err(e2) => {
                    write_log_line(
                        &home,
                        "FATAL",
                        &format!("[share-host] Failed to listen: {e2} — exiting"),
                    );
                    std::process::exit(1);
                }
            }
        }
        Err(err) => {
            write_log_line(
                &home,
                "FATAL",
                &format!("[share-host] Failed to listen: {err} — exiting"),
            );
            std::process::exit(1);
        }
    };

    let bound_port = listener.local_addr()?.port();
    if let Err(e) = publish_port(&home, bound_port) {
        write_log_line(
            &home,
            "FATAL",
            &format!("[share-host] Failed to publish port: {e} — exiting"),
        );
        std::process::exit(1);
    }
    write_log_line(
        &home,
        "INFO",
        &format!("[share-host] Listening on 127.0.0.1:{bound_port}"),
    );

    #[cfg(not(windows))]
    if let Some(parent) = current_ppid() {
        let check_ms = std::env::var("PPM_SHARE_HOST_PARENT_CHECK_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_PARENT_CHECK_MS);
        let watch_home = home.clone();
        tokio::spawn(async move {
            let interval = Duration::from_millis(check_ms);
            loop {
                tokio::time::sleep(interval).await;
                if !parent_alive(parent) {
                    write_log_line(
                        &watch_home,
                        "INFO",
                        "[share-host] Supervisor is gone — exiting",
                    );
                    std::process::exit(0);
                }
            }
        });
    }

    let app = build_gateway_router(GatewayConfig::for_home(home));
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Bytes, http::HeaderMap, routing::get};

    #[test]
    fn share_host_path_allowlist_and_arg_parsing() {
        assert!(is_share_host_path("/s"));
        assert!(is_share_host_path("/s/"));
        assert!(is_share_host_path("/s/abc123/files/index.html"));
        assert!(is_share_host_path("/assets/share-abc123.js"));
        assert!(is_share_host_path("/assets/share-abc_123.js.br"));
        assert!(!is_share_host_path("/"));
        assert!(!is_share_host_path("/api/health"));
        assert!(!is_share_host_path("/share"));
        assert!(!is_share_host_path("/assets/index-abc.js"));
        assert!(!is_share_host_path("/assets/share-../secret.js"));

        assert_eq!(
            parse_share_host_args(&["ppm".into(), "__share_host__".into(), "4321".into()]),
            Some(Ok(4321))
        );
        assert_eq!(
            parse_share_host_args(&["ppm".into(), "__share_host__".into(), "0".into()]),
            Some(Ok(0))
        );
        assert!(matches!(
            parse_share_host_args(&["ppm".into(), "__share_host__".into(), "notaport".into()]),
            Some(Err(_))
        ));
        assert_eq!(parse_share_host_args(&["ppm".into(), "__edge__".into()]), None);
    }

    #[tokio::test]
    async fn gateway_filters_paths_strips_credentials_preserves_host_and_caps_body() {
        // Start a tiny upstream mock server echoing headers + raw body + compressed asset.
        let upstream_app = Router::new()
            .route(
                "/s/review",
                get(|headers: HeaderMap| async move {
                    let host = headers
                        .get("host")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let has_auth = headers.contains_key("authorization");
                    let has_cookie = headers.contains_key("cookie");
                    format!("host={host};auth={has_auth};cookie={has_cookie}")
                })
                .post(|body: Bytes| async move { format!("len={}", body.len()) }),
            )
            .route(
                "/assets/share-main.js",
                get(|| async {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-encoding", "br")
                        .header("content-type", "application/javascript")
                        .body(Body::from(vec![0xDE, 0xAD, 0xBE, 0xEF]))
                        .unwrap()
                }),
            )
            .route("/api/secret", get(|| async { "LEAK" }));

        let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_port = up_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(up_listener, upstream_app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let mut cfg = GatewayConfig::for_home(dir.path().to_path_buf());
        cfg.target_port_override = Some(Arc::new(move || Some(up_port)));
        cfg.connect_window_ms = 500;
        let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw_port = gw_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(gw_listener, build_gateway_router(cfg)).await;
        });

        // 1. Allowed /s/review preserves Host and strips Authorization & Cookie
        let r1 = forward_http1(
            gw_port,
            "GET",
            "/s/review",
            &[
                ("Host".into(), "share.example.test".into()),
                ("Authorization".into(), "Bearer secret".into()),
                ("Cookie".into(), "sid=abc".into()),
            ],
            &[],
            5_000,
        )
        .await
        .ok()
        .unwrap();
        assert_eq!(r1.status, 200);
        assert_eq!(
            String::from_utf8_lossy(&r1.body),
            "host=share.example.test;auth=false;cookie=false"
        );

        // 2. Dot traversal `/s/../api/secret` blocked with 404 (never reaches upstream!)
        let r2 = forward_http1(gw_port, "GET", "/s/../api/secret", &[], &[], 5_000)
            .await
            .ok()
            .unwrap();
        assert_eq!(r2.status, 404);
        assert!(!String::from_utf8_lossy(&r2.body).contains("LEAK"));

        // 3. Compressed asset preserves Content-Encoding: br and raw bytes untouched
        let r3 = forward_http1(gw_port, "GET", "/assets/share-main.js", &[], &[], 5_000)
            .await
            .ok()
            .unwrap();
        assert_eq!(r3.status, 200);
        assert_eq!(r3.body, vec![0xDE, 0xAD, 0xBE, 0xEF]);
        assert!(r3
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("content-encoding") && v == "br"));

        // 4. POST to /assets/share-main.js blocked with 404
        let r4 = forward_http1(gw_port, "POST", "/assets/share-main.js", &[], b"x", 5_000)
            .await
            .ok()
            .unwrap();
        assert_eq!(r4.status, 404);

        // 5. POST > 64 KiB to /s/review returns 413 Too large
        let big = vec![b'a'; MAX_FORWARDED_BODY_BYTES + 1];
        let r5 = forward_http1(gw_port, "POST", "/s/review", &[], &big, 5_000)
            .await
            .ok()
            .unwrap();
        assert_eq!(r5.status, 413);
        assert!(String::from_utf8_lossy(&r5.body).contains("Too large"));
    }
}
