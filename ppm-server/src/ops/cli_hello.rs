//! `GET /api/cli/hello?nonce=...`: public identity proof for the `ppm` CLI before it sends the
//! auth token (`src/server/routes/cli-hello.ts`, `cli-hello-proof.ts`, `cli-hello-request-guard.ts`).
use crate::{
    api::{ok, Failure},
    ops::upgrade::VERSION,
    Server,
};
use axum::{
    extract::{ConnectInfo, OriginalUri, Query, State},
    http::{header, Extensions, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;
use sha2::Sha256;
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Mutex, OnceLock},
};
use subtle::ConstantTimeEq;

const PROXY_HEADERS: [&str; 5] = ["forwarded", "via", "x-real-ip", "true-client-ip", "cdn-loop"];
const PROXY_PREFIXES: [&str; 3] = ["x-forwarded-", "cf-", "tailscale-"];
const BROWSER_PREFIXES: [&str; 1] = ["sec-fetch-"];

static EDGE_FORWARDED_PORTS: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();

fn edge_ports() -> &'static Mutex<HashSet<u16>> {
    EDGE_FORWARDED_PORTS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Marks a server port whose traffic is relayed raw from the supervisor edge forwarder.
/// `/api/cli/hello` is refused on marked ports (fail-closed) and answered only on a dedicated
/// loopback-only hello listener.
pub(crate) fn mark_edge_forwarded_port(port: u16) {
    if port > 0 {
        if let Ok(mut g) = edge_ports().lock() {
            g.insert(port);
        }
    }
}

pub(crate) fn is_edge_forwarded_port(port: u16) -> bool {
    port > 0 && edge_ports().lock().is_ok_and(|g| g.contains(&port))
}

/// Forgets one marked port. Tests mark ports they hold bound (so no other test gets the same number) and forget only
/// their own: clearing the whole set raced with tests running beside them (ppm/114).
#[cfg(test)]
pub(crate) fn unmark_edge_forwarded_port(port: u16) {
    if let Ok(mut g) = edge_ports().lock() {
        g.remove(&port);
    }
}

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

pub(crate) fn new_hello_nonce() -> String {
    let mut bytes = [0u8; 24];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("OS CSPRNG unavailable");
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

pub(crate) fn cli_hello_refusal_for_port(
    headers: &HeaderMap,
    peer: Option<IpAddr>,
    arrival_port: Option<u16>,
) -> Option<&'static str> {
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
    if arrival_port.is_some_and(is_edge_forwarded_port) {
        return Some("Not answered on the port the network reaches; the ppm command line asks this server's own loopback port");
    }
    None
}

#[cfg(test)]
pub(crate) fn cli_hello_refusal(headers: &HeaderMap, peer: Option<IpAddr>) -> Option<&'static str> {
    cli_hello_refusal_for_port(headers, peer, None)
}

pub(crate) fn hello_proof(token: &str, nonce: &str, instance_id: &str, port: u16) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(token.as_bytes()).expect("HMAC accepts any key size");
    mac.update(format!("{nonce}|{instance_id}|{port}").as_bytes());
    let bytes = mac.finalize().into_bytes();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn hello_proof_matches(
    token: &str,
    nonce: &str,
    instance_id: &str,
    port: u16,
    proof: &str,
) -> bool {
    if !valid_nonce(nonce) || proof.is_empty() {
        return false;
    }
    let expected = hello_proof(token, nonce, instance_id, port);
    expected.len() == proof.len() && bool::from(expected.as_bytes().ct_eq(proof.as_bytes()))
}

fn hello_reply(
    s: &Server,
    ext: &Extensions,
    headers: &HeaderMap,
    q: &HashMap<String, String>,
    proof_port_override: Option<u16>,
    arrival_port_override: Option<u16>,
) -> Response {
    let peer = ext.get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip());
    let arrival_port = arrival_port_override.or_else(|| (s.port > 0).then_some(s.port));
    if let Some(refusal) = cli_hello_refusal_for_port(headers, peer, arrival_port) {
        return err_response(StatusCode::FORBIDDEN, refusal);
    }
    let nonce = q.get("nonce").map(String::as_str).unwrap_or("");
    if !valid_nonce(nonce) {
        return err_response(
            StatusCode::BAD_REQUEST,
            "nonce must be 16-128 characters of [A-Za-z0-9_-]",
        );
    }
    let proof_port = proof_port_override.unwrap_or(s.port);
    if proof_port == 0 {
        return err_response(
            StatusCode::FORBIDDEN,
            "This server cannot tell which port it answers on",
        );
    }
    // A CLI in an AI chat's shell holds that chat's token, never the user's: it names the token (`chat=`), and the proof
    // is signed with it, so the CLI hands its token only to the server that gave it out. An unknown name gets no proof
    // at all rather than a proof with the user's token, which that CLI could not check.
    let token = match q.get("chat") {
        Some(id) => match s.chat_cli_tokens.hello_key(id) {
            Some(token) => token,
            None => {
                return err_response(
                    StatusCode::FORBIDDEN,
                    "This PPM holds no such chat token: the chat was deleted, or PPM restarted after it started",
                )
            }
        },
        None => s.token.get(),
    };
    let proof = hello_proof(&token, nonce, &s.instance_id, proof_port);
    with_null_origin(
        ok(json!({
            "instanceId": s.instance_id,
            "dbFile": s.db_file,
            "version": VERSION,
            "proof": proof,
        }))
        .into_response(),
    )
}

