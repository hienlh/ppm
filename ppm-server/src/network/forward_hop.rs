use crate::network::frame_ancestors::{let_origins_frame, FrameAncestors};
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use flate2::write::{GzDecoder, ZlibDecoder};
use lol_html::{element, html_content::ContentType, HtmlRewriter, Settings};
use regex::Regex;
use std::{
    io::Write,
    net::{Ipv4Addr, SocketAddrV4},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::watch,
};

pub const PREVIEW_NAVIGATION_PATH: &str = "/__ppm_preview_navigation__.js";
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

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

fn rewrite_origin_referer(
    lower: &str,
    val: &str,
    target_port: u16,
    public_host: Option<&str>,
) -> String {
    let Some(ph) = public_host else {
        return val.to_owned();
    };
    let local = format!("http://localhost:{target_port}");
    let own_https = format!("https://{ph}");
    let own_http = format!("http://{ph}");
    if lower == "origin" && (val == own_https || val == own_http) {
        return local;
    }
    if lower == "referer" {
        let matched = [own_https.as_str(), own_http.as_str()]
            .into_iter()
            .find(|o| val == *o || val.starts_with(&format!("{o}/")));
        if let Some(prefix) = matched {
            return format!("{local}{}", &val[prefix.len()..]);
        }
    }
    val.to_owned()
}

fn unreachable_body(target_port: u16) -> String {
    format!(
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">\n\
         <title>localhost:{target_port} is not answering</title>\n\
         <body style=\"font:14px/1.5 system-ui,sans-serif;padding:24px;color:#444\">\n\
         <h1 style=\"font-size:16px;margin:0 0 8px\">Nothing answers on localhost:{target_port}</h1>\n\
         <p style=\"margin:0\">PPM could not reach a server on that port on the host. Start it, then reload this page.</p>"
    )
}

fn make_preview_rewriter<F: FnMut(&[u8])>(
    public_origin: &str,
    sink: F,
) -> HtmlRewriter<'static, F> {
    let script = format!("<script src=\"{public_origin}{PREVIEW_NAVIGATION_PATH}\"></script>");
    let inserted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let i_head = inserted.clone();
    let s_head = script.clone();
    let i_body = inserted.clone();
    let s_body = script.clone();
    let i_end = inserted.clone();
    let s_end = script;

    HtmlRewriter::new(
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
        sink,
    )
}

#[cfg(test)]
fn inject_preview_navigation(body: &[u8], public_origin: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 128);
    let mut rewriter = make_preview_rewriter(public_origin, |chunk: &[u8]| {
        out.extend_from_slice(chunk);
    });
    if rewriter.write(body).is_ok() && rewriter.end().is_ok() {
        out
    } else {
        body.to_vec()
    }
}

async fn write_http_chunk<W: AsyncWrite + Unpin>(writer: &mut W, data: &[u8]) -> std::io::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    let header = format!("{:x}\r\n", data.len());
    writer.write_all(header.as_bytes()).await?;
    writer.write_all(data).await?;
    writer.write_all(b"\r\n").await?;
    writer.flush().await
}

