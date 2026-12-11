//! Minimal, dependency-free HTTP/1.1 client restricted strictly to plain `http://` loopback targets.
//!
//! Used by `cli::discovery` (token-free `/api/cli/hello`) and `cli::client` (authenticated API
//! calls). Refuses redirects (`301/302/303/307/308`) and never passes secrets on command lines or
//! through external processes.

use std::{
    collections::HashMap,
    net::Ipv4Addr,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use url::Url;

const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackTarget {
    /// Host formatted for TCP connection (without IPv6 brackets).
    pub connect_host: String,
    /// Host formatted for `Host:` header & URLs (IPv6 bracketed).
    pub url_host: String,
    pub port: u16,
    /// Normalized `http://<url_host>:<port>`.
    pub base_url: String,
}

/// Validates and normalizes `base_url` if it is plain `http://` on a loopback address with an
/// explicit port, no credentials, path `/` only, and no query or fragment (`loopbackUrl`).
pub fn parse_loopback_url(base_url: &str) -> Option<LoopbackTarget> {
    let u = Url::parse(base_url).ok()?;
    if u.scheme() != "http"
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return None;
    }
    if u.path() != "/" {
        return None;
    }
    let port = u.port()?;
    if port == 0 {
        return None;
    }
    let host_str = u.host_str()?;
    let is_loopback = host_str.eq_ignore_ascii_case("localhost")
        || host_str == "[::1]"
        || host_str == "::1"
        || host_str.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback());
    if !is_loopback {
        return None;
    }
    let connect_host = host_str
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host_str)
        .to_owned();
    let url_host = if connect_host.contains(':') {
        format!("[{connect_host}]")
    } else {
        connect_host.clone()
    };
    Some(LoopbackTarget {
        connect_host,
        url_host: url_host.clone(),
        port,
        base_url: format!("http://{url_host}:{port}"),
    })
}

/// How long `port_answers` waits for a connect to settle before it gives up and assumes a server is there.
///
/// A closed loopback port answers with a refusal at once on Linux and macOS, so one second is ample. Windows
/// retries a refused SYN twice more before it reports `ConnectionRefused`: measured on the win11 VM, 2246 ms for
/// a port nothing listens on. A one-second limit therefore read every closed port as "something answers" and
/// every CLI direct write failed with PPM stopped. Five seconds clears that with room to spare, and still ends
/// for a listener whose backlog is full (its connects hang), which must read as present: writing the database
/// while a live but busy server holds it is the harm this probe exists to prevent.
#[cfg(windows)]
const PORT_PROBE_LIMIT: Duration = Duration::from_secs(5);
#[cfg(not(windows))]
const PORT_PROBE_LIMIT: Duration = Duration::from_secs(1);

/// Whether the outcome of a bounded connect means "something holds this port". `None` is a timeout: a busy
/// server and a black-holed port look the same, and only the first is dangerous to be wrong about, so it counts
/// as an answer (matching TS `portAnswers` in `server-discovery.ts`). Only a refusal means the port is free.
fn connect_means_answered(outcome: Option<std::io::Result<()>>) -> bool {
    match outcome {
        Some(Ok(())) => true,
        Some(Err(e)) => e.kind() != std::io::ErrorKind::ConnectionRefused,
        None => true,
    }
}

/// True when something accepts a TCP connection on `host`:`port`, or cannot be proven absent within `limit`.
pub async fn port_answers_within(host: &str, port: u16, limit: Duration) -> bool {
    if port == 0 {
        return false;
    }
    let addr = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let outcome = timeout(limit, TcpStream::connect(addr))
        .await
        .ok()
        .map(|r| r.map(|_| ()));
    connect_means_answered(outcome)
}

/// `port_answers_within` with the platform's limit (`PORT_PROBE_LIMIT`).
pub async fn port_answers(host: &str, port: u16) -> bool {
    port_answers_within(host, port, PORT_PROBE_LIMIT).await
}

#[derive(Debug)]
pub struct HttpReply {
    pub status: u16,
    #[cfg_attr(not(test), allow(dead_code))]
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum LoopbackError {
    ConnectionRefused(String),
    Timeout(String),
    Redirect(u16),
    Other(String),
}

impl std::fmt::Display for LoopbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConnectionRefused(m) | Self::Timeout(m) | Self::Other(m) => f.write_str(m),
            Self::Redirect(code) => write!(f, "unexpected redirect (HTTP {code})"),
        }
    }
}

