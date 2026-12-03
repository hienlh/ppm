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

/// True when something accepts a TCP connection on `host`:`port`. A timeout counts as an answer
/// (matching TS `portAnswers` in `server-discovery.ts`).
pub async fn port_answers(host: &str, port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let addr = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    match timeout(Duration::from_secs(1), TcpStream::connect(addr)).await {
        Ok(Ok(_)) => true,
        Ok(Err(e)) => e.kind() != std::io::ErrorKind::ConnectionRefused,
        Err(_) => true,
    }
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
    fn parse_http_response_handles_chunked_and_refuses_redirects() {
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let r = parse_http_response(chunked).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"hello world");

        let redir = b"HTTP/1.1 302 Found\r\nLocation: http://evil.test\r\n\r\n";
        assert!(matches!(parse_http_response(redir), Err(LoopbackError::Redirect(302))));
    }
}