/// Feeds decoded HTML bytes through streaming `HtmlRewriter` on a blocking worker and writes chunked HTTP/1.1 output.
/// Only emits the terminal `0\r\n\r\n` chunk if the upstream pump, optional decoder child, feeder, and rewriter all finish cleanly.
/// Aborts upstream immediately if the downstream client disconnects.
async fn stream_html_instrumented<R: AsyncRead + Unpin + Send + 'static>(
    mut reader: R,
    client: &mut TcpStream,
    public_origin: &str,
    encoding: Option<&str>,
    pump: tokio::task::JoinHandle<std::io::Result<()>>,
    mut extra_child: Option<tokio::process::Child>,
) -> std::io::Result<()> {
    let (in_tx, mut in_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
    let origin = public_origin.to_owned();
    let enc = encoding.map(str::to_owned);
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_cancelled = cancelled.clone();

    let feeder = tokio::spawn(async move {
        let mut buf = [0u8; 32768];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => return Ok::<(), std::io::Error>(()),
                Ok(n) => {
                    if in_tx.send(buf[..n].to_vec()).await.is_err() {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::BrokenPipe,
                            "html worker closed",
                        ));
                    }
                }
                Err(e) => return Err(e),
            }
        }
    });

    let worker = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let cb_cancelled = worker_cancelled.clone();
        let mut rewriter = make_preview_rewriter(&origin, move |chunk: &[u8]| {
            if !chunk.is_empty() && !cb_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                if out_tx.blocking_send(chunk.to_vec()).is_err() {
                    cb_cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
        });

        enum Decoder {
            Plain,
            Gzip(GzDecoder<Vec<u8>>),
            Deflate(ZlibDecoder<Vec<u8>>),
        }

        let mut decoder = match enc.as_deref() {
            Some("gzip") => Decoder::Gzip(GzDecoder::new(Vec::new())),
            Some("deflate") => Decoder::Deflate(ZlibDecoder::new(Vec::new())),
            _ => Decoder::Plain,
        };

        while let Some(raw) = in_rx.blocking_recv() {
            if worker_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "downstream disconnected",
                ));
            }
            let decoded: Vec<u8> = match &mut decoder {
                Decoder::Plain => raw,
                Decoder::Gzip(d) => {
                    d.write_all(&raw)?;
                    std::mem::take(d.get_mut())
                }
                Decoder::Deflate(d) => {
                    d.write_all(&raw)?;
                    std::mem::take(d.get_mut())
                }
            };
            if !decoded.is_empty() {
                rewriter.write(&decoded).map_err(|e| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())
                })?;
            }
        }

        if worker_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "downstream disconnected",
            ));
        }

        let tail: Vec<u8> = match decoder {
            Decoder::Plain => Vec::new(),
            Decoder::Gzip(d) => d.finish()?,
            Decoder::Deflate(d) => d.finish()?,
        };
        if !tail.is_empty() {
            rewriter.write(&tail).map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())
            })?;
        }
        rewriter
            .end()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
        Ok(())
    });

    let mut client_gone = false;

    loop {
        tokio::select! {
            maybe_chunk = out_rx.recv() => {
                match maybe_chunk {
                    Some(chunk) => {
                        if write_http_chunk(client, &chunk).await.is_err() {
                            client_gone = true;
                            break;
                        }
                    }
                    None => break,
                }
            }
            // Wait for socket error/HUP only (never treat a client half-close SHUT_WR as abandonment).
            ready = client.ready(tokio::io::Interest::ERROR) => {
                if matches!(ready, Ok(r) if r.is_error()) || ready.is_err() {
                    client_gone = true;
                    break;
                }
            }
        }
    }

    if client_gone {
        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        drop(out_rx);
        pump.abort();
        feeder.abort();
        if let Some(mut child) = extra_child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "downstream disconnected",
        ));
    }

    let feeder_res = feeder
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let worker_res = worker
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let pump_res = pump
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let child_ok = if let Some(mut child) = extra_child.take() {
        child
            .wait()
            .await
            .map(|st| st.success())
            .unwrap_or(false)
    } else {
        true
    };

    // Propagate any upstream/framing/decode error BEFORE emitting the terminal chunk so downstream never sees clean completion.
    feeder_res?;
    worker_res?;
    pump_res?;
    if !child_ok {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "brotli decode failed",
        ));
    }

    client.write_all(b"0\r\n\r\n").await?;
    client.flush().await
}

