//! Reading tailscaled's LocalAPI: this machine's own identity (`/status`), who a peer is
//! (`/whois`) and the machine's HTTPS certificate (`/cert`). Read-only: the spike never changes
//! anything in Tailscale.
//!
//! This file holds the request text and the response parsing, which are tested here. The pipe
//! transport is `windows/tailscale_pipe.rs`.

use serde::Deserialize;
use std::collections::HashMap;
use std::net::IpAddr;

/// HTTP/1.0 so tailscaled answers with a plain body and closes the connection.
pub fn request(path_and_query: &str) -> String {
    format!(
        "GET {path_and_query} HTTP/1.0\r\nHost: local-tailscaled.sock\r\nTailscale-Cap: 100\r\nSec-Tailscale: localapi\r\nConnection: close\r\n\r\n"
    )
}

/// Status code and body of a raw HTTP response; de-chunks a chunked body.
pub fn parse_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let head_end = find(raw, b"\r\n\r\n").ok_or("no end of headers")?;
    let head = std::str::from_utf8(&raw[..head_end]).map_err(|_| "headers are not UTF-8")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or("empty response")?;
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| format!("bad status line: {status_line}"))?;
    let chunked = lines.any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let body = &raw[head_end + 4..];
    let body = if chunked { dechunk(body)? } else { body.to_vec() };
    Ok((code, body))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn dechunk(mut body: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = find(body, b"\r\n").ok_or("bad chunk header")?;
        let size_text = std::str::from_utf8(&body[..line_end]).map_err(|_| "bad chunk size")?;
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| "bad chunk size")?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if body.len() < size {
            return Err("truncated chunk".into());
        }
        out.extend_from_slice(&body[..size]);
        body = body.get(size + 2..).unwrap_or(&[]);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelfInfo {
    /// Stable node id (`n...`).
    pub node_id: String,
    pub owner_user_id: u64,
    pub owner_login: String,
    /// MagicDNS name without the trailing dot.
    pub dns_name: String,
    pub addresses: Vec<IpAddr>,
    pub cert_domains: Vec<String>,
    pub running: bool,
}

