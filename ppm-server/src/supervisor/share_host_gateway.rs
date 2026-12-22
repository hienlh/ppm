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
use bytes::Bytes;
use futures_util::Stream;
use regex::Regex;
use std::{
    fs, io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};

use super::{edge::resolve_target_port, write_log_line};

pub const MAX_FORWARDED_BODY_BYTES: usize = 64 * 1024;
const STREAM_CHUNK_BUF_BYTES: usize = 16 * 1024;
const STREAM_CHANNEL_CAPACITY: usize = 8;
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
    body: Body,
}

enum UpstreamBodyFraming {
    Chunked,
    ContentLength(u64),
    UntilEof,
}

struct ChannelStream {
    rx: mpsc::Receiver<Bytes>,
    terminal_err: Arc<Mutex<Option<io::Error>>>,
    aborted: Arc<AtomicBool>,
    done: bool,
}

impl Stream for ChannelStream {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        if self.aborted.load(Ordering::Acquire) {
            self.done = true;
            let err = self
                .terminal_err
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap_or_else(|| io::Error::from(io::ErrorKind::TimedOut));
            return Poll::Ready(Some(Err(err)));
        }
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(chunk))),
            Poll::Ready(None) => {
                self.done = true;
                let err = self
                    .terminal_err
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                match err {
                    Some(e) => Poll::Ready(Some(Err(e))),
                    None => Poll::Ready(None),
                }
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

fn record_stream_err(
    terminal_err: &Mutex<Option<io::Error>>,
    aborted: &AtomicBool,
    err: io::Error,
    abort_immediately: bool,
) {
    {
        let mut slot = terminal_err.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(err);
        }
    }
    if abort_immediately {
        aborted.store(true, Ordering::Release);
    }
}

async fn send_chunk(
    tx: &mpsc::Sender<Bytes>,
    deadline: tokio::time::Instant,
    terminal_err: &Mutex<Option<io::Error>>,
    aborted: &AtomicBool,
    data: &[u8],
) -> bool {
    match tokio::time::timeout_at(deadline, tx.send(Bytes::copy_from_slice(data))).await {
        Ok(Ok(())) => true,
        Ok(Err(_)) => false,
        Err(_) => {
            record_stream_err(
                terminal_err,
                aborted,
                io::Error::from(io::ErrorKind::TimedOut),
                true,
            );
            false
        }
    }
}

