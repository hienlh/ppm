//! Supervisor Cloud WebSocket client & remote command dispatch
//! (`b22b8718:src/services/cloud-ws.service.ts` + `src/services/supervisor.ts:2142-2355`).
//!
//! Maintains a persistent RFC 6455 WebSocket (`ws://` or `wss://` via `rustls` + `webpki-roots`)
//! from the supervisor to PPM Cloud whenever `<home>/cloud-device.json` is present:
//! - Authenticates via the first JSON frame (`{ type: "auth", deviceId, secretKey, ... }`, never
//!   putting credentials in the URL) and waits 500 ms before marking connected and flushing queued
//!   messages + immediate heartbeat.
//! - Sends periodic heartbeats (60 s), reading `device_name` fresh from the selected profile DB.
//! - Emits `state_change` events on supervisor transitions.
//! - Dispatches remote `command` messages (`start`, `restart`, `resume`, `stop`, `shutdown`,
//!   `status`) with immediate `command_ack` followed by `command_result`.
//! - Reconnects with exponential backoff + ±30% jitter (`[1,2,4,8,15,30,60]s`), handles close
//!   code `4010` (replaced/throttled → do not reconnect) and `4003` (auth failed → reload rotated
//!   credentials from `cloud-device.json`), and monitors link/unlink changes every 60 s.

use crate::{
    network::cloud::{get_cloud_device, save_cloud_device, CloudDevice},
    ops::upgrade::VERSION as FALLBACK_APP_VERSION,
    platform,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use chrono::Utc;
use ring::digest::{Context as DigestContext, SHA1_FOR_LEGACY_USE_ONLY};
use rustls::pki_types::ServerName;
use serde_json::{json, Map, Value};
use std::{
    collections::VecDeque,
    fs,
    io::{self, Read, Write},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::TcpStream,
    sync::{mpsc, watch},
};

use super::{
    start_reason::now_ms,
    state::{read_status, SupervisorState},
    tunnel::supervisor_db_path,
    Supervisor,
};

// ─── Constants (exact TS b22b8718 parity) ────────────────────────────────────

pub const BACKOFF_STEPS_MS: [u64; 7] = [1_000, 2_000, 4_000, 8_000, 15_000, 30_000, 60_000];
pub const MAX_QUEUE_SIZE: usize = 50;
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 60_000;
pub const DEFAULT_AUTH_SETTLE_MS: u64 = 500;
pub const DEFAULT_CLOUD_MONITOR_INTERVAL_MS: u64 = 60_000;
pub const AUTH_FAILED_CODE: u16 = 4003;
pub const REPLACED_THROTTLED_CODE: u16 = 4010;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

// ─── Timing configuration (env-overridable for fast tests, TS defaults) ──────

#[derive(Clone, Debug)]
pub struct CloudWsTimingConfig {
    pub backoff_steps_ms: Vec<u64>,
    pub heartbeat_interval_ms: u64,
    pub auth_settle_ms: u64,
    pub monitor_interval_ms: u64,
}

impl Default for CloudWsTimingConfig {
    fn default() -> Self {
        Self {
            backoff_steps_ms: BACKOFF_STEPS_MS.to_vec(),
            heartbeat_interval_ms: DEFAULT_HEARTBEAT_INTERVAL_MS,
            auth_settle_ms: DEFAULT_AUTH_SETTLE_MS,
            monitor_interval_ms: DEFAULT_CLOUD_MONITOR_INTERVAL_MS,
        }
    }
}

impl CloudWsTimingConfig {
    pub fn from_env() -> Self {
        let env_u64 = |k: &str, def: u64| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(def)
        };
        let backoff_steps_ms = std::env::var("PPM_CLOUD_WS_BACKOFF_MS")
            .ok()
            .map(|raw| {
                raw.split(',')
                    .filter_map(|s| s.trim().parse::<u64>().ok())
                    .filter(|&n| n > 0)
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| BACKOFF_STEPS_MS.to_vec());
        Self {
            backoff_steps_ms,
            heartbeat_interval_ms: env_u64(
                "PPM_CLOUD_WS_HEARTBEAT_INTERVAL_MS",
                DEFAULT_HEARTBEAT_INTERVAL_MS,
            ),
            auth_settle_ms: env_u64("PPM_CLOUD_WS_AUTH_DELAY_MS", DEFAULT_AUTH_SETTLE_MS),
            monitor_interval_ms: env_u64(
                "PPM_CLOUD_MONITOR_INTERVAL_MS",
                DEFAULT_CLOUD_MONITOR_INTERVAL_MS,
            ),
        }
    }
}

// ─── Pure helpers ────────────────────────────────────────────────────────────

pub fn cloud_ws_url(cloud_url: &str) -> String {
    let base = if let Some(rest) = cloud_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = cloud_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if let Some(rest) = cloud_url.strip_prefix("http") {
        format!("ws{rest}")
    } else {
        cloud_url.to_owned()
    };
    format!("{base}/ws/device")
}

/// Host of the Cloud endpoint for logging: never the path, never embedded credentials.
pub fn cloud_host(ws_url: &str) -> String {
    let after_scheme = match ws_url.find("://") {
        Some(idx) => &ws_url[idx + 3..],
        None => ws_url,
    };
    let authority = after_scheme.split('/').next().unwrap_or("");
    authority.rsplit('@').next().unwrap_or("").to_owned()
}

/// Compute ±30% jittered reconnect delay (`base * (0.7 + rand * 0.6)`).
pub fn reconnect_delay_ms(attempt: usize, steps: &[u64]) -> u64 {
    let base = steps
        .get(attempt)
        .or_else(|| steps.last())
        .copied()
        .unwrap_or(1_000);
    let mut buf = [0u8; 2];
    let unit = if platform::fill_random_bytes(&mut buf).is_ok() {
        (u16::from_le_bytes(buf) as f64) / (u16::MAX as f64)
    } else {
        0.5
    };
    ((base as f64) * (0.7 + unit * 0.6)).round().max(1.0) as u64
}

pub fn is_known_cloud_command(action: &str) -> bool {
    matches!(
        action,
        "start" | "restart" | "resume" | "stop" | "shutdown" | "status"
    )
}

fn iso_now() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Read `settings.device_name` fresh from the supervisor's selected profile DB (fallible check).
pub fn read_device_name_fresh(home: &std::path::Path, profile: Option<&str>) -> Option<String> {
    let db_path = supervisor_db_path(home, profile).ok()?;
    match fs::symlink_metadata(&db_path) {
        Ok(_) => {}
        Err(_) => return None,
    }
    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_secs(2));
    let raw: String = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'device_name'",
            [],
            |r| r.get(0),
        )
        .ok()?;
    serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty())
}

// ─── Minimal RFC 6455 client transport (ws:// and wss:// via rustls) ─────────

struct SyncTcpIo<'a, 'b> {
    stream: Pin<&'a mut TcpStream>,
    cx: &'a mut Context<'b>,
}