impl SelfInfo {
    pub fn ipv4(&self) -> Option<IpAddr> {
        self.addresses.iter().copied().find(IpAddr::is_ipv4)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawStatus {
    backend_state: String,
    #[serde(rename = "Self")]
    self_: RawPeer,
    #[serde(default)]
    user: HashMap<String, RawUser>,
    #[serde(default)]
    cert_domains: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawPeer {
    #[serde(rename = "ID")]
    id: String,
    #[serde(rename = "UserID")]
    user_id: u64,
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawUser {
    #[serde(default)]
    login_name: String,
}

pub fn parse_status(body: &[u8]) -> Result<SelfInfo, String> {
    let raw: RawStatus = serde_json::from_slice(body).map_err(|e| format!("status: {e}"))?;
    let addresses = raw
        .self_
        .tailscale_ips
        .unwrap_or_default()
        .iter()
        .filter_map(|s| s.parse().ok())
        .collect();
    let owner_login = raw.user.get(&raw.self_.user_id.to_string()).map(|u| u.login_name.clone()).unwrap_or_default();
    Ok(SelfInfo {
        node_id: raw.self_.id,
        owner_user_id: raw.self_.user_id,
        owner_login,
        dns_name: raw.self_.dns_name.trim_end_matches('.').to_string(),
        addresses,
        cert_domains: raw.cert_domains.unwrap_or_default(),
        running: raw.backend_state == "Running",
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct WhoIs {
    pub node_id: String,
    pub node_name: String,
    pub user_id: u64,
    pub login: String,
    pub tagged: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawWhoIs {
    node: RawWhoNode,
    user_profile: RawProfile,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawWhoNode {
    #[serde(rename = "StableID")]
    stable_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawProfile {
    #[serde(rename = "ID")]
    id: u64,
    #[serde(default)]
    login_name: String,
}

pub fn parse_whois(body: &[u8]) -> Result<WhoIs, String> {
    let raw: RawWhoIs = serde_json::from_slice(body).map_err(|e| format!("whois: {e}"))?;
    Ok(WhoIs {
        node_id: raw.node.stable_id,
        node_name: raw.node.name.trim_end_matches('.').to_string(),
        user_id: raw.user_profile.id,
        login: raw.user_profile.login_name,
        tagged: raw.node.tags.map(|t| !t.is_empty()).unwrap_or(false),
    })
}

/// Splits `/cert/<domain>?type=pair` output into (certificate chain PEM, private key PEM),
/// whatever order tailscaled writes them in.
pub fn split_cert_pair(body: &[u8]) -> Result<(String, String), String> {
    let text = std::str::from_utf8(body).map_err(|_| "cert pair is not UTF-8")?;
    let mut certs = String::new();
    let mut key = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("-----BEGIN ") {
        let after = &rest[start..];
        let label_end = after[11..].find("-----").ok_or("bad PEM header")? + 11;
        let label = &after[11..label_end];
        let end_marker = format!("-----END {label}-----");
        let end = after.find(&end_marker).ok_or("unterminated PEM block")? + end_marker.len();
        let block = &after[..end];
        if label == "CERTIFICATE" {
            certs.push_str(block);
            certs.push('\n');
        } else if label.ends_with("PRIVATE KEY") {
            key.push_str(block);
            key.push('\n');
        }
        rest = &after[end..];
    }
    if certs.is_empty() || key.is_empty() {
        return Err("cert pair lacks a certificate or a key".into());
    }
    Ok((certs, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = r#"{"Version":"1.90.0","BackendState":"Running","Self":{"ID":"nSELF123","UserID":4242,"DNSName":"hien-pc.tail1234.ts.net.","TailscaleIPs":["100.70.1.2","fd7a:115c:a1e0::1"]},"User":{"4242":{"ID":4242,"LoginName":"owner@example.com"}},"CertDomains":["hien-pc.tail1234.ts.net"]}"#;

    #[test]
    fn reads_own_identity_from_status() {
        let me = parse_status(STATUS.as_bytes()).unwrap();
        assert_eq!(me.node_id, "nSELF123");
        assert_eq!(me.owner_user_id, 4242);
        assert_eq!(me.owner_login, "owner@example.com");
        assert_eq!(me.dns_name, "hien-pc.tail1234.ts.net");
        assert_eq!(me.ipv4(), Some("100.70.1.2".parse().unwrap()));
        assert_eq!(me.cert_domains, vec!["hien-pc.tail1234.ts.net"]);
        assert!(me.running);
    }

    #[test]
    fn reads_peer_identity_from_whois() {
        let body = r#"{"Node":{"ID":77,"StableID":"nPHONE","Name":"iphone.tail1234.ts.net.","Tags":null},"UserProfile":{"ID":4242,"LoginName":"owner@example.com"},"CapMap":{}}"#;
        let who = parse_whois(body.as_bytes()).unwrap();
        assert_eq!(who.node_id, "nPHONE");
        assert_eq!(who.node_name, "iphone.tail1234.ts.net");
        assert_eq!(who.user_id, 4242);
        assert!(!who.tagged);
        let tagged = r#"{"Node":{"StableID":"nS","Tags":["tag:server"]},"UserProfile":{"ID":1}}"#;
        assert!(parse_whois(tagged.as_bytes()).unwrap().tagged);
    }

    #[test]
    fn parses_plain_and_chunked_responses() {
        let plain = b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"a\":1}";
        assert_eq!(parse_response(plain).unwrap(), (200, b"{\"a\":1}".to_vec()));
        let chunked = b"HTTP/1.1 403 Forbidden\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nnope\r\n3\r\n!!!\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked).unwrap(), (403, b"nope!!!".to_vec()));
        assert!(parse_response(b"garbage").is_err());
    }

    #[test]
    fn splits_a_cert_pair_in_either_order() {
        let key = "-----BEGIN EC PRIVATE KEY-----\nAAA\n-----END EC PRIVATE KEY-----\n";
        let cert = "-----BEGIN CERTIFICATE-----\nBBB\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nCCC\n-----END CERTIFICATE-----\n";
        for body in [format!("{key}{cert}"), format!("{cert}{key}")] {
            let (c, k) = split_cert_pair(body.as_bytes()).unwrap();
            assert_eq!(c.matches("BEGIN CERTIFICATE").count(), 2);
            assert!(k.contains("EC PRIVATE KEY") && !k.contains("CERTIFICATE"));
        }
        assert!(split_cert_pair(cert.as_bytes()).is_err());
    }

    #[test]
    fn requests_are_local_api_shaped() {
        let r = request("/localapi/v0/whois?addr=100.98.81.35:51000");
        assert!(r.starts_with("GET /localapi/v0/whois?addr=100.98.81.35:51000 HTTP/1.0\r\n"));
        assert!(r.contains("Host: local-tailscaled.sock\r\n") && r.ends_with("\r\n\r\n"));
    }
}