/// Copies a decoded HTTP body (chunked, content-length, or close-delimited) into `writer`.
/// Returns an error on truncated chunked or content-length framing.
async fn pump_upstream_body<R: tokio::io::AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    upstream: &mut R,
    writer: &mut W,
    chunked: bool,
    content_length: Option<u64>,
) -> std::io::Result<()> {
    if chunked {
        loop {
            let mut line = String::new();
            if upstream.read_line(&mut line).await? == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated chunked stream",
                ));
            }
            let hex = line.trim().split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(hex, 16).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "bad chunk")
            })?;
            if size == 0 {
                loop {
                    line.clear();
                    let n = upstream.read_line(&mut line).await?;
                    if n == 0 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "missing chunked terminator",
                        ));
                    }
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                }
                break;
            }
            let mut remaining = size;
            let mut buf = [0u8; 32768];
            while remaining > 0 {
                let want = remaining.min(buf.len());
                let n = upstream.read(&mut buf[..want]).await?;
                if n == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "truncated upstream chunk",
                    ));
                }
                writer.write_all(&buf[..n]).await?;
                remaining -= n;
            }
            let mut crlf = [0u8; 2];
            upstream.read_exact(&mut crlf).await?;
        }
    } else if let Some(mut remaining) = content_length {
        let mut buf = [0u8; 32768];
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            let n = upstream.read(&mut buf[..want]).await?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated content-length body",
                ));
            }
            writer.write_all(&buf[..n]).await?;
            remaining -= n as u64;
        }
    } else {
        let mut buf = [0u8; 32768];
        loop {
            let n = upstream.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n]).await?;
        }
    }
    writer.flush().await
}

fn brotli_available() -> bool {
    static AVAIL: OnceLock<bool> = OnceLock::new();
    *AVAIL.get_or_init(|| {
        std::env::var_os("PATH").is_some_and(|p| {
            std::env::split_paths(&p).any(|dir| dir.join("brotli").is_file())
        })
    })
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

async fn connect_upstream(state: &HopState) -> Option<TcpStream> {
    for refresh in [false, true] {
        let host = if !refresh {
            let cached = state.meta.lock().unwrap().upstream_host;
            match cached {
                Some(h) => h,
                None => {
                    let found = listening_loopback(state.target_port).await?;
                    state.meta.lock().unwrap().upstream_host = Some(found);
                    found
                }
            }
        } else {
            let found = listening_loopback(state.target_port).await?;
            state.meta.lock().unwrap().upstream_host = Some(found);
            found
        };
        match TcpStream::connect(host.connect_addr(state.target_port)).await {
            Ok(stream) => return Some(stream),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => continue,
            Err(_) => return None,
        }
    }
    None
}

async fn write_simple_response(
    client: &mut TcpStream,
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!(
        "content-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    ));
    let _ = client.write_all(head.as_bytes()).await;
    if !body.is_empty() {
        let _ = client.write_all(body).await;
    }
    let _ = client.flush().await;
}

async fn read_http_head<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Option<(String, Vec<(String, String)>)>> {
    let mut first_line = String::new();
    let n = reader.read_line(&mut first_line).await?;
    if n == 0 {
        return Ok(None);
    }
    let first = first_line.trim_end_matches(['\r', '\n']).to_owned();
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        let m = reader.read_line(&mut line).await?;
        if m == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.trim_end_matches(['\r', '\n']).split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
        if headers.len() > 256 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "too many headers",
            ));
        }
    }
    Ok(Some((first, headers)))
}

async fn stream_chunked_request_to_upstream<R: tokio::io::AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    client: &mut R,
    upstream: &mut W,
) -> std::io::Result<()> {
    loop {
        let mut size_line = String::new();
        if client.read_line(&mut size_line).await? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "truncated chunked request",
            ));
        }
        let hex = size_line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(hex, 16)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad chunk size"))?;
        upstream.write_all(size_line.as_bytes()).await?;
        if size == 0 {
            // Forward any trailing headers and final blank line
            loop {
                let mut trailer = String::new();
                if client.read_line(&mut trailer).await? == 0 {
                    break;
                }
                upstream.write_all(trailer.as_bytes()).await?;
                if trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
            break;
        }
        let mut remaining = size;
        let mut buf = [0u8; 65536];
        while remaining > 0 {
            let want = remaining.min(buf.len());
            client.read_exact(&mut buf[..want]).await?;
            upstream.write_all(&buf[..want]).await?;
            remaining -= want;
        }
        let mut crlf = [0u8; 2];
        client.read_exact(&mut crlf).await?;
        upstream.write_all(&crlf).await?;
    }
    upstream.flush().await
}

