use crate::network::frame_ancestors::{let_origins_frame, FrameAncestors};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use flate2::read::{GzDecoder, ZlibDecoder};
use lol_html::{element, html_content::ContentType, HtmlRewriter, Settings};
use regex::Regex;
use std::{
    io::Read,
    net::{Ipv4Addr, SocketAddrV4},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

pub const PREVIEW_NAVIGATION_PATH: &str = "/__ppm_preview_navigation__.js";

const HOP_BY_HOP_REQUEST: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "expect",
    "host",
    "x-forwarded-host",
    "forwarded",
];

const HOP_BY_HOP_RESPONSE: &[&str] = &[
    "connection",
    "keep-alive",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
    "proxy-connection",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loopback {
    V6,
    V4,
}

impl Loopback {
    fn connect_addr(self, port: u16) -> String {
        match self {
            Loopback::V6 => format!("[::1]:{port}"),
            Loopback::V4 => format!("127.0.0.1:{port}"),
        }
    }
}

async fn can_connect(host: Loopback, port: u16) -> bool {
    let addr = host.connect_addr(port);
    matches!(
        tokio::time::timeout(Duration::from_secs(1), TcpStream::connect(addr)).await,
        Ok(Ok(_))
    )
}

pub async fn listening_loopback(port: u16) -> Option<Loopback> {
    for host in [Loopback::V6, Loopback::V4] {
        if can_connect(host, port).await {
            return Some(host);
        }
    }
    None
}

fn preview_navigation_script(origins: &[String]) -> String {
    let encoded = serde_json::to_string(origins).unwrap_or_else(|_| "[]".into());
    format!(
        r#"(() => {{
    if (parent === window) return;
    const origins = {encoded};
    const report = () => {{
      for (const origin of origins) parent.postMessage({{ ppm: "web-preview-navigation", url: location.href }}, origin);
    }};
    for (const name of ["pushState", "replaceState"]) {{
      const original = history[name];
      history[name] = function(...args) {{ const result = original.apply(this, args); report(); return result; }};
    }}
    addEventListener("popstate", report);
    addEventListener("hashchange", report);
    addEventListener("pageshow", report);
    report();
  }})();"#
    )
}

fn rewrite_location(location: &str, target_port: u16) -> String {
    let lower = location.to_ascii_lowercase();
    let rest = if lower.starts_with("http://") {
        &location["http://".len()..]
    } else if lower.starts_with("https://") {
        &location["https://".len()..]
    } else {
        return location.to_owned();
    };
    let rest_lower = rest.to_ascii_lowercase();
    let prefixes = [
        format!("localhost:{target_port}"),
        format!("127.0.0.1:{target_port}"),
        format!("[::1]:{target_port}"),
    ];
    for prefix in &prefixes {
        if rest_lower.starts_with(prefix) {
            let after = &rest[prefix.len()..];
            if after.is_empty()
                || after.starts_with('/')
                || after.starts_with('?')
                || after.starts_with('#')
            {
                return if after.starts_with('/') {
                    after.to_owned()
                } else {
                    format!("/{after}")
                };
            }
        }
    }
    location.to_owned()
}

fn upstream_request_headers(
    incoming: &HeaderMap,
    target_port: u16,
    public_host: Option<&str>,
) -> Vec<(String, String)> {
    let local = format!("http://localhost:{target_port}");
    let mut out = Vec::new();
    for (name, value) in incoming {
        let lower = name.as_str().to_ascii_lowercase();
        if HOP_BY_HOP_REQUEST.contains(&lower.as_str()) || lower.starts_with("sec-websocket-") {
            continue;
        }
        let Ok(val) = value.to_str() else { continue };
        if let Some(ph) = public_host {
            let own_https = format!("https://{ph}");
            let own_http = format!("http://{ph}");
            if lower == "origin" && (val == own_https || val == own_http) {
                out.push(("origin".into(), local.clone()));
                continue;
            }
            if lower == "referer" {
                let matched = [own_https.as_str(), own_http.as_str()]
                    .into_iter()
                    .find(|o| val == *o || val.starts_with(&format!("{o}/")));
                if let Some(prefix) = matched {
                    out.push(("referer".into(), format!("{local}{}", &val[prefix.len()..])));
                    continue;
                }
            }
        }
        out.push((lower, val.to_owned()));
    }
    out.push(("host".into(), format!("localhost:{target_port}")));
    out.push(("connection".into(), "close".into()));
    out
}