pub async fn request(
    target: &LoopbackTarget,
    method: &str,
    path_and_query: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    limit: Duration,
) -> Result<HttpReply, LoopbackError> {
    if path_and_query.contains(['\r', '\n', '\0']) {
        return Err(LoopbackError::Other("invalid request path".into()));
    }
    let run = async {
        let addr = if target.connect_host.contains(':') {
            format!("[{}]:{}", target.connect_host, target.port)
        } else {
            format!("{}:{}", target.connect_host, target.port)
        };
        let mut stream = TcpStream::connect(&addr).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::ConnectionRefused {
                LoopbackError::ConnectionRefused(e.to_string())
            } else {
                LoopbackError::Other(e.to_string())
            }
        })?;

        let mut req = format!(
            "{method} {path_and_query} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n",
            target.url_host, target.port
        );
        for (k, v) in headers {
            if k.contains(['\r', '\n', '\0', ':']) || v.contains(['\r', '\n', '\0']) {
                return Err(LoopbackError::Other("invalid header".into()));
            }
            req.push_str(k);
            req.push_str(": ");
            req.push_str(v);
            req.push_str("\r\n");
        }
        if let Some(b) = body {
            req.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
        req.push_str("\r\n");

        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| LoopbackError::Other(e.to_string()))?;
        if let Some(b) = body {
            stream
                .write_all(b)
                .await
                .map_err(|e| LoopbackError::Other(e.to_string()))?;
        }
        stream
            .flush()
            .await
            .map_err(|e| LoopbackError::Other(e.to_string()))?;

        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = stream
                .read(&mut buf)
                .await
                .map_err(|e| LoopbackError::Other(e.to_string()))?;
            if n == 0 {
                break;
            }
            if raw.len() + n > MAX_RESPONSE_BYTES {
                return Err(LoopbackError::Other("response exceeded size limit".into()));
            }
            raw.extend_from_slice(&buf[..n]);
        }
        parse_http_response(&raw)
    };

    timeout(limit, run)
        .await
        .map_err(|_| LoopbackError::Timeout(format!("timed out after {}ms", limit.as_millis())))?
}