async fn copy_exact_stream<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut R,
    writer: &mut W,
    mut remaining: u64,
    flush_each: bool,
) -> std::io::Result<()> {
    let mut buf = [0u8; 65536];
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        let n = reader.read(&mut buf[..want]).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "truncated body",
            ));
        }
        writer.write_all(&buf[..n]).await?;
        if flush_each {
            writer.flush().await?;
        }
        remaining -= n as u64;
    }
    writer.flush().await
}

async fn stream_chunked_response_to_client<R: tokio::io::AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    upstream: &mut R,
    client: &mut W,
) -> std::io::Result<()> {
    loop {
        let mut line = String::new();
        if upstream.read_line(&mut line).await? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "truncated chunked response",
            ));
        }
        let hex = line.trim().split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad chunk"))?;
        if size == 0 {
            loop {
                line.clear();
                if upstream.read_line(&mut line).await? == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
            }
            client.write_all(b"0\r\n\r\n").await?;
            client.flush().await?;
            break;
        }
        let mut remaining = size;
        let mut buf = [0u8; 16384];
        while remaining > 0 {
            let want = remaining.min(buf.len());
            let n = upstream.read(&mut buf[..want]).await?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated upstream chunk",
                ));
            }
            let header = format!("{:x}\r\n", n);
            client.write_all(header.as_bytes()).await?;
            client.write_all(&buf[..n]).await?;
            client.write_all(b"\r\n").await?;
            client.flush().await?;
            remaining -= n;
        }
        let mut crlf = [0u8; 2];
        let _ = upstream.read_exact(&mut crlf).await;
    }
    Ok(())
}

async fn handle_websocket(
    state: HopState,
    client_reader: BufReader<TcpStream>,
    target: &str,
    req_headers: &[(String, String)],
    raw_host: Option<&str>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let Some(mut upstream) = connect_upstream(&state).await else {
        let mut client = client_reader.into_inner();
        write_simple_response(
            &mut client,
            502,
            "Bad Gateway",
            &[("content-type", "text/plain")],
            b"The dev server refused the WebSocket",
        )
        .await;
        return;
    };

    let mut req = format!("GET {target} HTTP/1.1\r\n");
    req.push_str(&format!("host: localhost:{}\r\n", state.target_port));
    req.push_str("connection: Upgrade\r\n");
    req.push_str("upgrade: websocket\r\n");
    for (k, v) in req_headers {
        let lower = k.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "connection"
                | "upgrade"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "proxy-connection"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "expect"
                | "x-forwarded-host"
                | "forwarded"
        ) {
            continue;
        }
        let val = rewrite_origin_referer(&lower, v, state.target_port, raw_host);
        req.push_str(&format!("{k}: {val}\r\n"));
    }
    req.push_str("\r\n");

    let handshake = tokio::time::timeout(WS_CONNECT_TIMEOUT, async {
        upstream.write_all(req.as_bytes()).await?;
        upstream.flush().await?;
        let mut up_reader = BufReader::new(upstream);
        let head = read_http_head(&mut up_reader).await?;
        Ok::<_, std::io::Error>((up_reader, head))
    })
    .await;

    let (up_reader, Some((status_line, resp_headers))) = (match handshake {
        Ok(Ok((r, h))) => (r, h),
        _ => {
            let mut client = client_reader.into_inner();
            write_simple_response(
                &mut client,
                502,
                "Bad Gateway",
                &[("content-type", "text/plain")],
                b"The dev server refused the WebSocket",
            )
            .await;
            return;
        }
    }) else {
        let mut client = client_reader.into_inner();
        write_simple_response(
            &mut client,
            502,
            "Bad Gateway",
            &[("content-type", "text/plain")],
            b"The dev server refused the WebSocket",
        )
        .await;
        return;
    };

    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(502);
    if status_code != 101 {
        let mut client = client_reader.into_inner();
        write_simple_response(
            &mut client,
            502,
            "Bad Gateway",
            &[("content-type", "text/plain")],
            b"The dev server refused the WebSocket",
        )
        .await;
        return;
    }

    let up_leftover = up_reader.buffer().to_vec();
    let mut upstream = up_reader.into_inner();
    let client_leftover = client_reader.buffer().to_vec();
    let mut client = client_reader.into_inner();

    let mut resp = format!("{status_line}\r\n");
    for (k, v) in &resp_headers {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str("\r\n");
    if client.write_all(resp.as_bytes()).await.is_err() {
        return;
    }
    if !up_leftover.is_empty() && client.write_all(&up_leftover).await.is_err() {
        return;
    }
    if client.flush().await.is_err() {
        return;
    }
    if !client_leftover.is_empty() && upstream.write_all(&client_leftover).await.is_err() {
        return;
    }
    let _ = upstream.flush().await;

    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
        _ = shutdown_rx.changed() => {
            let _ = client.shutdown().await;
            let _ = upstream.shutdown().await;
        }
    }
}