impl Read for SyncTcpIo<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut rbuf = ReadBuf::new(buf);
        match self.stream.as_mut().poll_read(self.cx, &mut rbuf) {
            Poll::Ready(Ok(())) => Ok(rbuf.filled().len()),
            Poll::Ready(Err(e)) => Err(e),
            Poll::Pending => Err(io::Error::from(io::ErrorKind::WouldBlock)),
        }
    }
}

impl Write for SyncTcpIo<'_, '_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.stream.as_mut().poll_write(self.cx, buf) {
            Poll::Ready(res) => res,
            Poll::Pending => Err(io::Error::from(io::ErrorKind::WouldBlock)),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.stream.as_mut().poll_flush(self.cx) {
            Poll::Ready(res) => res,
            Poll::Pending => Err(io::Error::from(io::ErrorKind::WouldBlock)),
        }
    }
}

struct RustlsClientStream {
    tcp: TcpStream,
    conn: rustls::ClientConnection,
    eof: bool,
}

impl RustlsClientStream {
    async fn connect(tcp: TcpStream, server_name: ServerName<'static>) -> Result<Self, String> {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS protocol config failed: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let conn = rustls::ClientConnection::new(Arc::new(config), server_name)
            .map_err(|e| format!("TLS connection init failed: {e}"))?;
        let mut stream = Self {
            tcp,
            conn,
            eof: false,
        };
        stream.complete_handshake().await?;
        Ok(stream)
    }

    async fn complete_handshake(&mut self) -> Result<(), String> {
        std::future::poll_fn(|cx| {
            while self.conn.is_handshaking() {
                while self.conn.wants_write() {
                    let mut io_bridge = SyncTcpIo {
                        stream: Pin::new(&mut self.tcp),
                        cx,
                    };
                    match self.conn.write_tls(&mut io_bridge) {
                        Ok(0) => {
                            return Poll::Ready(Err(io::Error::from(
                                io::ErrorKind::WriteZero,
                            )));
                        }
                        Ok(_) => {}
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
                        Err(e) => return Poll::Ready(Err(e)),
                    }
                }
                if self.conn.wants_read() {
                    let mut io_bridge = SyncTcpIo {
                        stream: Pin::new(&mut self.tcp),
                        cx,
                    };
                    match self.conn.read_tls(&mut io_bridge) {
                        Ok(0) => {
                            return Poll::Ready(Err(io::Error::from(
                                io::ErrorKind::UnexpectedEof,
                            )));
                        }
                        Ok(_) => {
                            self.conn
                                .process_new_packets()
                                .map_err(|e| io::Error::other(e.to_string()))?;
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
                        Err(e) => return Poll::Ready(Err(e)),
                    }
                }
            }
            // Flush any final Finished flight before returning.
            while self.conn.wants_write() {
                let mut io_bridge = SyncTcpIo {
                    stream: Pin::new(&mut self.tcp),
                    cx,
                };
                match self.conn.write_tls(&mut io_bridge) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
                    Err(e) => return Poll::Ready(Err(e)),
                }
            }
            Poll::Ready(Ok(()))
        })
        .await
        .map_err(|e| format!("TLS handshake failed: {e}"))
    }
}

impl AsyncRead for RustlsClientStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            match this.conn.reader().read(buf.initialize_unfilled()) {
                Ok(n) => {
                    buf.advance(n);
                    return Poll::Ready(Ok(()));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof && this.eof => {
                    return Poll::Ready(Ok(()));
                }
                Err(e) => return Poll::Ready(Err(e)),
            }
            while this.conn.wants_write() {
                let mut io_bridge = SyncTcpIo {
                    stream: Pin::new(&mut this.tcp),
                    cx,
                };
                match this.conn.write_tls(&mut io_bridge) {
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => return Poll::Ready(Err(e)),
                }
            }
            let mut io_bridge = SyncTcpIo {
                stream: Pin::new(&mut this.tcp),
                cx,
            };
            match this.conn.read_tls(&mut io_bridge) {
                Ok(0) => {
                    this.eof = true;
                    match this.conn.process_new_packets() {
                        Ok(_) => match this.conn.reader().read(buf.initialize_unfilled()) {
                            Ok(n) => {
                                buf.advance(n);
                                return Poll::Ready(Ok(()));
                            }
                            Err(_) => return Poll::Ready(Ok(())),
                        },
                        Err(e) => return Poll::Ready(Err(io::Error::other(e.to_string()))),
                    }
                }
                Ok(_) => {
                    this.conn
                        .process_new_packets()
                        .map_err(|e| io::Error::other(e.to_string()))?;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}

impl AsyncWrite for RustlsClientStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let written = this.conn.writer().write(buf)?;
        while this.conn.wants_write() {
            let mut io_bridge = SyncTcpIo {
                stream: Pin::new(&mut this.tcp),
                cx,
            };
            match this.conn.write_tls(&mut io_bridge) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
        Poll::Ready(Ok(written))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        while this.conn.wants_write() {
            let mut io_bridge = SyncTcpIo {
                stream: Pin::new(&mut this.tcp),
                cx,
            };
            match this.conn.write_tls(&mut io_bridge) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
        Pin::new(&mut this.tcp).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.conn.send_close_notify();
        while this.conn.wants_write() {
            let mut io_bridge = SyncTcpIo {
                stream: Pin::new(&mut this.tcp),
                cx,
            };
            match this.conn.write_tls(&mut io_bridge) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
        Pin::new(&mut this.tcp).poll_shutdown(cx)
    }
}

enum WsStream {
    Plain(TcpStream),
    Tls(Box<RustlsClientStream>),
}

impl AsyncRead for WsStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            WsStream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            WsStream::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for WsStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            WsStream::Plain(s) => Pin::new(s).poll_write(cx, buf),
            WsStream::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            WsStream::Plain(s) => Pin::new(s).poll_flush(cx),
            WsStream::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            WsStream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            WsStream::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

async fn connect_ws(ws_url: &str) -> Result<WsStream, String> {
    let parsed = url::Url::parse(ws_url).map_err(|e| format!("Invalid WebSocket URL: {e}"))?;
    let is_tls = match parsed.scheme() {
        "ws" => false,
        "wss" => true,
        other => return Err(format!("Unsupported WebSocket scheme: {other}")),
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| "WebSocket URL missing host".to_owned())?
        .to_owned();
    let default_port = if is_tls { 443 } else { 80 };
    let port = parsed.port().unwrap_or(default_port);
    let mut path = parsed.path().to_owned();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(q) = parsed.query() {
        path.push('?');
        path.push_str(q);
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let tcp = tokio::time::timeout_at(deadline, TcpStream::connect((host.as_str(), port)))
        .await
        .map_err(|_| "WebSocket TCP connect timed out".to_owned())?
        .map_err(|e| format!("WebSocket TCP connect failed: {e}"))?;

    let mut stream = if is_tls {
        let sni = ServerName::try_from(host.clone())
            .map_err(|_| format!("Invalid TLS server name: {host}"))?;
        let tls = tokio::time::timeout_at(deadline, RustlsClientStream::connect(tcp, sni))
            .await
            .map_err(|_| "WebSocket TLS handshake timed out".to_owned())??;
        WsStream::Tls(Box::new(tls))
    } else {
        WsStream::Plain(tcp)
    };

    let mut nonce = [0u8; 16];
    platform::fill_random_bytes(&mut nonce)
        .map_err(|e| format!("random key generation failed: {e}"))?;
    let key = BASE64.encode(nonce);
    let expected_accept = {
        let mut h = DigestContext::new(&SHA1_FOR_LEGACY_USE_ONLY);
        h.update(key.as_bytes());
        h.update(WS_GUID.as_bytes());
        BASE64.encode(h.finish().as_ref())
    };
    let host_header = if port == default_port {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );

    let head_bytes = tokio::time::timeout_at(deadline, async {
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| format!("handshake write failed: {e}"))?;
        stream
            .flush()
            .await
            .map_err(|e| format!("handshake flush failed: {e}"))?;
        let mut resp = Vec::new();
        let mut b = [0u8; 1];
        loop {
            stream
                .read_exact(&mut b)
                .await
                .map_err(|e| format!("handshake read failed: {e}"))?;
            resp.push(b[0]);
            if resp.len() > 16_384 {
                return Err("handshake response too large".into());
            }
            if resp.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        Ok::<Vec<u8>, String>(resp)
    })
    .await
    .map_err(|_| "WebSocket handshake timed out".to_owned())??;

    let head = String::from_utf8_lossy(&head_bytes);
    let status_line = head.lines().next().unwrap_or("");
    if !status_line.starts_with("HTTP/1.1 101") {
        return Err(format!("WebSocket upgrade rejected: {status_line}"));
    }
    let accept_ok = head.lines().skip(1).any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("sec-websocket-accept")
                && v.trim() == expected_accept
        })
    });
    if !accept_ok {
        return Err("WebSocket Sec-WebSocket-Accept mismatch".into());
    }
    Ok(stream)
}