fn unreachable_page(target_port: u16) -> Response {
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">\n\
         <title>localhost:{target_port} is not answering</title>\n\
         <body style=\"font:14px/1.5 system-ui,sans-serif;padding:24px;color:#444\">\n\
         <h1 style=\"font-size:16px;margin:0 0 8px\">Nothing answers on localhost:{target_port}</h1>\n\
         <p style=\"margin:0\">PPM could not reach a server on that port on the host. Start it, then reload this page.</p>"
    );
    (
        StatusCode::BAD_GATEWAY,
        [
            ("content-type", "text/html; charset=utf-8"),
            ("cache-control", "no-store"),
        ],
        body,
    )
        .into_response()
}

fn inject_preview_navigation(body: &[u8], public_origin: &str) -> Vec<u8> {
    let script = format!("<script src=\"{public_origin}{PREVIEW_NAVIGATION_PATH}\"></script>");
    let inserted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let i_head = inserted.clone();
    let s_head = script.clone();
    let i_body = inserted.clone();
    let s_body = script.clone();
    let i_end = inserted.clone();
    let s_end = script;

    let mut out = Vec::with_capacity(body.len() + 128);
    let mut rewriter = HtmlRewriter::new(
        Settings::default()
            .append_element_content_handler(element!("head", move |el| {
                if !i_head.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    el.prepend(&s_head, ContentType::Html);
                }
                Ok(())
            }))
            .append_element_content_handler(element!("body, script", move |el| {
                if !i_body.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    el.before(&s_body, ContentType::Html);
                }
                Ok(())
            }))
            .append_document_content_handler(lol_html::end!(move |end| {
                if !i_end.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    end.append(&s_end, ContentType::Html);
                }
                Ok(())
            })),
        |chunk: &[u8]| out.extend_from_slice(chunk),
    );
    if rewriter.write(body).is_ok() && rewriter.end().is_ok() {
        out
    } else {
        body.to_vec()
    }
}

#[derive(Default)]
struct HopMeta {
    public_host: Option<String>,
    public_origin: String,
    upstream_host: Option<Loopback>,
}

#[derive(Clone)]
struct HopState {
    target_port: u16,
    meta: Arc<Mutex<HopMeta>>,
    framers: FrameAncestors,
}

async fn resolve_upstream(state: &HopState, refresh: bool) -> Option<Loopback> {
    if !refresh {
        if let Some(h) = state.meta.lock().unwrap().upstream_host {
            return Some(h);
        }
    }
    let found = listening_loopback(state.target_port).await;
    state.meta.lock().unwrap().upstream_host = found;
    found
}

async fn read_chunked<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            break;
        }
        let hex = line.trim().split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad chunk"))?;
        if size == 0 {
            // Drain trailer lines until blank line
            loop {
                line.clear();
                if reader.read_line(&mut line).await? == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
            }
            break;
        }
        let mut buf = vec![0u8; size];
        reader.read_exact(&mut buf).await?;
        out.extend_from_slice(&buf);
        let mut crlf = [0u8; 2];
        let _ = reader.read_exact(&mut crlf).await;
    }
    Ok(out)
}

