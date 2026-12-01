//! The small HTTP layer in front of the WebSocket: read one request head, route it, write a
//! response. Three routes only: the viewer page, its script, and the `/ws` upgrade.

use std::io::Read;

pub const MAX_HEAD_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct RequestHead {
    pub method: String,
    pub path: String,
    /// Header names lower-cased, values trimmed.
    pub headers: Vec<(String, String)>,
}

impl RequestHead {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    pub fn is_websocket_upgrade(&self) -> bool {
        let upgrade = self.header("upgrade").map(|v| v.eq_ignore_ascii_case("websocket")).unwrap_or(false);
        let connection = self
            .header("connection")
            .map(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade")))
            .unwrap_or(false);
        upgrade && connection && self.header("sec-websocket-version") == Some("13")
    }
}

pub fn parse_head(raw: &[u8]) -> Result<RequestHead, String> {
    let text = std::str::from_utf8(raw).map_err(|_| "request head is not UTF-8")?;
    let mut lines = text.split("\r\n");
    let first = lines.next().ok_or("empty request")?;
    let mut parts = first.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    if parts.next() != Some("HTTP/1.1") || method.is_empty() || !path.starts_with('/') {
        return Err(format!("bad request line: {first}"));
    }
    let mut headers = Vec::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':').ok_or("bad header line")?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    Ok(RequestHead { method, path, headers })
}

/// Read bytes up to the blank line that ends the head. Refuses anything bigger than
/// [`MAX_HEAD_BYTES`]. A request body is never expected (only GET is served).
pub fn read_head(stream: &mut impl Read) -> Result<RequestHead, String> {
    let mut buf = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if buf.len() >= MAX_HEAD_BYTES {
            return Err("request head too large".into());
        }
        match stream.read(&mut byte) {
            Ok(0) => return Err("connection closed".into()),
            Ok(_) => buf.push(byte[0]),
            Err(e) => return Err(format!("read: {e}")),
        }
    }
    parse_head(&buf[..buf.len() - 4])
}

/// Content-Security-Policy for the viewer page: only its own files, its own WebSocket, decoded
/// pictures (blob:), and framing by an HTTPS page only (PPM frames `/embed`; security design D3).
/// Matches the policy the viewer package carries in its own `index.html`.
pub const PAGE_CSP: &str = "default-src 'self'; script-src 'self'; connect-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; font-src 'self'; media-src 'self' blob:; worker-src 'self' blob:; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors https:";

pub fn response(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    response_with_csp(status, content_type, body, PAGE_CSP, "")
}

/// [`response`] under another page policy (the tunnel door's, framed only by PPM's origins), with
/// `extra` header lines (each ending in `\r\n`). HSTS goes only on the tunnel's own hostname: on a
/// Tailscale name it would force HTTPS on every port of that machine, PPM's included.
pub fn response_with_csp(status: &str, content_type: &str, body: &[u8], csp: &str, extra: &str) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store, no-transform\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: {csp}\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

pub fn switching_protocols(accept_key: &str) -> Vec<u8> {
    format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept_key}\r\n\r\n")
        .into_bytes()
}

/// The WebSocket is only opened by the service's own page: `Origin` must be exactly its origin.
pub fn origin_allowed(head: &RequestHead, own_origin: &str) -> bool {
    head.header("origin") == Some(own_origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WS: &[u8] = b"GET /ws HTTP/1.1\r\nHost: hien-pc.t.ts.net:8444\r\nUpgrade: websocket\r\nConnection: keep-alive, Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: https://hien-pc.t.ts.net:8444\r\n\r\n";

    #[test]
    fn reads_a_websocket_upgrade() {
        let head = read_head(&mut &WS[..]).unwrap();
        assert_eq!(head.method, "GET");
        assert_eq!(head.path, "/ws");
        assert!(head.is_websocket_upgrade());
        assert!(origin_allowed(&head, "https://hien-pc.t.ts.net:8444"));
        assert!(!origin_allowed(&head, "https://hien-pc.t.ts.net"));
    }

    #[test]
    fn a_page_load_is_not_an_upgrade_and_has_no_origin() {
        let head = read_head(&mut &b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"[..]).unwrap();
        assert!(!head.is_websocket_upgrade());
        assert!(!origin_allowed(&head, "https://x:8444"));
    }

    #[test]
    fn refuses_oversized_and_malformed_heads() {
        let big = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD_BYTES));
        assert!(read_head(&mut big.as_bytes()).is_err());
        assert!(read_head(&mut &b"GET / HTTP/1.0\r\n\r\n"[..]).is_err());
        assert!(read_head(&mut &b"GET http://evil/ HTTP/1.1\r\n\r\n"[..]).is_err());
        assert!(read_head(&mut &b"GET / HTTP/1.1\r\n"[..]).is_err());
    }

    #[test]
    fn responses_carry_the_page_policy() {
        let r = String::from_utf8(response("200 OK", "text/html", b"hi")).unwrap();
        assert!(r.contains("Content-Length: 2\r\n") && r.contains("frame-ancestors https:") && r.contains("font-src 'self'") && r.ends_with("\r\n\r\nhi"));
    }
}