fn parse_http_response(raw: &[u8]) -> Result<HttpReply, LoopbackError> {
    let head_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| LoopbackError::Other("malformed HTTP response".into()))?;
    let head_str = std::str::from_utf8(&raw[..head_end])
        .map_err(|_| LoopbackError::Other("non-UTF-8 HTTP headers".into()))?;
    let mut lines = head_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| LoopbackError::Other("missing HTTP status line".into()))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| LoopbackError::Other("invalid HTTP status code".into()))?;
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Err(LoopbackError::Redirect(status));
    }
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let body_slice = &raw[head_end + 4..];
    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let body = if is_chunked {
        decode_chunked(body_slice)?
    } else if let Some(len) = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        body_slice[..body_slice.len().min(len)].to_vec()
    } else {
        body_slice.to_vec()
    };
    Ok(HttpReply {
        status,
        headers,
        body,
    })
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, LoopbackError> {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = data.windows(2).position(|w| w == b"\r\n") else {
            return Err(LoopbackError::Other("truncated chunked body".into()));
        };
        let size_str = std::str::from_utf8(&data[..crlf])
            .map_err(|_| LoopbackError::Other("invalid chunk size".into()))?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| LoopbackError::Other("invalid hex chunk size".into()))?;
        data = &data[crlf + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size + 2 {
            return Err(LoopbackError::Other("truncated chunk payload".into()));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// A response read as it arrives (server-sent events)
// ---------------------------------------------------------------------------

const MAX_HEAD_BYTES: usize = 64 * 1024;

/// What a streamed answer said before its body: the status and the headers.
#[derive(Debug)]
pub struct StreamHead {
    pub status: u16,
    pub headers: HashMap<String, String>,
}

enum ChunkState {
    Size,
    Data(usize),
    DataEnd,
    Trailers,
}

/// `Transfer-Encoding: chunked`, decoded incrementally as bytes arrive.
pub struct ChunkDecoder {
    pending: Vec<u8>,
    state: ChunkState,
    pub finished: bool,
}

impl Default for ChunkDecoder {
    fn default() -> Self {
        Self { pending: Vec::new(), state: ChunkState::Size, finished: false }
    }
}

impl ChunkDecoder {
    /// Adds `data` and returns every body byte it completes.
    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<u8>, LoopbackError> {
        self.pending.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            match self.state {
                ChunkState::Size => {
                    let Some(crlf) = self.pending.windows(2).position(|w| w == b"\r\n") else { break };
                    let size_str = std::str::from_utf8(&self.pending[..crlf])
                        .map_err(|_| LoopbackError::Other("invalid chunk size".into()))?
                        .split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                    let size = usize::from_str_radix(&size_str, 16)
                        .map_err(|_| LoopbackError::Other("invalid hex chunk size".into()))?;
                    self.pending.drain(..crlf + 2);
                    self.state = if size == 0 { ChunkState::Trailers } else { ChunkState::Data(size) };
                }
                ChunkState::Data(left) => {
                    if self.pending.is_empty() {
                        break;
                    }
                    let take = left.min(self.pending.len());
                    out.extend(self.pending.drain(..take));
                    self.state = if left == take { ChunkState::DataEnd } else { ChunkState::Data(left - take) };
                }
                ChunkState::DataEnd => {
                    if self.pending.len() < 2 {
                        break;
                    }
                    if &self.pending[..2] != b"\r\n" {
                        return Err(LoopbackError::Other("malformed chunk end".into()));
                    }
                    self.pending.drain(..2);
                    self.state = ChunkState::Size;
                }
                ChunkState::Trailers => {
                    let Some(crlf) = self.pending.windows(2).position(|w| w == b"\r\n") else { break };
                    let blank = crlf == 0;
                    self.pending.drain(..crlf + 2);
                    if blank {
                        self.finished = true;
                        break;
                    }
                }
            }
        }
        Ok(out)
    }
}

/// An answer whose body is read piece by piece. Dropping it closes the connection.
pub struct LoopbackStream {
    stream: TcpStream,
    decoder: Option<ChunkDecoder>,
    pending: Vec<u8>,
    ended: bool,
}

impl LoopbackStream {
    /// The next piece of the body, or `None` when the server ended it.
    pub async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, LoopbackError> {
        let mut buf = [0u8; 8192];
        loop {
            if self.ended {
                return Ok(None);
            }
            if !self.pending.is_empty() {
                let data = std::mem::take(&mut self.pending);
                let out = match &mut self.decoder {
                    Some(d) => {
                        let o = d.feed(&data)?;
                        if d.finished {
                            self.ended = true;
                        }
                        o
                    }
                    None => data,
                };
                if !out.is_empty() {
                    return Ok(Some(out));
                }
                continue;
            }
            let n = self
                .stream
                .read(&mut buf)
                .await
                .map_err(|e| LoopbackError::Other(e.to_string()))?;
            if n == 0 {
                self.ended = true;
                return Ok(None);
            }
            self.pending.extend_from_slice(&buf[..n]);
        }
    }
}

/// `GET path` on `target`, answered as soon as the head arrives: the body is read afterwards from
/// the returned stream. `limit` bounds connecting and receiving the head, not the body.
pub async fn open_stream(
    target: &LoopbackTarget,
    path_and_query: &str,
    headers: &[(&str, &str)],
    limit: Duration,
) -> Result<(StreamHead, LoopbackStream), LoopbackError> {
    if path_and_query.contains(['\r', '\n', '\0']) {
        return Err(LoopbackError::Other("invalid request path".into()));
    }
    let run = async {
        let addr = if target.connect_host.contains(':') {
            format!("[{}]:{}", target.connect_host, target.port)
        } else {
            format!("{}:{}", target.connect_host, target.port)
        };
        let mut stream = TcpStream::connect(&addr).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::ConnectionRefused {
                LoopbackError::ConnectionRefused(e.to_string())
            } else {
                LoopbackError::Other(e.to_string())
            }
        })?;
        let mut req = format!(
            "GET {path_and_query} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n",
            target.url_host, target.port
        );
        for (k, v) in headers {
            if k.contains(['\r', '\n', '\0', ':']) || v.contains(['\r', '\n', '\0']) {
                return Err(LoopbackError::Other("invalid header".into()));
            }
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| LoopbackError::Other(e.to_string()))?;
        stream.flush().await.map_err(|e| LoopbackError::Other(e.to_string()))?;

        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        let head_end = loop {
            if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
            if raw.len() > MAX_HEAD_BYTES {
                return Err(LoopbackError::Other("response head exceeded size limit".into()));
            }
            let n = stream
                .read(&mut buf)
                .await
                .map_err(|e| LoopbackError::Other(e.to_string()))?;
            if n == 0 {
                return Err(LoopbackError::Other("malformed HTTP response".into()));
            }
            raw.extend_from_slice(&buf[..n]);
        };
        let head = parse_head(&raw[..head_end])?;
        let chunked = head
            .headers
            .get("transfer-encoding")
            .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
        let pending = raw[head_end + 4..].to_vec();
        Ok((
            head,
            LoopbackStream {
                stream,
                decoder: chunked.then(ChunkDecoder::default),
                pending,
                ended: false,
            },
        ))
    };
    timeout(limit, run)
        .await
        .map_err(|_| LoopbackError::Timeout(format!("timed out after {}ms", limit.as_millis())))?
}

