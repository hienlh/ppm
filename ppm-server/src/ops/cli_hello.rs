//! `GET /api/cli/hello?nonce=...`: public identity proof for the `ppm` CLI before it sends the
//! auth token (`src/server/routes/cli-hello.ts`, `cli-hello-proof.ts`, `cli-hello-request-guard.ts`).
use crate::{
    api::{ok, Failure},
    Server,
};
use axum::{
    extract::{ConnectInfo, OriginalUri, Query, State},
    http::{header, Extensions, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
};

const VERSION: &str = "0.26.48";
const PROXY_HEADERS: [&str; 5] = ["forwarded", "via", "x-real-ip", "true-client-ip", "cdn-loop"];
const PROXY_PREFIXES: [&str; 3] = ["x-forwarded-", "cf-", "tailscale-"];
const BROWSER_PREFIXES: [&str; 1] = ["sec-fetch-"];

async fn unmatched(
    State(s): State<Server>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let authed = s.token.is(
        headers
            .get("Authorization")
            .and_then(|x| x.to_str().ok())
            .and_then(|x| x.strip_prefix("Bearer ")),
    );
    if !authed {
        return with_null_origin(Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response());
    }
    with_null_origin(crate::static_files::unmatched_for(&s, &method, &uri, &headers).await)
}

pub fn routes() -> Router<Server> {
    let cli = Router::new()
        .route("/hello", get(hello).fallback(unmatched))
        .route("/", axum::routing::any(unmatched))
        .route("/{*rest}", axum::routing::any(unmatched))
        .fallback(unmatched)
        .method_not_allowed_fallback(unmatched);
    Router::new()
        .nest("/api/cli", cli)
        .route("/api/cli/", axum::routing::any(unmatched))
}

fn with_null_origin(mut res: Response) -> Response {
    res.headers_mut()
        .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("null"));
    res
}

fn err_response(status: StatusCode, msg: &str) -> Response {
    with_null_origin((status, Json(json!({"ok": false, "error": msg}))).into_response())
}

pub(crate) fn valid_nonce(nonce: &str) -> bool {
    (16..=128).contains(&nonce.len())
        && nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub(crate) fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

pub(crate) fn cli_hello_refusal(headers: &HeaderMap, peer: Option<IpAddr>) -> Option<&'static str> {
    let names: Vec<String> = headers.keys().map(|k| k.as_str().to_ascii_lowercase()).collect();
    if names.iter().any(|n| n == "origin" || BROWSER_PREFIXES.iter().any(|p| n.starts_with(p))) {
        return Some("Answered only to the ppm command line, not to a web page");
    }
    if names.iter().any(|n| {
        PROXY_HEADERS.contains(&n.as_str()) || PROXY_PREFIXES.iter().any(|p| n.starts_with(p))
    }) {
        return Some("Answered only to a direct request from this machine, not through a tunnel or proxy");
    }
    if !peer.is_some_and(is_loopback_ip) {
        return Some("Answered only to a request from this machine");
    }
    None
}

pub(crate) fn hello_proof(token: &str, nonce: &str, instance_id: &str, port: u16) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(token.as_bytes()).expect("HMAC accepts any key size");
    mac.update(format!("{nonce}|{instance_id}|{port}").as_bytes());
    let bytes = mac.finalize().into_bytes();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

async fn hello(
    State(s): State<Server>,
    ext: Extensions,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let peer = ext.get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip());
    if let Some(refusal) = cli_hello_refusal(&headers, peer) {
        return err_response(StatusCode::FORBIDDEN, refusal);
    }
    let nonce = q.get("nonce").map(String::as_str).unwrap_or("");
    if !valid_nonce(nonce) {
        return err_response(
            StatusCode::BAD_REQUEST,
            "nonce must be 16-128 characters of [A-Za-z0-9_-]",
        );
    }
    if s.port == 0 {
        return err_response(
            StatusCode::FORBIDDEN,
            "This server cannot tell which port it answers on",
        );
    }
    let token = s.token.get();
    let proof = hello_proof(&token, nonce, &s.instance_id, s.port);
    with_null_origin(
        ok(json!({
            "instanceId": s.instance_id,
            "dbFile": "ppm-rs.db",
            "version": VERSION,
            "proof": proof,
        }))
        .into_response(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn nonce_validation_matches_regex() {
        assert!(!valid_nonce(""));
        assert!(!valid_nonce("short_15_chars_"));
        assert!(valid_nonce("valid_16_chars__"));
        assert!(valid_nonce(&"A".repeat(128)));
        assert!(!valid_nonce(&"A".repeat(129)));
        assert!(!valid_nonce("valid_chars_but space"));
        assert!(!valid_nonce("valid_chars_but/slash"));
    }

    #[test]
    fn refusal_checks_browser_proxy_and_peer() {
        let lo = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let mut h = HeaderMap::new();
        assert_eq!(cli_hello_refusal(&h, lo), None);
        assert!(cli_hello_refusal(&h, Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)))).is_some());
        assert_eq!(cli_hello_refusal(&h, Some(IpAddr::V6(Ipv6Addr::LOCALHOST))), None);
        assert_eq!(
            cli_hello_refusal(&h, Some(IpAddr::V6(Ipv4Addr::new(127, 0, 0, 2).to_ipv6_mapped()))),
            None
        );

        h.insert("origin", HeaderValue::from_static("http://evil.test"));
        assert_eq!(
            cli_hello_refusal(&h, lo),
            Some("Answered only to the ppm command line, not to a web page")
        );

        let mut h2 = HeaderMap::new();
        h2.insert("sec-fetch-mode", HeaderValue::from_static("cors"));
        assert_eq!(
            cli_hello_refusal(&h2, lo),
            Some("Answered only to the ppm command line, not to a web page")
        );

        let mut h3 = HeaderMap::new();
        h3.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4"));
        assert_eq!(
            cli_hello_refusal(&h3, lo),
            Some("Answered only to a direct request from this machine, not through a tunnel or proxy")
        );

        let mut h4 = HeaderMap::new();
        h4.insert("cf-ray", HeaderValue::from_static("abc"));
        assert_eq!(
            cli_hello_refusal(&h4, lo),
            Some("Answered only to a direct request from this machine, not through a tunnel or proxy")
        );
    }

    #[test]
    fn proof_matches_hmac_sha256_hex() {
        let p = hello_proof("secret-token", "0123456789abcdef", "inst-1", 8303);
        assert_eq!(p.len(), 64);
        assert!(p.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(p, hello_proof("secret-token", "0123456789abcdef", "inst-1", 8303));
        assert_ne!(p, hello_proof("secret-token", "0123456789abcdef", "inst-1", 8305));
    }
}