async fn hello(
    State(s): State<Server>,
    ext: Extensions,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    hello_reply(&s, &ext, &headers, &q, None, None)
}

/// Starts the dedicated loopback-only `/api/cli/hello` listener for a supervised server
/// (`b22b8718:src/server/cli-hello-listener.ts`).
///
/// Marks `main_port` as edge-forwarded first so the main port fails closed even if binding the
/// dedicated listener fails. The proof signed by the dedicated listener covers `main_port`.
pub(crate) async fn start_cli_hello_listener(server: Server, main_port: u16) -> Option<u16> {
    mark_edge_forwarded_port(main_port);
    let listener = match tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
        Ok(l) => l,
        Err(e) => {
            log_error!("serve", "Could not open the CLI's identity-check listener: {e}");
            return None;
        }
    };
    let hello_port = match listener.local_addr() {
        Ok(addr) if addr.port() > 0 => addr.port(),
        _ => return None,
    };

    let hello_handler = move |State(s): State<Server>,
                              ext: Extensions,
                              headers: HeaderMap,
                              Query(q): Query<HashMap<String, String>>| async move {
        hello_reply(&s, &ext, &headers, &q, Some(main_port), Some(hello_port))
    };
    let not_found = || async {
        with_null_origin((StatusCode::NOT_FOUND, "404 Not Found").into_response())
    };
    let app = Router::new()
        .route("/api/cli/hello", get(hello_handler))
        .fallback(not_found)
        .method_not_allowed_fallback(not_found)
        .with_state(server);

    tokio::spawn(async move {
        #[cfg(windows)]
        {
            use axum::serve::ListenerExt;
            let listener = listener.tap_io(|stream| {
                crate::storage::platform_win::clear_socket_inherit(stream);
            });
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        }
        #[cfg(not(windows))]
        {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        }
    });

    Some(hello_port)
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
        let generated = new_hello_nonce();
        assert!(valid_nonce(&generated));
        assert_ne!(generated, new_hello_nonce());
    }

    #[test]
    fn refusal_checks_browser_proxy_peer_and_edge_port() {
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

        // Edge-forwarded port check, on two ports held bound so no test running beside this one uses them.
        let held = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let other = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (port, other_port) = (held.local_addr().unwrap().port(), other.local_addr().unwrap().port());
        let empty = HeaderMap::new();
        assert_eq!(cli_hello_refusal_for_port(&empty, lo, Some(port)), None);
        mark_edge_forwarded_port(port);
        assert_eq!(
            cli_hello_refusal_for_port(&empty, lo, Some(port)),
            Some("Not answered on the port the network reaches; the ppm command line asks this server's own loopback port")
        );
        assert_eq!(cli_hello_refusal_for_port(&empty, lo, Some(other_port)), None);
        unmark_edge_forwarded_port(port);
    }

    #[test]
    fn proof_matches_hmac_sha256_hex() {
        let p = hello_proof("secret-token", "0123456789abcdef", "inst-1", 8303);
        assert_eq!(p.len(), 64);
        assert!(p.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert!(hello_proof_matches("secret-token", "0123456789abcdef", "inst-1", 8303, &p));
        assert!(!hello_proof_matches("secret-token", "0123456789abcdef", "inst-1", 8305, &p));
        assert!(!hello_proof_matches("wrong-token", "0123456789abcdef", "inst-1", 8303, &p));
        assert!(!hello_proof_matches("secret-token", "short", "inst-1", 8303, &p));
    }

    #[tokio::test]
    async fn dedicated_hello_listener_signs_main_port_while_main_port_is_marked() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = crate::test_server(dir.path());
        // A port held bound for the whole test, so no test beside it marks or forgets the same number (ppm/114).
        let main_listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let main_port = main_listener.local_addr().unwrap().port();
        s.port = main_port;
        let hello_port = start_cli_hello_listener(s.clone(), main_port)
            .await
            .expect("hello listener should bind");
        assert_ne!(hello_port, main_port);
        assert!(is_edge_forwarded_port(main_port));
        assert!(!is_edge_forwarded_port(hello_port));

        let target = crate::cli::http_loopback::parse_loopback_url(&format!(
            "http://127.0.0.1:{hello_port}"
        ))
        .unwrap();
        let nonce = new_hello_nonce();
        let reply = crate::cli::http_loopback::request(
            &target,
            "GET",
            &format!("/api/cli/hello?nonce={nonce}"),
            &[],
            None,
            std::time::Duration::from_secs(5),
        )
        .await
        .expect("hello listener answers");
        assert_eq!(reply.status, 200);
        assert_eq!(
            reply.headers.get("access-control-allow-origin").map(String::as_str),
            Some("null")
        );
        let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["dbFile"], "ppm-rs.db");
        assert_eq!(body["data"]["instanceId"], s.instance_id);
        let proof = body["data"]["proof"].as_str().unwrap();
        assert!(hello_proof_matches(
            &s.token.get(),
            &nonce,
            &s.instance_id,
            main_port,
            proof
        ));
        assert!(!hello_proof_matches(
            &s.token.get(),
            &nonce,
            &s.instance_id,
            hello_port,
            proof
        ));

        // Non-hello path on the dedicated listener returns 404.
        let other = crate::cli::http_loopback::request(
            &target,
            "GET",
            "/api/health",
            &[],
            None,
            std::time::Duration::from_secs(5),
        )
        .await
        .expect("other path answers 404");
        assert_eq!(other.status, 404);
        unmark_edge_forwarded_port(main_port);
        drop(main_listener);
    }
}