fn parse_head(raw: &[u8]) -> Result<StreamHead, LoopbackError> {
    let head_str = std::str::from_utf8(raw).map_err(|_| LoopbackError::Other("non-UTF-8 HTTP headers".into()))?;
    let mut lines = head_str.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| LoopbackError::Other("invalid HTTP status code".into()))?;
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Err(LoopbackError::Redirect(status));
    }
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    Ok(StreamHead { status, headers })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_loopback_url_enforces_http_loopback_only() {
        let ok = parse_loopback_url("http://127.0.0.1:8303").unwrap();
        assert_eq!(ok.base_url, "http://127.0.0.1:8303");
        assert_eq!(ok.port, 8303);

        let v6 = parse_loopback_url("http://[::1]:8303/").unwrap();
        assert_eq!(v6.base_url, "http://[::1]:8303");
        assert_eq!(v6.connect_host, "::1");

        assert!(parse_loopback_url("http://localhost:8080").is_some());
        assert!(parse_loopback_url("http://127.0.0.2:8080").is_some());
        assert!(parse_loopback_url("https://127.0.0.1:8080").is_none());
        assert!(parse_loopback_url("http://192.168.1.5:8080").is_none());
        assert!(parse_loopback_url("http://user:pass@127.0.0.1:8080").is_none());
        assert!(parse_loopback_url("http://127.0.0.1:8080/sub").is_none());
        assert!(parse_loopback_url("http://127.0.0.1:8080/?a=1").is_none());
        assert!(parse_loopback_url("http://127.0.0.1").is_none());
    }

    #[test]
    fn the_chunk_decoder_gives_bytes_as_they_complete_and_knows_the_end() {
        let mut d = ChunkDecoder::default();
        assert_eq!(d.feed(b"5\r\nhel").unwrap(), b"hel");
        assert!(!d.finished);
        assert_eq!(d.feed(b"lo\r\n6;ext=1\r\n wor").unwrap(), b"lo wor");
        assert_eq!(d.feed(b"ld\r\n0\r").unwrap(), b"ld");
        assert!(!d.finished);
        assert_eq!(d.feed(b"\n\r\n").unwrap(), b"");
        assert!(d.finished);
        assert!(ChunkDecoder::default().feed(b"zz\r\n").is_err());
        assert!(ChunkDecoder::default().feed(b"1\r\naXY").is_err());
    }

    #[test]
    fn parse_http_response_handles_chunked_and_refuses_redirects() {
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let r = parse_http_response(chunked).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"hello world");

        let redir = b"HTTP/1.1 302 Found\r\nLocation: http://evil.test\r\n\r\n";
        assert!(matches!(parse_http_response(redir), Err(LoopbackError::Redirect(302))));
    }

    #[test]
    fn only_a_refusal_means_the_port_is_free() {
        use std::io::{Error, ErrorKind};
        assert!(connect_means_answered(Some(Ok(()))));
        assert!(connect_means_answered(None), "a timeout may be a busy server");
        assert!(connect_means_answered(Some(Err(Error::from(ErrorKind::TimedOut)))));
        assert!(!connect_means_answered(Some(Err(Error::from(ErrorKind::ConnectionRefused)))));
    }

    #[test]
    fn the_probe_limit_covers_windows_slow_refusal() {
        // Windows reports a refused loopback connect after ~2.2 s (measured); the limit must outlast it there.
        if cfg!(windows) {
            assert!(PORT_PROBE_LIMIT >= Duration::from_millis(4000));
        }
        assert!(PORT_PROBE_LIMIT >= Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_closed_port_reads_as_free_and_a_listener_as_present() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(port_answers("127.0.0.1", port).await);
        drop(listener);
        assert!(!port_answers("127.0.0.1", port).await);
        assert!(!port_answers("127.0.0.1", 0).await);
    }
}