async fn forward_http_once(
    host: Loopback,
    target_port: u16,
    method: &Method,
    path_and_query: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<(u16, HeaderMap, Vec<u8>), std::io::Error> {
    let mut stream = TcpStream::connect(host.connect_addr(target_port)).await?;
    let mut req = format!("{method} {path_and_query} HTTP/1.1\r\n");
    let mut has_cl = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-length") {
            has_cl = true;
        }
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() && !has_cl {
        req.push_str(&format!("content-length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await?;

    let mut reader = BufReader::new(stream);
    let (status, resp_headers) = loop {
        let mut status_line = String::new();
        if reader.read_line(&mut status_line).await? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "empty upstream response",
            ));
        }
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "bad status line")
            })?;
        let mut map = HeaderMap::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await? == 0 {
                break;
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.trim_end_matches(['\r', '\n']).split_once(':') {
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.trim().as_bytes()),
                    HeaderValue::from_str(v.trim()),
                ) {
                    map.append(name, val);
                }
            }
        }
        if !(100..200).contains(&code) {
            break (code, map);
        }
    };

    let null_body = matches!(status, 101 | 204 | 205 | 304) || *method == Method::HEAD;
    let resp_body = if null_body {
        Vec::new()
    } else if resp_headers
        .get("transfer-encoding")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        read_chunked(&mut reader).await?
    } else if let Some(len) = resp_headers
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).await?;
        buf
    } else {
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).await?;
        buf
    };

    Ok((status, resp_headers, resp_body))
}

async fn handle_hop(State(state): State<HopState>, req: Request) -> Response {
    let (public_host, public_origin) = {
        let m = state.meta.lock().unwrap();
        (m.public_host.clone(), m.public_origin.clone())
    };
    let req_host = req
        .headers()
        .get("host")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase());
    if public_host.is_none() || req_host != public_host {
        return (
            StatusCode::MISDIRECTED_REQUEST,
            "This forward does not answer for that host",
        )
            .into_response();
    }

    let framers = state.framers.origins();
    if req.method() == Method::GET && req.uri().path() == PREVIEW_NAVIGATION_PATH {
        return (
            StatusCode::OK,
            [
                ("content-type", "text/javascript"),
                ("cache-control", "no-store"),
            ],
            preview_navigation_script(&framers),
        )
            .into_response();
    }

    let method = req.method().clone();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_owned())
        .unwrap_or_else(|| "/".into());
    let sec_fetch_dest = req
        .headers()
        .get("sec-fetch-dest")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_owned());
    let accept_html = req
        .headers()
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("text/html"));
    let document_request = !framers.is_empty()
        && method == Method::GET
        && (sec_fetch_dest.as_deref() == Some("iframe")
            || sec_fetch_dest.as_deref() == Some("document")
            || accept_html);
    let raw_host = req
        .headers()
        .get("host")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_owned());
    let up_headers = upstream_request_headers(req.headers(), state.target_port, raw_host.as_deref());
    let body_bytes = if method == Method::GET || method == Method::HEAD {
        Vec::new()
    } else {
        axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024)
            .await
            .map(|b| b.to_vec())
            .unwrap_or_default()
    };

    for refresh in [false, true] {
        let Some(host) = resolve_upstream(&state, refresh).await else {
            break;
        };
        match forward_http_once(
            host,
            state.target_port,
            &method,
            &path_and_query,
            &up_headers,
            &body_bytes,
        )
        .await
        {
            Ok((code, mut headers, mut body)) => {
                for name in HOP_BY_HOP_RESPONSE {
                    headers.remove(*name);
                }
                if let Some(loc) = headers.get("location").and_then(|v| v.to_str().ok()) {
                    let rewritten = rewrite_location(loc, state.target_port);
                    if let Ok(val) = HeaderValue::from_str(&rewritten) {
                        headers.insert(HeaderName::from_static("location"), val);
                    }
                }
                let_origins_frame(&mut headers, &framers);

                if document_request {
                    if let Some(enc) = headers
                        .get("content-encoding")
                        .and_then(|v| v.to_str().ok())
                        .map(|s| s.trim().to_ascii_lowercase())
                    {
                        let decoded = match enc.as_str() {
                            "gzip" => {
                                let mut d = GzDecoder::new(body.as_slice());
                                let mut buf = Vec::new();
                                d.read_to_end(&mut buf).ok().map(|_| buf)
                            }
                            "deflate" => {
                                let mut d = ZlibDecoder::new(body.as_slice());
                                let mut buf = Vec::new();
                                d.read_to_end(&mut buf).ok().map(|_| buf)
                            }
                            _ => None,
                        };
                        if let Some(buf) = decoded {
                            body = buf;
                            headers.remove("content-encoding");
                            headers.remove("content-length");
                        }
                    }
                }

                let null_body = matches!(code, 101 | 204 | 205 | 304) || method == Method::HEAD;
                if document_request
                    && !null_body
                    && code == 200
                    && headers.get("content-disposition").is_none()
                    && headers
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"))
                {
                    for h in ["content-length", "etag", "last-modified", "content-md5"] {
                        headers.remove(h);
                    }
                    headers.insert(
                        HeaderName::from_static("cache-control"),
                        HeaderValue::from_static("no-store"),
                    );
                    body = inject_preview_navigation(&body, &public_origin);
                }

                let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
                let mut builder = Response::builder().status(status);
                if let Some(h) = builder.headers_mut() {
                    *h = headers;
                }
                return builder
                    .body(if null_body {
                        Body::empty()
                    } else {
                        Body::from(body)
                    })
                    .unwrap_or_else(|_| unreachable_page(state.target_port));
            }
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => continue,
            Err(_) => return unreachable_page(state.target_port),
        }
    }
    unreachable_page(state.target_port)
}