/// Stream the raw upstream response body incrementally with bounded channel backpressure,
/// preserving any Content-Encoding untouched and enforcing `deadline` on both reads and
/// backpressured channel sends so upstream sockets are always released on expiry.
async fn stream_upstream_body(
    mut reader: BufReader<TcpStream>,
    framing: UpstreamBodyFraming,
    deadline: tokio::time::Instant,
    tx: mpsc::Sender<Bytes>,
    terminal_err: Arc<Mutex<Option<io::Error>>>,
    aborted: Arc<AtomicBool>,
) {
    let mut buf = vec![0u8; STREAM_CHUNK_BUF_BYTES];
    match framing {
        UpstreamBodyFraming::Chunked => loop {
            let mut size_line = String::new();
            let line_res = tokio::select! {
                biased;
                _ = tx.closed() => return,
                res = tokio::time::timeout_at(deadline, reader.read_line(&mut size_line)) => res,
            };
            match line_res {
                Ok(Ok(0)) => {
                    record_stream_err(
                        &terminal_err,
                        &aborted,
                        io::Error::from(io::ErrorKind::UnexpectedEof),
                        false,
                    );
                    return;
                }
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    record_stream_err(&terminal_err, &aborted, e, false);
                    return;
                }
                Err(_) => {
                    record_stream_err(
                        &terminal_err,
                        &aborted,
                        io::Error::from(io::ErrorKind::TimedOut),
                        true,
                    );
                    return;
                }
            }
            let hex = size_line.split(';').next().unwrap_or("").trim();
            let Ok(mut remaining) = usize::from_str_radix(hex, 16) else {
                record_stream_err(
                    &terminal_err,
                    &aborted,
                    io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"),
                    false,
                );
                return;
            };
            if remaining == 0 {
                // Drain optional trailing headers until empty line.
                loop {
                    let mut trailer = String::new();
                    let tr_res = tokio::select! {
                        biased;
                        _ = tx.closed() => return,
                        res = tokio::time::timeout_at(deadline, reader.read_line(&mut trailer)) => res,
                    };
                    match tr_res {
                        Ok(Ok(0)) => break,
                        Ok(Ok(_)) if trailer == "\r\n" || trailer == "\n" => break,
                        Ok(Ok(_)) => {}
                        Ok(Err(_)) => break,
                        Err(_) => {
                            record_stream_err(
                                &terminal_err,
                                &aborted,
                                io::Error::from(io::ErrorKind::TimedOut),
                                true,
                            );
                            return;
                        }
                    }
                }
                return;
            }
            while remaining > 0 {
                let to_read = remaining.min(STREAM_CHUNK_BUF_BYTES);
                let read_res = tokio::select! {
                    biased;
                    _ = tx.closed() => return,
                    res = tokio::time::timeout_at(deadline, reader.read(&mut buf[..to_read])) => res,
                };
                match read_res {
                    Ok(Ok(0)) => {
                        record_stream_err(
                            &terminal_err,
                            &aborted,
                            io::Error::from(io::ErrorKind::UnexpectedEof),
                            false,
                        );
                        return;
                    }
                    Ok(Ok(n)) => {
                        if !send_chunk(&tx, deadline, &terminal_err, &aborted, &buf[..n]).await {
                            return;
                        }
                        remaining -= n;
                    }
                    Ok(Err(e)) => {
                        record_stream_err(&terminal_err, &aborted, e, false);
                        return;
                    }
                    Err(_) => {
                        record_stream_err(
                            &terminal_err,
                            &aborted,
                            io::Error::from(io::ErrorKind::TimedOut),
                            true,
                        );
                        return;
                    }
                }
            }
            // Consume chunk terminator CRLF (or bare LF).
            let mut term = [0u8; 1];
            let term_res = tokio::select! {
                biased;
                _ = tx.closed() => return,
                res = tokio::time::timeout_at(deadline, reader.read_exact(&mut term)) => res,
            };
            match term_res {
                Ok(Ok(_)) if term[0] == b'\r' => {
                    let mut lf = [0u8; 1];
                    let lf_res = tokio::select! {
                        biased;
                        _ = tx.closed() => return,
                        res = tokio::time::timeout_at(deadline, reader.read_exact(&mut lf)) => res,
                    };
                    match lf_res {
                        Ok(Ok(_)) if lf[0] == b'\n' => {}
                        Err(_) => {
                            record_stream_err(
                                &terminal_err,
                                &aborted,
                                io::Error::from(io::ErrorKind::TimedOut),
                                true,
                            );
                            return;
                        }
                        _ => {
                            record_stream_err(
                                &terminal_err,
                                &aborted,
                                io::Error::new(io::ErrorKind::InvalidData, "missing chunk LF"),
                                false,
                            );
                            return;
                        }
                    }
                }
                Ok(Ok(_)) if term[0] == b'\n' => {}
                Ok(Err(e)) => {
                    record_stream_err(&terminal_err, &aborted, e, false);
                    return;
                }
                Err(_) => {
                    record_stream_err(
                        &terminal_err,
                        &aborted,
                        io::Error::from(io::ErrorKind::TimedOut),
                        true,
                    );
                    return;
                }
                _ => {
                    record_stream_err(
                        &terminal_err,
                        &aborted,
                        io::Error::new(io::ErrorKind::InvalidData, "invalid chunk terminator"),
                        false,
                    );
                    return;
                }
            }
        },
        UpstreamBodyFraming::ContentLength(mut remaining) => {
            while remaining > 0 {
                let to_read = (remaining as usize).min(STREAM_CHUNK_BUF_BYTES);
                let read_res = tokio::select! {
                    biased;
                    _ = tx.closed() => return,
                    res = tokio::time::timeout_at(deadline, reader.read(&mut buf[..to_read])) => res,
                };
                match read_res {
                    Ok(Ok(0)) => {
                        record_stream_err(
                            &terminal_err,
                            &aborted,
                            io::Error::from(io::ErrorKind::UnexpectedEof),
                            false,
                        );
                        return;
                    }
                    Ok(Ok(n)) => {
                        if !send_chunk(&tx, deadline, &terminal_err, &aborted, &buf[..n]).await {
                            return;
                        }
                        remaining -= n as u64;
                    }
                    Ok(Err(e)) => {
                        record_stream_err(&terminal_err, &aborted, e, false);
                        return;
                    }
                    Err(_) => {
                        record_stream_err(
                            &terminal_err,
                            &aborted,
                            io::Error::from(io::ErrorKind::TimedOut),
                            true,
                        );
                        return;
                    }
                }
            }
        }
        UpstreamBodyFraming::UntilEof => loop {
            let read_res = tokio::select! {
                biased;
                _ = tx.closed() => return,
                res = tokio::time::timeout_at(deadline, reader.read(&mut buf)) => res,
            };
            match read_res {
                Ok(Ok(0)) => return,
                Ok(Ok(n)) => {
                    if !send_chunk(&tx, deadline, &terminal_err, &aborted, &buf[..n]).await {
                        return;
                    }
                }
                Ok(Err(e)) => {
                    record_stream_err(&terminal_err, &aborted, e, false);
                    return;
                }
                Err(_) => {
                    record_stream_err(
                        &terminal_err,
                        &aborted,
                        io::Error::from(io::ErrorKind::TimedOut),
                        true,
                    );
                    return;
                }
            }
        },
    }
}