async fn handle_connection(
    state: HopState,
    stream: TcpStream,
    shutdown_rx: watch::Receiver<bool>,
) {
    let mut client_reader = BufReader::new(stream);
    let Ok(Some((req_line, req_headers))) = read_http_head(&mut client_reader).await else {
        return;
    };

    let mut parts = req_line.split_whitespace();
    let Some(method) = parts.next() else { return };
    let Some(target) = parts.next() else { return };

    let raw_host = req_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))
        .map(|(_, v)| v.clone());
    let req_host_lower = raw_host.as_deref().map(|s| s.to_ascii_lowercase());
    let (public_host, public_origin) = {
        let m = state.meta.lock().unwrap();
        (m.public_host.clone(), m.public_origin.clone())
    };
    if public_host.is_none() || req_host_lower != public_host {
        let mut client = client_reader.into_inner();
        write_simple_response(
            &mut client,
            421,
            "Misdirected Request",
            &[("content-type", "text/plain")],
            b"This forward does not answer for that host",
        )
        .await;
        return;
    }

    let is_ws = req_headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("upgrade") && v.eq_ignore_ascii_case("websocket"));
    if is_ws {
        handle_websocket(
            state,
            client_reader,
            target,
            &req_headers,
            raw_host.as_deref(),
            shutdown_rx,
        )
        .await;
        return;
    }

    let path_only = target.split('?').next().unwrap_or(target);
    let framers = state.framers.origins();
    if method == "GET" && path_only == PREVIEW_NAVIGATION_PATH {
        let script = preview_navigation_script(&framers);
        let mut client = client_reader.into_inner();
        write_simple_response(
            &mut client,
            200,
            "OK",
            &[
                ("content-type", "text/javascript"),
                ("cache-control", "no-store"),
            ],
            script.as_bytes(),
        )
        .await;
        return;
    }

    let sec_fetch_dest = req_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("sec-fetch-dest"))
        .map(|(_, v)| v.as_str());
    let accept_html = req_headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("accept") && v.contains("text/html"));
    let document_request = !framers.is_empty()
        && method == "GET"
        && (sec_fetch_dest == Some("iframe") || sec_fetch_dest == Some("document") || accept_html);

    let req_chunked = req_headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
    });
    let req_content_length: Option<u64> = if req_chunked {
        None
    } else {
        req_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse::<u64>().ok())
    };

    let Some(mut upstream) = connect_upstream(&state).await else {
        let body = unreachable_body(state.target_port);
        let mut client = client_reader.into_inner();
        write_simple_response(
            &mut client,
            502,
            "Bad Gateway",
            &[
                ("content-type", "text/html; charset=utf-8"),
                ("cache-control", "no-store"),
            ],
            body.as_bytes(),
        )
        .await;
        return;
    };

    // Build and stream upstream request headers + body (no fixed size limit; never sends silent empty body).
    let mut up_head = format!("{method} {target} HTTP/1.1\r\n");
    up_head.push_str(&format!("host: localhost:{}\r\n", state.target_port));
    up_head.push_str("connection: close\r\n");
    for (k, v) in &req_headers {
        let lower = k.to_ascii_lowercase();
        if HOP_BY_HOP_REQUEST.contains(&lower.as_str()) || lower.starts_with("sec-websocket-") {
            continue;
        }
        if lower == "content-length" && req_chunked {
            continue;
        }
        let val = rewrite_origin_referer(&lower, v, state.target_port, raw_host.as_deref());
        up_head.push_str(&format!("{lower}: {val}\r\n"));
    }
    if req_chunked {
        up_head.push_str("transfer-encoding: chunked\r\n");
    }
    up_head.push_str("\r\n");

    let send_res: std::io::Result<()> = async {
        upstream.write_all(up_head.as_bytes()).await?;
        if req_chunked {
            stream_chunked_request_to_upstream(&mut client_reader, &mut upstream).await?;
        } else if let Some(len) = req_content_length {
            if len > 0 {
                copy_exact_stream(&mut client_reader, &mut upstream, len, false).await?;
            }
        }
        upstream.flush().await
    }
    .await;

    if send_res.is_err() {
        let body = unreachable_body(state.target_port);
        let mut client = client_reader.into_inner();
        write_simple_response(
            &mut client,
            502,
            "Bad Gateway",
            &[
                ("content-type", "text/html; charset=utf-8"),
                ("cache-control", "no-store"),
            ],
            body.as_bytes(),
        )
        .await;
        return;
    }

    let mut client = client_reader.into_inner();
    let mut up_reader = BufReader::new(upstream);
    let (status_code, status_reason, raw_resp_headers) = loop {
        match read_http_head(&mut up_reader).await {
            Ok(Some((status_line, hdrs))) => {
                let mut sp = status_line.splitn(3, ' ');
                let _ver = sp.next();
                let code: u16 = sp.next().and_then(|s| s.parse().ok()).unwrap_or(502);
                let reason = sp.next().unwrap_or("OK").to_owned();
                if (100..200).contains(&code) {
                    continue;
                }
                break (code, reason, hdrs);
            }
            _ => {
                let body = unreachable_body(state.target_port);
                write_simple_response(
                    &mut client,
                    502,
                    "Bad Gateway",
                    &[
                        ("content-type", "text/html; charset=utf-8"),
                        ("cache-control", "no-store"),
                    ],
                    body.as_bytes(),
                )
                .await;
                return;
            }
        }
    };

    let up_chunked = raw_resp_headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
    });
    let up_content_length: Option<u64> = if up_chunked {
        None
    } else {
        raw_resp_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse::<u64>().ok())
    };

    let mut headers = HeaderMap::new();
    for (k, v) in &raw_resp_headers {
        let lower = k.to_ascii_lowercase();
        if HOP_BY_HOP_RESPONSE.contains(&lower.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(lower.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.append(name, val);
        }
    }
    if let Some(loc) = headers.get("location").and_then(|v| v.to_str().ok()) {
        let rewritten = rewrite_location(loc, state.target_port);
        if let Ok(val) = HeaderValue::from_str(&rewritten) {
            headers.insert(HeaderName::from_static("location"), val);
        }
    }
    let_origins_frame(&mut headers, &framers);

    let null_body = matches!(status_code, 101 | 204 | 205 | 304) || method == "HEAD";
    let content_encoding = headers
        .get("content-encoding")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase());
    let decodable_encoding = match content_encoding.as_deref() {
        None | Some("") | Some("identity") | Some("gzip") | Some("deflate") => true,
        Some("br") => brotli_available(),
        Some(_) => false,
    };
    let should_instrument_html = document_request
        && !null_body
        && status_code == 200
        && decodable_encoding
        && headers.get("content-disposition").is_none()
        && headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"));

    if should_instrument_html {
        if content_encoding.is_some() {
            headers.remove("content-encoding");
        }
        for h in ["content-length", "etag", "last-modified", "content-md5"] {
            headers.remove(h);
        }
        headers.insert(
            HeaderName::from_static("cache-control"),
            HeaderValue::from_static("no-store"),
        );

        let mut head = format!("HTTP/1.1 {status_code} {status_reason}\r\n");
        for (name, value) in &headers {
            if let Ok(v) = value.to_str() {
                head.push_str(&format!("{}: {v}\r\n", name.as_str()));
            }
        }
        head.push_str("transfer-encoding: chunked\r\nconnection: close\r\n\r\n");
        if client.write_all(head.as_bytes()).await.is_err() || client.flush().await.is_err() {
            return;
        }

        if content_encoding.as_deref() == Some("br") {
            // Stream Brotli decompression through `brotli -d` into HtmlRewriter.
            if let Ok(mut child) = Command::new("brotli")
                .arg("-d")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
            {
                let mut child_in = child.stdin.take().unwrap();
                let child_out = child.stdout.take().unwrap();
                let pump = tokio::spawn(async move {
                    let res = pump_upstream_body(
                        &mut up_reader,
                        &mut child_in,
                        up_chunked,
                        up_content_length,
                    )
                    .await;
                    let _ = child_in.shutdown().await;
                    res
                });
                let _ = stream_html_instrumented(
                    child_out,
                    &mut client,
                    &public_origin,
                    None,
                    pump,
                    Some(child),
                )
                .await;
            }
            return;
        }

        // Stream plain / gzip / deflate HTML directly without buffering the whole document.
        let (mut pipe_w, pipe_r) = tokio::io::duplex(65536);
        let pump = tokio::spawn(async move {
            let res = pump_upstream_body(
                &mut up_reader,
                &mut pipe_w,
                up_chunked,
                up_content_length,
            )
            .await;
            let _ = pipe_w.shutdown().await;
            res
        });
        let _ = stream_html_instrumented(
            pipe_r,
            &mut client,
            &public_origin,
            content_encoding.as_deref(),
            pump,
            None,
        )
        .await;
        return;
    }

    // Stream non-document responses immediately without buffering until EOF (supports SSE/streaming).
    // Never treat a client half-close (SHUT_WR) as abandonment; stop promptly if writes fail or socket errors.
    let mut head = format!("HTTP/1.1 {status_code} {status_reason}\r\n");
    for (name, value) in &headers {
        if let Ok(v) = value.to_str() {
            head.push_str(&format!("{}: {v}\r\n", name.as_str()));
        }
    }
    if !null_body && up_chunked {
        head.push_str("transfer-encoding: chunked\r\n");
    }
    head.push_str("connection: close\r\n\r\n");
    if client.write_all(head.as_bytes()).await.is_err() || client.flush().await.is_err() {
        return;
    }

    if null_body {
        return;
    }

    if up_chunked {
        let _ = stream_chunked_response_to_client(&mut up_reader, &mut client).await;
    } else if let Some(len) = up_content_length {
        let _ = copy_exact_stream(&mut up_reader, &mut client, len, true).await;
    } else {
        let mut buf = [0u8; 16384];
        loop {
            tokio::select! {
                res = up_reader.read(&mut buf) => {
                    match res {
                        Ok(0) => break,
                        Ok(n) => {
                            if client.write_all(&buf[..n]).await.is_err()
                                || client.flush().await.is_err()
                            {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                ready = client.ready(tokio::io::Interest::ERROR) => {
                    if matches!(ready, Ok(r) if r.is_error()) || ready.is_err() {
                        break;
                    }
                }
            }
        }
    }
}

pub struct ForwardHop {
    port: u16,
    meta: Arc<Mutex<HopMeta>>,
    stop_tx: Mutex<Option<watch::Sender<bool>>>,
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
        let (stop_tx, mut stop_rx) = watch::channel(false);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = listener.accept() => {
                        match res {
                            Ok((stream, _)) => {
                                #[cfg(windows)]
                                crate::storage::platform_win::clear_socket_inherit(&stream);
                                let st = state.clone();
                                let rx = stop_rx.clone();
                                tokio::spawn(handle_connection(st, stream, rx));
                            }
                            Err(_) => break,
                        }
                    }
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                }
            }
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
            let _ = tx.send(true);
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