pub struct ForwardHop {
    port: u16,
    meta: Arc<Mutex<HopMeta>>,
    stop_tx: Mutex<Option<oneshot::Sender<()>>>,
}

impl ForwardHop {
    pub async fn start(target_port: u16, framers: FrameAncestors) -> Result<Self, String> {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|e| format!("Failed to bind forward hop: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| e.to_string())?
            .port();
        let meta = Arc::new(Mutex::new(HopMeta::default()));
        let state = HopState {
            target_port,
            meta: meta.clone(),
            framers,
        };
        let app = Router::new().fallback(handle_hop).with_state(state);
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stop_rx.await;
                })
                .await;
        });
        Ok(Self {
            port,
            meta,
            stop_tx: Mutex::new(Some(stop_tx)),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn set_public_url(&self, raw_url: &str) {
        if let Ok(parsed) = url::Url::parse(raw_url) {
            let mut m = self.meta.lock().unwrap();
            let host = match (parsed.host_str(), parsed.port()) {
                (Some(h), Some(p)) => Some(format!("{h}:{p}").to_ascii_lowercase()),
                (Some(h), None) => Some(h.to_ascii_lowercase()),
                _ => None,
            };
            m.public_host = host;
            m.public_origin = parsed.origin().ascii_serialization();
        }
    }

    pub fn stop(&self) {
        if let Some(tx) = self.stop_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for ForwardHop {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn tunnel_url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"https://[a-z0-9-]+\.trycloudflare\.com").unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_local_locations() {
        assert_eq!(rewrite_location("http://localhost:3000/a?x=1", 3000), "/a?x=1");
        assert_eq!(rewrite_location("http://127.0.0.1:3000", 3000), "/");
        assert_eq!(rewrite_location("http://[::1]:3000#top", 3000), "/#top");
        assert_eq!(
            rewrite_location("https://other.example/x", 3000),
            "https://other.example/x"
        );
    }

    #[test]
    fn injects_preview_navigation_into_head() {
        let html = b"<html><head><title>Hi</title></head><body>ok</body></html>";
        let out = String::from_utf8(inject_preview_navigation(html, "https://a.trycloudflare.com"))
            .unwrap();
        assert!(out.contains(
            "<head><script src=\"https://a.trycloudflare.com/__ppm_preview_navigation__.js\"></script><title>"
        ));
    }
}