async fn forward_http1(
    port: u16,
    method: &str,
    path_and_query: &str,
    headers: &[(String, String)],
    body: &[u8],
    timeout_ms: u64,
) -> Result<UpstreamResponse, ForwardError> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let mut stream = match tokio::time::timeout_at(
        deadline,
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

    // Read ONLY the status line and headers before returning so downstream receives headers and
    // body chunks as they arrive rather than buffering the full upstream response.
    let head_fut = async move {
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
        let mut content_length: Option<u64> = None;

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
                    content_length = val.parse::<u64>().ok();
                }
                resp_headers.push((name, val));
            }
        }

        if is_chunked {
            // RFC 7230 §3.3.3: Transfer-Encoding overrides Content-Length; never forward both.
            resp_headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
        }

        let no_body = method == "HEAD" || status == 204 || status == 304;
        let resp_body = if no_body || (!is_chunked && content_length == Some(0)) {
            Body::empty()
        } else {
            let framing = if is_chunked {
                UpstreamBodyFraming::Chunked
            } else if let Some(len) = content_length {
                UpstreamBodyFraming::ContentLength(len)
            } else {
                UpstreamBodyFraming::UntilEof
            };
            let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
            let terminal_err = Arc::new(Mutex::new(None));
            let aborted = Arc::new(AtomicBool::new(false));
            tokio::spawn(stream_upstream_body(
                reader,
                framing,
                deadline,
                tx,
                terminal_err.clone(),
                aborted.clone(),
            ));
            Body::from_stream(ChannelStream {
                rx,
                terminal_err,
                aborted,
                done: false,
            })
        };

        Ok(UpstreamResponse {
            status,
            headers: resp_headers,
            body: resp_body,
        })
    };

    match tokio::time::timeout_at(deadline, head_fut).await {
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
                    let body = if no_body { Body::empty() } else { up.body };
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
                        "[share-host] The PPM that started this is gone — exiting",
                    );
                    std::process::exit(0);
                }
            }
        });
    }

    let mut config = GatewayConfig::for_home(home);
    // A server that runs the share host itself listens on a fixed port and writes no `.server-port`.
    if let Some(port) = crate::network::share_host_serve::target_port_from_env() {
        config.target_port_override = Some(Arc::new(move || Some(port)));
    }
    let app = build_gateway_router(config);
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

        async fn collect_http1(
            port: u16,
            method: &str,
            path: &str,
            headers: &[(String, String)],
            body: &[u8],
        ) -> (u16, Vec<(String, String)>, Vec<u8>) {
            let r = forward_http1(port, method, path, headers, body, 5_000)
                .await
                .ok()
                .unwrap();
            let bytes = to_bytes(r.body, usize::MAX).await.unwrap().to_vec();
            (r.status, r.headers, bytes)
        }

        // 1. Allowed /s/review preserves Host and strips Authorization & Cookie
        let (st1, _h1, b1) = collect_http1(
            gw_port,
            "GET",
            "/s/review",
            &[
                ("Host".into(), "share.example.test".into()),
                ("Authorization".into(), "Bearer secret".into()),
                ("Cookie".into(), "sid=abc".into()),
            ],
            &[],
        )
        .await;
        assert_eq!(st1, 200);
        assert_eq!(
            String::from_utf8_lossy(&b1),
            "host=share.example.test;auth=false;cookie=false"
        );

        // 2. Dot traversal `/s/../api/secret` blocked with 404 (never reaches upstream!)
        let (st2, _h2, b2) = collect_http1(gw_port, "GET", "/s/../api/secret", &[], &[]).await;
        assert_eq!(st2, 404);
        assert!(!String::from_utf8_lossy(&b2).contains("LEAK"));

        // 3. Compressed asset preserves Content-Encoding: br and raw bytes untouched
        let (st3, h3, b3) = collect_http1(gw_port, "GET", "/assets/share-main.js", &[], &[]).await;
        assert_eq!(st3, 200);
        assert_eq!(b3, vec![0xDE, 0xAD, 0xBE, 0xEF]);
        assert!(h3
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("content-encoding") && v == "br"));

        // 4. POST to /assets/share-main.js blocked with 404
        let (st4, _h4, _b4) = collect_http1(gw_port, "POST", "/assets/share-main.js", &[], b"x").await;
        assert_eq!(st4, 404);

        // 5. POST > 64 KiB to /s/review returns 413 Too large
        let big = vec![b'a'; MAX_FORWARDED_BODY_BYTES + 1];
        let (st5, _h5, b5) = collect_http1(gw_port, "POST", "/s/review", &[], &big).await;
        assert_eq!(st5, 413);
        assert!(String::from_utf8_lossy(&b5).contains("Too large"));
    }

    #[tokio::test]
    async fn gateway_streams_chunked_content_length_eof_and_no_body_responses() {
        use tokio::sync::oneshot;

        async fn spawn_barrier_upstream(
            first_bytes: Vec<u8>,
            second_bytes: Vec<u8>,
            release_rx: oneshot::Receiver<()>,
        ) -> u16 {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                // Drain HTTP request headers until blank line.
                let mut req_buf = Vec::new();
                let mut byte = [0u8; 1];
                while !req_buf.ends_with(b"\r\n\r\n") {
                    if sock.read_exact(&mut byte).await.is_err() {
                        return;
                    }
                    req_buf.push(byte[0]);
                }
                let _ = sock.write_all(&first_bytes).await;
                let _ = sock.flush().await;
                let _ = release_rx.await;
                if !second_bytes.is_empty() {
                    let _ = sock.write_all(&second_bytes).await;
                    let _ = sock.flush().await;
                }
                let _ = sock.shutdown().await;
            });
            port
        }

        async fn spawn_gateway(up_port: u16) -> (u16, tempfile::TempDir) {
            let dir = tempfile::tempdir().unwrap();
            let mut cfg = GatewayConfig::for_home(dir.path().to_path_buf());
            cfg.target_port_override = Some(Arc::new(move || Some(up_port)));
            cfg.connect_window_ms = 500;
            let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let gw_port = gw_listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                let _ = axum::serve(gw_listener, build_gateway_router(cfg)).await;
            });
            (gw_port, dir)
        }

        // Helper: read from a raw downstream TCP connection until `needle` appears (within 2s).
        async fn read_until_contains(stream: &mut TcpStream, acc: &mut Vec<u8>, needle: &[u8]) {
            let mut tmp = [0u8; 1024];
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if acc.windows(needle.len()).any(|w| w == needle) {
                        return;
                    }
                    let n = stream.read(&mut tmp).await.unwrap();
                    assert!(n > 0, "EOF before seeing {:?}", String::from_utf8_lossy(needle));
                    acc.extend_from_slice(&tmp[..n]);
                }
            })
            .await
            .expect("timed out waiting for streamed first chunk before barrier release");
        }

        // 1. Chunked response + Content-Encoding: br — status + first chunk MUST arrive BEFORE barrier!
        {
            let (tx, rx) = oneshot::channel();
            let up_port = spawn_barrier_upstream(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\nContent-Encoding: br\r\n\r\n5\r\nfirst\r\n"
                    .to_vec(),
                b"6\r\nsecond\r\n0\r\n\r\n".to_vec(),
                rx,
            )
            .await;
            let (gw_port, _dir) = spawn_gateway(up_port).await;

            let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, gw_port)).await.unwrap();
            client
                .write_all(b"GET /s/stream-chunked HTTP/1.1\r\nHost: review.test\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();

            let mut acc = Vec::new();
            read_until_contains(&mut client, &mut acc, b"first").await;
            let before = String::from_utf8_lossy(&acc);
            assert!(before.starts_with("HTTP/1.1 200"), "got: {before}");
            assert!(before.to_ascii_lowercase().contains("content-encoding: br"), "got: {before}");
            assert!(!before.contains("second"), "second chunk arrived before release");

            tx.send(()).unwrap();
            let mut rest = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut rest))
                .await
                .expect("timed out waiting for second chunk")
                .unwrap();
            acc.extend_from_slice(&rest);
            let full = String::from_utf8_lossy(&acc);
            assert!(full.contains("second"), "missing second chunk: {full}");
            assert!(full.ends_with("0\r\n\r\n"), "missing clean chunked EOF: {full}");
        }

        // 2. Content-Length response — status + first bytes MUST arrive BEFORE barrier!
        {
            let (tx, rx) = oneshot::channel();
            let up_port = spawn_barrier_upstream(
                b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nContent-Type: text/plain\r\n\r\nfirst"
                    .to_vec(),
                b"second".to_vec(),
                rx,
            )
            .await;
            let (gw_port, _dir) = spawn_gateway(up_port).await;

            let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, gw_port)).await.unwrap();
            client
                .write_all(b"GET /s/stream-cl HTTP/1.1\r\nHost: review.test\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();

            let mut acc = Vec::new();
            read_until_contains(&mut client, &mut acc, b"first").await;
            let before = String::from_utf8_lossy(&acc);
            assert!(before.starts_with("HTTP/1.1 200"), "got: {before}");
            assert!(before.to_ascii_lowercase().contains("content-length: 11"), "got: {before}");
            assert!(!before.contains("second"));

            tx.send(()).unwrap();
            let mut rest = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut rest))
                .await
                .expect("timed out waiting for remaining Content-Length body")
                .unwrap();
            acc.extend_from_slice(&rest);
            let full = String::from_utf8_lossy(&acc);
            let body = full.split_once("\r\n\r\n").unwrap().1;
            assert_eq!(body, "firstsecond");
        }

        // 3. EOF-delimited response (no CL, no TE) — status + first bytes MUST arrive BEFORE barrier!
        {
            let (tx, rx) = oneshot::channel();
            let up_port = spawn_barrier_upstream(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nfirst".to_vec(),
                b"second".to_vec(),
                rx,
            )
            .await;
            let (gw_port, _dir) = spawn_gateway(up_port).await;

            let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, gw_port)).await.unwrap();
            client
                .write_all(b"GET /s/stream-eof HTTP/1.1\r\nHost: review.test\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();

            let mut acc = Vec::new();
            read_until_contains(&mut client, &mut acc, b"first").await;
            assert!(String::from_utf8_lossy(&acc).starts_with("HTTP/1.1 200"));

            tx.send(()).unwrap();
            let mut rest = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut rest))
                .await
                .expect("timed out waiting for EOF body")
                .unwrap();
            acc.extend_from_slice(&rest);
            assert!(String::from_utf8_lossy(&acc).contains("second"));
        }

        // 4. HEAD, 204, and 304 complete immediately with empty body even while upstream holds open.
        for (method, path, head_bytes, expect_status) in [
            (
                "HEAD",
                "/s/head",
                b"HTTP/1.1 200 OK\r\nContent-Length: 999\r\nContent-Encoding: br\r\n\r\n".as_slice(),
                200u16,
            ),
            (
                "GET",
                "/s/no-content",
                b"HTTP/1.1 204 No Content\r\nX-Test: ok\r\n\r\n".as_slice(),
                204u16,
            ),
            (
                "GET",
                "/s/not-modified",
                b"HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\n\r\n".as_slice(),
                304u16,
            ),
        ] {
            let (tx, rx) = oneshot::channel();
            let up_port = spawn_barrier_upstream(head_bytes.to_vec(), Vec::new(), rx).await;
            let (gw_port, _dir) = spawn_gateway(up_port).await;

            let resp = tokio::time::timeout(
                Duration::from_secs(2),
                forward_http1(gw_port, method, path, &[], &[], 5_000),
            )
            .await
            .expect("no-body response blocked waiting for upstream close")
            .ok()
            .unwrap();
            assert_eq!(resp.status, expect_status);
            let bytes = to_bytes(resp.body, usize::MAX).await.unwrap();
            assert!(bytes.is_empty(), "{method} {path} returned unexpected body");
            if method == "HEAD" {
                assert!(resp
                    .headers
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case("content-length") && v == "999"));
                assert!(resp
                    .headers
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case("content-encoding") && v == "br"));
            }
            let _ = tx.send(());
        }
    }

    #[tokio::test]
    async fn backpressure_deadline_releases_upstream_and_errors_on_resume() {
        use tokio::sync::oneshot;

        // 1. Chunked upstream with >8 chunks (20 chunks) while downstream keeps `resp.body` alive
        //    and unpolled: deadline must release the upstream socket BEFORE consumption resumes,
        //    and resuming consumption must observe a body error (never clean EOF).
        {
            let (closed_tx, closed_rx) = oneshot::channel::<()>();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let up_port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req = Vec::new();
                let mut b = [0u8; 1];
                while !req.ends_with(b"\r\n\r\n") {
                    if sock.read_exact(&mut b).await.is_err() {
                        return;
                    }
                    req.push(b[0]);
                }
                let mut payload = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\n\r\n"
                    .to_vec();
                for _ in 0..20 {
                    payload.extend_from_slice(b"8\r\n12345678\r\n");
                }
                payload.extend_from_slice(b"0\r\n\r\n");
                let _ = sock.write_all(&payload).await;
                let _ = sock.flush().await;
                // Wait for the gateway producer to close our socket on deadline expiry.
                let mut eof = [0u8; 1];
                let _ = sock.read(&mut eof).await;
                let _ = closed_tx.send(());
            });

            let resp = forward_http1(up_port, "GET", "/s/backpressure-chunked", &[], &[], 150)
                .await
                .ok()
                .unwrap();
            assert_eq!(resp.status, 200);

            // Keep `resp.body` alive and completely unpolled; upstream MUST still close on deadline.
            tokio::time::timeout(Duration::from_secs(2), closed_rx)
                .await
                .expect("upstream socket stayed open past deadline under channel backpressure")
                .unwrap();

            // Now resume consuming the body: must surface a body error, never clean EOF.
            let body_res = tokio::time::timeout(
                Duration::from_secs(2),
                to_bytes(resp.body, usize::MAX),
            )
            .await
            .expect("resumed body read hung");
            assert!(
                body_res.is_err(),
                "expected timeout body error on resumed unpolled body, got Ok({} bytes)",
                body_res.unwrap().len()
            );
        }

        // 2. Content-Length upstream with >8×16 KiB (20×16 KiB = 320 KiB) and unpolled body:
        //    same guarantee for non-chunked framing.
        {
            let (closed_tx, closed_rx) = oneshot::channel::<()>();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let up_port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req = Vec::new();
                let mut b = [0u8; 1];
                while !req.ends_with(b"\r\n\r\n") {
                    if sock.read_exact(&mut b).await.is_err() {
                        return;
                    }
                    req.push(b[0]);
                }
                let total = 20 * STREAM_CHUNK_BUF_BYTES;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nContent-Type: application/octet-stream\r\n\r\n"
                );
                if sock.write_all(head.as_bytes()).await.is_ok() {
                    let block = vec![b'x'; STREAM_CHUNK_BUF_BYTES];
                    for _ in 0..20 {
                        if sock.write_all(&block).await.is_err() {
                            break;
                        }
                    }
                    let _ = sock.flush().await;
                }
                let mut eof = [0u8; 1];
                let _ = sock.read(&mut eof).await;
                let _ = closed_tx.send(());
            });

            let resp = forward_http1(up_port, "GET", "/s/backpressure-cl", &[], &[], 150)
                .await
                .ok()
                .unwrap();
            assert_eq!(resp.status, 200);

            tokio::time::timeout(Duration::from_secs(2), closed_rx)
                .await
                .expect("Content-Length upstream socket stayed open past deadline under backpressure")
                .unwrap();

            let body_res = tokio::time::timeout(
                Duration::from_secs(2),
                to_bytes(resp.body, usize::MAX),
            )
            .await
            .expect("resumed Content-Length body read hung");
            assert!(
                body_res.is_err(),
                "expected timeout body error on resumed Content-Length body"
            );
        }
    }
}