async fn write_client_ws_frame<W: AsyncWrite + Unpin>(
    w: &mut W,
    opcode: u8,
    payload: &[u8],
) -> io::Result<()> {
    let mut mask = [0u8; 4];
    let _ = platform::fill_random_bytes(&mut mask);
    let len = payload.len();
    let mut frame = Vec::with_capacity(14 + len);
    frame.push(0x80 | (opcode & 0x0f));
    if len < 126 {
        frame.push(0x80 | (len as u8));
    } else if len <= 0xffff {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i & 3]);
    }
    w.write_all(&frame).await?;
    w.flush().await
}

async fn read_server_ws_frame<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<(bool, u8, Vec<u8>)> {
    let mut hdr = [0u8; 2];
    r.read_exact(&mut hdr).await?;
    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0f;
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = (hdr[1] & 0x7f) as u64;
    if len == 126 {
        let mut ext = [0u8; 2];
        r.read_exact(&mut ext).await?;
        len = u16::from_be_bytes(ext) as u64;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        r.read_exact(&mut ext).await?;
        len = u64::from_be_bytes(ext);
    }
    if len > 4 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "WebSocket frame too large",
        ));
    }
    let mask = if masked {
        let mut m = [0u8; 4];
        r.read_exact(&mut m).await?;
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload).await?;
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i & 3];
        }
    }
    Ok((fin, opcode, payload))
}

fn parse_close_payload(payload: &[u8]) -> (u16, String) {
    if payload.len() >= 2 {
        let code = u16::from_be_bytes([payload[0], payload[1]]);
        let reason = String::from_utf8_lossy(&payload[2..]).into_owned();
        (code, reason)
    } else {
        (1005, String::new())
    }
}

fn encode_close_payload(code: u16, reason: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + reason.len());
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(reason.as_bytes());
    out
}

// ─── CloudWsController owned by Supervisor ───────────────────────────────────

struct CloudWsState {
    generation: u64,
    permanently_shutdown: bool,
    should_connect: bool,
    cloud_connected: bool,
    socket_active: bool,
    authenticated: bool,
    reconnect_attempt: usize,
    ws_url: String,
    device_id: String,
    secret_key: String,
    device_name: String,
    connected_at_ms: i64,
    stale_key_reported: bool,
    outage_reported: bool,
    offline_since_ms: i64,
    attempts_while_offline: u32,
    last_construct_error: Option<String>,
    outbound_queue: VecDeque<String>,
    outbound_tx: Option<mpsc::UnboundedSender<(u8, Vec<u8>)>>,
    loop_handle: Option<tokio::task::JoinHandle<()>>,
    monitor_abort: Option<tokio::task::AbortHandle>,
}

impl Default for CloudWsState {
    fn default() -> Self {
        Self {
            generation: 0,
            permanently_shutdown: false,
            should_connect: false,
            cloud_connected: false,
            socket_active: false,
            authenticated: false,
            reconnect_attempt: 0,
            ws_url: String::new(),
            device_id: String::new(),
            secret_key: String::new(),
            device_name: String::new(),
            connected_at_ms: 0,
            stale_key_reported: false,
            outage_reported: false,
            offline_since_ms: 0,
            attempts_while_offline: 0,
            last_construct_error: None,
            outbound_queue: VecDeque::new(),
            outbound_tx: None,
            loop_handle: None,
            monitor_abort: None,
        }
    }
}

pub struct CloudWsController {
    timing: CloudWsTimingConfig,
    state: Mutex<CloudWsState>,
    stop_tx: watch::Sender<u64>,
}

impl CloudWsController {
    pub fn new(timing: CloudWsTimingConfig) -> Self {
        let (stop_tx, _) = watch::channel(0u64);
        Self {
            timing,
            state: Mutex::new(CloudWsState::default()),
            stop_tx,
        }
    }

    pub fn from_env() -> Self {
        Self::new(CloudWsTimingConfig::from_env())
    }

    /// True if authenticated OR actively connecting/in auth handshake (`cloud-ws.service.ts:152`).
    pub fn is_connected(&self) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.authenticated || st.socket_active
    }

    /// Queue or immediately send a JSON message over the active Cloud WS.
    pub fn send_json(&self, msg: &Value) {
        let text = msg.to_string();
        let tx = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.authenticated {
                st.outbound_tx.clone()
            } else {
                st.outbound_queue.push_back(text.clone());
                while st.outbound_queue.len() > MAX_QUEUE_SIZE {
                    st.outbound_queue.pop_front();
                }
                None
            }
        };
        if let Some(tx) = tx {
            let _ = tx.send((0x1, text.into_bytes()));
        }
    }

    /// Notify Cloud of a supervisor state transition (`supervisor.ts:2145`).
    pub fn notify_state_change(&self, from: &str, to: &str, reason: &str) {
        if !self.is_connected() {
            return;
        }
        self.send_json(&json!({
            "type": "state_change",
            "from": from,
            "to": to,
            "reason": reason,
            "timestamp": iso_now(),
        }));
    }

    /// Connect if `<home>/cloud-device.json` is present (`supervisor.ts:2164`).
    pub fn connect_cloud(self: &Arc<Self>, sup: &Arc<Supervisor>) -> bool {
        let Some(device) = get_cloud_device(&sup.home) else {
            return false;
        };
        self.connect_with_device(sup, device);
        true
    }

    fn connect_with_device(self: &Arc<Self>, sup: &Arc<Supervisor>, device: CloudDevice) {
        let Some((gen, stop_rx)) = ({
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.permanently_shutdown || sup.is_hard_shutdown() {
                None
            } else {
                if let Some(prev) = st.loop_handle.take() {
                    prev.abort();
                }
                if let Some(tx) = st.outbound_tx.take() {
                    let _ = tx.send((0x8, encode_close_payload(1000, "reconnect")));
                }
                st.generation = st.generation.wrapping_add(1);
                let _ = self.stop_tx.send(st.generation);
                let mut rx = self.stop_tx.subscribe();
                rx.borrow_and_update();
                st.should_connect = true;
                st.cloud_connected = true;
                st.socket_active = false;
                st.authenticated = false;
                st.reconnect_attempt = 0;
                st.ws_url = cloud_ws_url(&device.cloud_url);
                st.device_id = device.device_id;
                st.secret_key = device.secret_key;
                st.device_name = device.name;
                st.connected_at_ms = now_ms();
                st.stale_key_reported = false;
                Some((st.generation, rx))
            }
        }) else {
            return;
        };
        let this = self.clone();
        let sup_clone = sup.clone();
        let handle = tokio::spawn(async move {
            this.ws_loop(sup_clone, gen, stop_rx).await;
        });
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.generation == gen && st.should_connect && !st.permanently_shutdown {
            st.loop_handle = Some(handle);
        } else {
            handle.abort();
        }
    }

    /// Disconnect the active Cloud WS without stopping the monitor (`cloud-ws.service.ts:125`).
    pub fn disconnect(&self) {
        let (tx, handle) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.should_connect = false;
            st.cloud_connected = false;
            st.socket_active = false;
            st.authenticated = false;
            st.generation = st.generation.wrapping_add(1);
            let _ = self.stop_tx.send(st.generation);
            st.outbound_queue.clear();
            (st.outbound_tx.take(), st.loop_handle.take())
        };
        if let Some(tx) = tx {
            let _ = tx.send((0x8, encode_close_payload(1000, "shutdown")));
        }
        // Let the loop exit cleanly via stop_rx (flushing the close frame); drop handle without aborting.
        drop(handle);
    }

    /// Shutdown both the Cloud WS connection and the periodic link monitor, waiting briefly
    /// for the 1000 close frame to flush on the wire before supervisor exits.
    pub async fn shutdown(&self) {
        let handle = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.permanently_shutdown = true;
            st.should_connect = false;
            st.cloud_connected = false;
            st.socket_active = false;
            st.authenticated = false;
            st.generation = st.generation.wrapping_add(1);
            let _ = self.stop_tx.send(st.generation);
            st.outbound_queue.clear();
            if let Some(h) = st.monitor_abort.take() {
                h.abort();
            }
            st.outbound_tx.take();
            st.loop_handle.take()
        };
        if let Some(mut h) = handle {
            if tokio::time::timeout(Duration::from_millis(300), &mut h)
                .await
                .is_err()
            {
                h.abort();
            }
        }
    }

    /// Start periodic 60 s monitor detecting link/unlink/dead WS (`supervisor.ts:2322`).
    pub fn start_monitor(self: &Arc<Self>, sup: &Arc<Supervisor>) {
        {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.permanently_shutdown || sup.is_hard_shutdown() {
                return;
            }
        }
        let this = self.clone();
        let sup_clone = sup.clone();
        let handle = tokio::spawn(async move {
            let interval = Duration::from_millis(this.timing.monitor_interval_ms);
            loop {
                tokio::time::sleep(interval).await;
                if sup_clone.is_hard_shutdown() {
                    break;
                }
                let device = get_cloud_device(&sup_clone.home);
                let (perm_down, was_connected, ws_alive) = {
                    let st = this.state.lock().unwrap_or_else(|e| e.into_inner());
                    (
                        st.permanently_shutdown,
                        st.cloud_connected,
                        st.authenticated || st.socket_active,
                    )
                };
                if perm_down {
                    break;
                }
                if let Some(dev) = device {
                    if !was_connected {
                        sup_clone.log(
                            "INFO",
                            "Cloud monitor: device linked detected, connecting to cloud",
                        );
                        this.connect_with_device(&sup_clone, dev);
                    } else if !ws_alive {
                        sup_clone.log("DEBUG", "Cloud monitor: WS not connected \u{2014} reconnecting");
                        this.disconnect();
                        this.connect_with_device(&sup_clone, dev);
                    }
                } else if was_connected {
                    sup_clone.log(
                        "INFO",
                        "Cloud monitor: device unlinked, disconnecting from cloud",
                    );
                    this.disconnect();
                }
            }
        });
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.permanently_shutdown {
            handle.abort();
            return;
        }
        if let Some(prev) = st.monitor_abort.replace(handle.abort_handle()) {
            prev.abort();
        }
    }

    fn build_heartbeat(&self, sup: &Supervisor) -> Value {
        let status = read_status(&sup.home);
        let mut current_device = get_cloud_device(&sup.home);
        if let Some(config_name) =
            read_device_name_fresh(&sup.home, sup.opts.profile.as_deref())
        {
            if let Some(ref mut dev) = current_device {
                if config_name != dev.name {
                    dev.name = config_name;
                    let _ = save_cloud_device(&sup.home, dev);
                }
            }
        }
        let (state, server_pid, _, _) = sup.snapshot_for_cloud();
        let tunnel_url = sup.tunnel.current_tunnel_url();
        let (connected_at_ms, fallback_name) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.connected_at_ms, st.device_name.clone())
        };
        let app_version = status
            .get("serverVersion")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(FALLBACK_APP_VERSION);
        let available_version = status
            .get("availableVersion")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let uptime_s = ((now_ms() - connected_at_ms).max(0)) / 1000;
        let device_name = current_device
            .as_ref()
            .map(|d| d.name.as_str())
            .unwrap_or(fallback_name.as_str());

        json!({
            "type": "heartbeat",
            "tunnelUrl": tunnel_url,
            "state": state.as_str(),
            "appVersion": app_version,
            "availableVersion": available_version,
            "serverPid": server_pid,
            "uptime": uptime_s,
            "deviceName": device_name,
            "timestamp": iso_now(),
        })
    }

    fn reload_after_auth_failure(&self, sup: &Supervisor) {
        let fresh = get_cloud_device(&sup.home);
        let log_msg = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(dev) = fresh {
                if dev.device_id != st.device_id || dev.secret_key != st.secret_key {
                    st.device_id = dev.device_id.clone();
                    st.secret_key = dev.secret_key;
                    st.device_name = dev.name;
                    st.ws_url = cloud_ws_url(&dev.cloud_url);
                    st.stale_key_reported = false;
                    Some((
                        "INFO",
                        format!(
                            "[cloud-ws] Cloud WS: device key refused, retrying with the one now in cloud-device.json (device {})",
                            st.device_id
                        ),
                    ))
                } else if !st.stale_key_reported {
                    st.stale_key_reported = true;
                    Some((
                        "WARN",
                        format!(
                            "[cloud-ws] Cloud WS: Cloud refused the device key (device {}); run 'ppm cloud link' to register this machine again",
                            st.device_id
                        ),
                    ))
                } else {
                    None
                }
            } else if !st.stale_key_reported {
                st.stale_key_reported = true;
                Some((
                    "WARN",
                    format!(
                        "[cloud-ws] Cloud WS: Cloud refused the device key (device {}); run 'ppm cloud link' to register this machine again",
                        st.device_id
                    ),
                ))
            } else {
                None
            }
        };
        if let Some((level, msg)) = log_msg {
            sup.log(level, &msg);
        }
    }

    fn mark_offline_locked(st: &mut CloudWsState) -> bool {
        if st.outage_reported {
            false
        } else {
            st.outage_reported = true;
            st.offline_since_ms = now_ms();
            st.attempts_while_offline = 0;
            true
        }
    }

    async fn ws_loop(
        self: Arc<Self>,
        sup: Arc<Supervisor>,
        gen: u64,
        mut stop_rx: watch::Receiver<u64>,
    ) {
        loop {
            let (should_run, ws_url, device_id, secret_key) = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if !st.should_connect
                    || st.permanently_shutdown
                    || st.generation != gen
                    || sup.is_hard_shutdown()
                {
                    return;
                }
                if st.outage_reported {
                    st.attempts_while_offline = st.attempts_while_offline.saturating_add(1);
                }
                st.socket_active = true;
                st.authenticated = false;
                (
                    true,
                    st.ws_url.clone(),
                    st.device_id.clone(),
                    st.secret_key.clone(),
                )
            };
            if !should_run {
                return;
            }

            let connect_res = tokio::select! {
                biased;
                _ = stop_rx.changed() => return,
                res = connect_ws(&ws_url) => res,
            };
            let stream = match connect_res {
                Ok(s) => s,
                Err(reason) => {
                    let (level, host, delay, attempt_num) = {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if st.generation != gen || !st.should_connect || st.permanently_shutdown {
                            return;
                        }
                        st.socket_active = false;
                        st.authenticated = false;
                        Self::mark_offline_locked(&mut st);
                        let same = st.last_construct_error.as_deref() == Some(reason.as_str());
                        st.last_construct_error = Some(reason.clone());
                        let delay =
                            reconnect_delay_ms(st.reconnect_attempt, &self.timing.backoff_steps_ms);
                        st.reconnect_attempt += 1;
                        (
                            if same { "DEBUG" } else { "WARN" },
                            cloud_host(&st.ws_url),
                            delay,
                            st.reconnect_attempt,
                        )
                    };
                    sup.log(
                        level,
                        &format!("[cloud-ws] Cloud WS cannot connect to {host}: {reason}"),
                    );
                    sup.log(
                        "DEBUG",
                        &format!("[cloud-ws] Cloud WS reconnect in {delay}ms (attempt #{attempt_num}) src=connect"),
                    );
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                        _ = stop_rx.changed() => return,
                    }
                    continue;
                }
            };

            sup.log("DEBUG", "[cloud-ws] Cloud WS connected, sending auth");
            let (mut reader, mut writer) = tokio::io::split(stream);
            let (out_tx, mut out_rx) = mpsc::unbounded_channel::<(u8, Vec<u8>)>();

            let auth_msg = json!({
                "type": "auth",
                "deviceId": device_id,
                "secretKey": secret_key,
                "timestamp": iso_now(),
                "version": 1,
            })
            .to_string();
            let _ = out_tx.send((0x1, auth_msg.into_bytes()));

            let cancelled = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.generation != gen || !st.should_connect || st.permanently_shutdown {
                    true
                } else {
                    st.outbound_tx = Some(out_tx.clone());
                    false
                }
            };
            if cancelled {
                let _ = write_client_ws_frame(
                    &mut writer,
                    0x8,
                    &encode_close_payload(1000, "shutdown"),
                )
                .await;
                return;
            }

            let writer_task = tokio::spawn(async move {
                while let Some((op, payload)) = out_rx.recv().await {
                    let is_close = op == 0x8;
                    if write_client_ws_frame(&mut writer, op, &payload).await.is_err() {
                        break;
                    }
                    if is_close {
                        break;
                    }
                }
            });

            // Dedicated reader task so partial TCP reads inside `read_server_ws_frame` are never
            // cancelled/dropped when `auth_deadline` or `hb_interval` wins `tokio::select!`.
            enum InboundEvent {
                Frame(bool, u8, Vec<u8>),
                ClosedOrError,
            }
            let (in_tx, mut in_rx) = mpsc::channel::<InboundEvent>(32);
            let reader_task = tokio::spawn(async move {
                loop {
                    match read_server_ws_frame(&mut reader).await {
                        Ok((fin, op, payload)) => {
                            let is_close = op == 0x8;
                            if in_tx.send(InboundEvent::Frame(fin, op, payload)).await.is_err() {
                                break;
                            }
                            if is_close {
                                break;
                            }
                        }
                        Err(_) => {
                            let _ = in_tx.send(InboundEvent::ClosedOrError).await;
                            break;
                        }
                    }
                }
            });

            // Wait `auth_settle_ms` while still reading incoming frames so an immediate 4003/4010
            // close terminates cleanly before heartbeat is sent.
            let auth_deadline =
                tokio::time::Instant::now() + Duration::from_millis(self.timing.auth_settle_ms);
            let mut hb_interval =
                tokio::time::interval(Duration::from_millis(self.timing.heartbeat_interval_ms));
            let mut auth_settled = false;
            let mut frag = Vec::new();
            let close_info: (u16, String);

            loop {
                tokio::select! {
                    biased;
                    _ = stop_rx.changed() => {
                        reader_task.abort();
                        let _ = out_tx.send((0x8, encode_close_payload(1000, "shutdown")));
                        drop(out_tx);
                        let _ = tokio::time::timeout(Duration::from_millis(200), writer_task).await;
                        return;
                    }
                    _ = tokio::time::sleep_until(auth_deadline), if !auth_settled => {
                        auth_settled = true;
                        let (log_line, queued) = {
                            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            if st.generation != gen || !st.should_connect {
                                (None, Vec::new())
                            } else {
                                st.authenticated = true;
                                st.reconnect_attempt = 0;
                                st.stale_key_reported = false;
                                st.last_construct_error = None;
                                let msg = if st.outage_reported {
                                    let secs = ((now_ms() - st.offline_since_ms).max(0) + 500) / 1000;
                                    format!(
                                        "[cloud-ws] Cloud WS connected (after {} attempts, {secs}s offline)",
                                        st.attempts_while_offline
                                    )
                                } else {
                                    "[cloud-ws] Cloud WS connected".into()
                                };
                                st.outage_reported = false;
                                st.attempts_while_offline = 0;
                                let q: Vec<String> = st.outbound_queue.drain(..).collect();
                                (Some(msg), q)
                            }
                        };
                        if let Some(msg) = log_line {
                            sup.log("INFO", &msg);
                            for item in queued {
                                let _ = out_tx.send((0x1, item.into_bytes()));
                            }
                            let hb = self.build_heartbeat(&sup);
                            self.send_json(&hb);
                            hb_interval.reset();
                        }
                    }
                    _ = hb_interval.tick(), if auth_settled => {
                        let hb = self.build_heartbeat(&sup);
                        self.send_json(&hb);
                    }
                    inbound = in_rx.recv() => {
                        match inbound {
                            Some(InboundEvent::Frame(fin, op, payload)) => match op {
                                0x1 => {
                                    if fin {
                                        if let Ok(text) = String::from_utf8(payload) {
                                            self.handle_inbound_text(&sup, &text);
                                        }
                                    } else {
                                        frag = payload;
                                    }
                                }
                                0x0 => {
                                    frag.extend_from_slice(&payload);
                                    if fin {
                                        let full = std::mem::take(&mut frag);
                                        if let Ok(text) = String::from_utf8(full) {
                                            self.handle_inbound_text(&sup, &text);
                                        }
                                    }
                                }
                                0x9 => {
                                    let _ = out_tx.send((0xA, payload));
                                }
                                0x8 => {
                                    close_info = parse_close_payload(&payload);
                                    let _ = out_tx.send((0x8, encode_close_payload(1000, "")));
                                    break;
                                }
                                _ => {}
                            },
                            Some(InboundEvent::ClosedOrError) | None => {
                                close_info = (1006, String::new());
                                break;
                            }
                        }
                    }
                }
            }

            reader_task.abort();
            drop(out_tx);
            let _ = tokio::time::timeout(Duration::from_millis(200), writer_task).await;

            let (code, reason) = close_info;
            let (first_offline, should_reconnect) = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.generation != gen || st.permanently_shutdown {
                    return;
                }
                st.authenticated = false;
                st.socket_active = false;
                st.outbound_tx = None;
                let first = Self::mark_offline_locked(&mut st);
                (first, st.should_connect && !st.permanently_shutdown)
            };

            sup.log(
                if first_offline { "WARN" } else { "DEBUG" },
                &format!("[cloud-ws] Cloud WS closed: code={code} reason={reason}"),
            );

            if code == REPLACED_THROTTLED_CODE {
                sup.log(
                    "INFO",
                    "[cloud-ws] Cloud WS closed with 4010 (replaced/throttled), not reconnecting",
                );
                return;
            }
            if code == AUTH_FAILED_CODE {
                self.reload_after_auth_failure(&sup);
            }
            if !should_reconnect {
                return;
            }

            let (delay, attempt_num) = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let d = reconnect_delay_ms(st.reconnect_attempt, &self.timing.backoff_steps_ms);
                st.reconnect_attempt += 1;
                (d, st.reconnect_attempt)
            };
            sup.log(
                "DEBUG",
                &format!("[cloud-ws] Cloud WS reconnect in {delay}ms (attempt #{attempt_num}) src=onclose"),
            );
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                _ = stop_rx.changed() => return,
            }
        }
    }

    fn handle_inbound_text(self: &Arc<Self>, sup: &Arc<Supervisor>, text: &str) {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if v.get("type").and_then(|t| t.as_str()) != Some("command") {
            return;
        }
        let Some(id) = v.get("id").and_then(|s| s.as_str()).map(str::to_owned) else {
            return;
        };
        let Some(action) = v.get("action").and_then(|s| s.as_str()).map(str::to_owned) else {
            return;
        };
        let this = self.clone();
        let sup_clone = sup.clone();
        tokio::spawn(async move {
            this.dispatch_command(&sup_clone, &id, &action).await;
        });
    }

    async fn dispatch_command(&self, sup: &Arc<Supervisor>, id: &str, action: &str) {
        sup.log("INFO", &format!("Cloud command received: {action}"));
        self.send_json(&json!({
            "type": "command_ack",
            "id": id,
            "timestamp": iso_now(),
        }));

        let send_result = |success: bool, error: Option<String>, data: Option<Value>| {
            let mut obj = Map::new();
            obj.insert("type".into(), json!("command_result"));
            obj.insert("id".into(), json!(id));
            obj.insert("success".into(), json!(success));
            if let Some(ref e) = error {
                obj.insert("error".into(), json!(e));
            }
            if let Some(d) = data {
                obj.insert("data".into(), d);
            }
            obj.insert("timestamp".into(), json!(iso_now()));
            self.send_json(&Value::Object(obj));
            if success {
                sup.log("INFO", &format!("Cloud command {action} id={id} \u{2192} ok"));
            } else {
                let level = if is_known_cloud_command(action) {
                    "INFO"
                } else {
                    "WARN"
                };
                sup.log(
                    level,
                    &format!(
                        "Cloud command {action} id={id} \u{2192} rejected: {}",
                        error.as_deref().unwrap_or("")
                    ),
                );
            }
        };

        let (state, server_pid, server_restarts, backoff_pending) = sup.snapshot_for_cloud();
        match action {
            "start" => {
                if state == SupervisorState::Stopped {
                    sup.trigger_resume();
                    send_result(true, None, Some(json!({ "state": "running" })));
                } else {
                    send_result(
                        false,
                        Some(format!("Server already in {} state", state.as_str())),
                        None,
                    );
                }
            }
            "restart" => {
                if let Some(pid) = server_pid {
                    sup.mark_restart_requested();
                    let s = sup.clone();
                    tokio::spawn(async move {
                        s.request_server_shutdown(
                            pid,
                            "a restart asked for from PPM Cloud",
                            2_000,
                        )
                        .await;
                    });
                    send_result(true, None, None);
                } else if matches!(state, SupervisorState::Paused | SupervisorState::Stopped) {
                    sup.trigger_resume();
                    send_result(true, None, None);
                } else if backoff_pending {
                    sup.skip_backoff_wait();
                    send_result(true, None, None);
                } else {
                    send_result(false, Some("No server child to restart".into()), None);
                }
            }
            "resume" => {
                if matches!(state, SupervisorState::Paused | SupervisorState::Stopped) {
                    sup.trigger_resume();
                    send_result(true, None, None);
                } else {
                    send_result(
                        false,
                        Some(format!(
                            "Not in paused/stopped state (current: {})",
                            state.as_str()
                        )),
                        None,
                    );
                }
            }
            "stop" => {
                if state == SupervisorState::Stopped {
                    send_result(false, Some("Already stopped".into()), None);
                } else {
                    send_result(true, None, None);
                    tokio::spawn(sup.clone().soft_stop());
                }
            }
            "shutdown" => {
                send_result(true, None, None);
                let s = sup.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    s.shutdown().await;
                });
            }
            "status" => {
                let stopped_at = if state == SupervisorState::Stopped {
                    read_status(&sup.home)
                        .get("stoppedAt")
                        .cloned()
                        .unwrap_or(Value::Null)
                } else {
                    Value::Null
                };
                send_result(
                    true,
                    None,
                    Some(json!({
                        "state": state.as_str(),
                        "serverPid": server_pid,
                        "tunnelUrl": sup.tunnel.current_tunnel_url(),
                        "serverRestarts": server_restarts,
                        "stoppedAt": stopped_at,
                    })),
                );
            }
            _ => {
                send_result(false, Some(format!("Unknown action: {action}")), None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_ws_url_host_backoff_and_command_names_match_ts() {
        assert_eq!(cloud_ws_url("https://cloud.ppm.sh"), "wss://cloud.ppm.sh/ws/device");
        assert_eq!(cloud_ws_url("http://127.0.0.1:9999"), "ws://127.0.0.1:9999/ws/device");
        assert_eq!(cloud_host("wss://user:pass@cloud.ppm.sh/ws/device"), "cloud.ppm.sh");
        assert_eq!(cloud_host("ws://127.0.0.1:9999/ws/device"), "127.0.0.1:9999");

        // Backoff with ±30% jitter stays within [0.7*base, 1.3*base]
        for (i, &base) in BACKOFF_STEPS_MS.iter().enumerate() {
            let d = reconnect_delay_ms(i, &BACKOFF_STEPS_MS);
            assert!(d >= ((base as f64) * 0.7).floor() as u64);
            assert!(d <= ((base as f64) * 1.3).ceil() as u64);
        }
        let capped = reconnect_delay_ms(99, &BACKOFF_STEPS_MS);
        assert!(capped >= 42_000 && capped <= 78_000);

        for k in ["start", "restart", "resume", "stop", "shutdown", "status"] {
            assert!(is_known_cloud_command(k));
        }
        assert!(!is_known_cloud_command("eval"));
    }

    #[test]
    fn close_payload_roundtrips_4003_and_4010() {
        let p4003 = encode_close_payload(AUTH_FAILED_CODE, "bad key");
        assert_eq!(parse_close_payload(&p4003), (4003, "bad key".into()));
        let p4010 = encode_close_payload(REPLACED_THROTTLED_CODE, "replaced");
        assert_eq!(parse_close_payload(&p4010), (4010, "replaced".into()));
        assert_eq!(parse_close_payload(&[]), (1005, String::new()));
    }

    #[test]
    fn read_device_name_fresh_respects_profile_db() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_device_name_fresh(dir.path(), None), None);

        let def = rusqlite::Connection::open(dir.path().join("ppm-rs.db")).unwrap();
        def.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)", [])
            .unwrap();
        def.execute(
            "INSERT INTO settings (key, value) VALUES ('device_name', '\"Prod Box\"')",
            [],
        )
        .unwrap();
        drop(def);

        let dev = rusqlite::Connection::open(dir.path().join("ppm.dev.db")).unwrap();
        dev.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)", [])
            .unwrap();
        dev.execute(
            "INSERT INTO settings (key, value) VALUES ('device_name', '\"Dev Box\"')",
            [],
        )
        .unwrap();
        drop(dev);

        assert_eq!(
            read_device_name_fresh(dir.path(), None).as_deref(),
            Some("Prod Box")
        );
        assert_eq!(
            read_device_name_fresh(dir.path(), Some("dev")).as_deref(),
            Some("Dev Box")
        );
    }

    #[test]
    fn outbound_queue_caps_at_50_keeping_newest() {
        let ctrl = CloudWsController::new(CloudWsTimingConfig::default());
        for i in 0..60 {
            ctrl.send_json(&json!({ "seq": i }));
        }
        let st = ctrl.state.lock().unwrap();
        assert_eq!(st.outbound_queue.len(), MAX_QUEUE_SIZE);
        let first: Value = serde_json::from_str(st.outbound_queue.front().unwrap()).unwrap();
        let last: Value = serde_json::from_str(st.outbound_queue.back().unwrap()).unwrap();
        assert_eq!(first["seq"], 10);
        assert_eq!(last["seq"], 59);
    }

    #[tokio::test]
    async fn rfc6455_loopback_handshake_text_and_close_roundtrip() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                sock.read_exact(&mut b).await.unwrap();
                req.push(b[0]);
            }
            let head = String::from_utf8_lossy(&req);
            let key = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim().eq_ignore_ascii_case("sec-websocket-key").then(|| v.trim().to_owned())
                })
                .unwrap();
            let mut h = DigestContext::new(&SHA1_FOR_LEGACY_USE_ONLY);
            h.update(key.as_bytes());
            h.update(WS_GUID.as_bytes());
            let accept = BASE64.encode(h.finish().as_ref());
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            // Read client masked text frame
            let (fin, op, payload) = read_server_ws_frame(&mut sock).await.unwrap();
            assert!(fin && op == 0x1);
            assert_eq!(String::from_utf8_lossy(&payload), r#"{"hello":"cloud"}"#);
            // Send unmasked server text frame
            let reply = b"{\"ack\":true}";
            let mut frame = vec![0x81, reply.len() as u8];
            frame.extend_from_slice(reply);
            sock.write_all(&frame).await.unwrap();
            // Send unmasked close frame 4003
            let close_payload = encode_close_payload(AUTH_FAILED_CODE, "bad key");
            let mut cframe = vec![0x88, close_payload.len() as u8];
            cframe.extend_from_slice(&close_payload);
            sock.write_all(&cframe).await.unwrap();
            sock.flush().await.unwrap();
        });

        let mut ws = connect_ws(&format!("ws://127.0.0.1:{port}/ws/device"))
            .await
            .unwrap();
        write_client_ws_frame(&mut ws, 0x1, br#"{"hello":"cloud"}"#)
            .await
            .unwrap();
        let (fin1, op1, p1) = read_server_ws_frame(&mut ws).await.unwrap();
        assert!(fin1 && op1 == 0x1);
        assert_eq!(String::from_utf8_lossy(&p1), r#"{"ack":true}"#);
        let (fin2, op2, p2) = read_server_ws_frame(&mut ws).await.unwrap();
        assert!(fin2 && op2 == 0x8);
        assert_eq!(parse_close_payload(&p2), (4003, "bad key".into()));
    }

    #[tokio::test]
    async fn split_status_frame_across_heartbeat_delivers_single_ack_and_result() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        fn encode_server_text_frame(payload: &[u8]) -> Vec<u8> {
            let mut f = Vec::with_capacity(4 + payload.len());
            f.push(0x81);
            if payload.len() < 126 {
                f.push(payload.len() as u8);
            } else {
                f.push(126);
                f.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            }
            f.extend_from_slice(payload);
            f
        }

        // Test both mid-header (1 byte) and mid-payload (17 bytes) splits across a heartbeat tick.
        for (split_at, cmd_id) in [(1usize, "split-hdr-1"), (17usize, "split-body-2")] {
            let dir = tempfile::tempdir().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let accept_count = Arc::new(AtomicUsize::new(0));
            let accept_count_srv = accept_count.clone();
            let cmd_id_owned = cmd_id.to_owned();

            let server_task = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                accept_count_srv.fetch_add(1, Ordering::SeqCst);
                let _ = sock.set_nodelay(true);

                // Complete RFC 6455 handshake
                let mut req = Vec::new();
                let mut b = [0u8; 1];
                while !req.ends_with(b"\r\n\r\n") {
                    sock.read_exact(&mut b).await.unwrap();
                    req.push(b[0]);
                }
                let head = String::from_utf8_lossy(&req);
                let key = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("sec-websocket-key")
                            .then(|| v.trim().to_owned())
                    })
                    .unwrap();
                let mut h = DigestContext::new(&SHA1_FOR_LEGACY_USE_ONLY);
                h.update(key.as_bytes());
                h.update(WS_GUID.as_bytes());
                let accept = BASE64.encode(h.finish().as_ref());
                let resp = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();

                // Expect auth + first heartbeat
                let (_, op_a, pa) = read_server_ws_frame(&mut sock).await.unwrap();
                assert_eq!(op_a, 0x1);
                let auth: Value = serde_json::from_slice(&pa).unwrap();
                assert_eq!(auth["type"], "auth");

                let (_, op_h1, ph1) = read_server_ws_frame(&mut sock).await.unwrap();
                assert_eq!(op_h1, 0x1);
                let hb1: Value = serde_json::from_slice(&ph1).unwrap();
                assert_eq!(hb1["type"], "heartbeat");

                // Write ONLY the first `split_at` bytes of a valid `status` command frame!
                let cmd_json = json!({
                    "type": "command",
                    "id": cmd_id_owned,
                    "action": "status",
                    "timestamp": "2026-12-03T11:30:00.000Z",
                })
                .to_string();
                let full_frame = encode_server_text_frame(cmd_json.as_bytes());
                assert!(split_at < full_frame.len());
                sock.write_all(&full_frame[..split_at]).await.unwrap();
                sock.flush().await.unwrap();

                // Wait until a heartbeat arrives WHILE the status frame is paused mid-read!
                let mut saw_mid_hb = false;
                let mut collected = Vec::<Value>::new();
                tokio::time::timeout(Duration::from_secs(2), async {
                    while !saw_mid_hb {
                        let (_, op, payload) = read_server_ws_frame(&mut sock).await.unwrap();
                        if op == 0x1 {
                            let v: Value = serde_json::from_slice(&payload).unwrap();
                            if v["type"] == "heartbeat" {
                                saw_mid_hb = true;
                            } else {
                                collected.push(v);
                            }
                        }
                    }
                })
                .await
                .expect("timed out waiting for heartbeat while status frame was paused mid-read");

                // Now finish delivering the remainder of the status frame on the same socket.
                sock.write_all(&full_frame[split_at..]).await.unwrap();
                sock.flush().await.unwrap();

                // Collect frames until both ack & result arrive (plus 120ms to catch duplicates).
                tokio::time::timeout(Duration::from_secs(2), async {
                    loop {
                        let (_, op, payload) = read_server_ws_frame(&mut sock).await.unwrap();
                        if op == 0x1 {
                            let v: Value = serde_json::from_slice(&payload).unwrap();
                            if v["type"] != "heartbeat" {
                                collected.push(v);
                            }
                            let got_ack = collected
                                .iter()
                                .any(|m| m["type"] == "command_ack" && m["id"] == cmd_id_owned);
                            let got_res = collected
                                .iter()
                                .any(|m| m["type"] == "command_result" && m["id"] == cmd_id_owned);
                            if got_ack && got_res {
                                break;
                            }
                        }
                    }
                })
                .await
                .expect("timed out waiting for command_ack + command_result after split frame");

                // Drain briefly to ensure no duplicate ack/result arrives and no reconnect happens.
                let drain_until = tokio::time::Instant::now() + Duration::from_millis(120);
                while let Ok(Ok((_, op, payload))) =
                    tokio::time::timeout_at(drain_until, read_server_ws_frame(&mut sock)).await
                {
                    if op == 0x1 {
                        let v: Value = serde_json::from_slice(&payload).unwrap();
                        if v["type"] != "heartbeat" {
                            collected.push(v);
                        }
                    } else if op == 0x8 {
                        break;
                    }
                }
                // Verify listener never received a second connection.
                assert!(
                    tokio::time::timeout(Duration::from_millis(20), listener.accept())
                        .await
                        .is_err(),
                    "unexpected reconnect occurred on split frame"
                );
                collected
            });

            save_cloud_device(
                dir.path(),
                &CloudDevice {
                    device_id: "dev-split".into(),
                    secret_key: "secret-split".into(),
                    name: "Split Test".into(),
                    machine_id: "m-split".into(),
                    cloud_url: format!("http://127.0.0.1:{port}"),
                    linked_at: "2026-12-03T11:30:00.000Z".into(),
                },
            )
            .unwrap();

            let sup = Supervisor::new_for_cloud_ws_test(
                dir.path().to_path_buf(),
                CloudWsTimingConfig {
                    backoff_steps_ms: vec![100],
                    heartbeat_interval_ms: 80,
                    auth_settle_ms: 40,
                    monitor_interval_ms: 60_000,
                },
            );
            assert!(sup.cloud_ws.connect_cloud(&sup));

            let msgs = server_task.await.unwrap();
            sup.cloud_ws.shutdown().await;

            assert_eq!(accept_count.load(Ordering::SeqCst), 1);
            let acks: Vec<&Value> = msgs
                .iter()
                .filter(|m| m["type"] == "command_ack" && m["id"] == cmd_id)
                .collect();
            let results: Vec<&Value> = msgs
                .iter()
                .filter(|m| m["type"] == "command_result" && m["id"] == cmd_id)
                .collect();
            assert_eq!(acks.len(), 1, "expected exactly 1 ack for {cmd_id}, got: {msgs:?}");
            assert_eq!(results.len(), 1, "expected exactly 1 result for {cmd_id}, got: {msgs:?}");
            assert_eq!(results[0]["success"], true);
            assert_eq!(results[0]["data"]["state"], "running");
        }
    }
}
