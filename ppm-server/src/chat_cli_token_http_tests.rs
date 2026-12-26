//! What a chat token reaches over HTTP and sockets: every route behind `api::protect`, every route outside it, every
//! socket, another project, and a deleted chat.

use super::ROUTES;
use crate::chat_cli_token::ChatCliToken;
use axum::{
    body::{to_bytes, Body},
    http::{Method, Request, StatusCode},
    Router,
};
use std::time::Duration;
use tower::ServiceExt;

const PROJECT: &str = "demo";
const METHODS: [Method; 5] = [Method::GET, Method::POST, Method::PUT, Method::PATCH, Method::DELETE];

/// Every pattern `protected_routes` registers, read from axum's own `Debug` of the router (each route id with its
/// path), so a route added anywhere behind `api::protect` is checked without being listed here.
fn protected_patterns(server: &crate::Server) -> Vec<String> {
    let shown = format!("{:?}", crate::protected_routes(server));
    let at = shown.find("fallback_router:").expect("axum's Router Debug names its fallback router");
    let id_and_path = regex::Regex::new(r#"RouteId\(\d+\): "([^"]*)""#).unwrap();
    let mut out: Vec<String> = id_and_path.captures_iter(&shown[..at]).map(|c| c[1].to_owned()).collect();
    out.sort();
    out.dedup();
    assert!(out.len() > 300 && out.iter().any(|p| p == "/api/extensions"), "axum's Debug no longer lists the routes: {} read", out.len());
    out
}

/// A request path for `pattern`: project parameters name `project`, any other parameter `x`.
fn concrete(pattern: &str, project: &str) -> String {
    let segment = |seg: &str| -> String {
        match seg.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
            Some("name" | "project") => project.to_owned(),
            Some(_) => "x".to_owned(),
            None => seg.to_owned(),
        }
    };
    pattern.split('/').map(segment).collect::<Vec<_>>().join("/")
}

async fn send(app: &Router, method: Method, uri: &str, bearer: Option<&str>) -> (StatusCode, String) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(token) = bearer {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let res = tokio::time::timeout(Duration::from_secs(30), app.clone().oneshot(req.body(Body::empty()).unwrap()))
        .await
        .unwrap_or_else(|_| panic!("{uri} did not answer"))
        .unwrap();
    let status = res.status();
    let body = to_bytes(res.into_body(), 4 * 1024 * 1024).await.unwrap_or_default();
    (status, String::from_utf8_lossy(&body).into_owned())
}

fn app_with_chat(dir: &std::path::Path) -> (crate::Server, Router, ChatCliToken) {
    let server = crate::test_server(dir);
    let held = server.chat_cli_tokens.open("chat-1", PROJECT);
    let app = crate::build_app(server.clone(), "test-instance".into(), false);
    (server, app, held)
}

#[tokio::test]
async fn chat_token_reaches_only_its_routes() {
    let dir = tempfile::tempdir().unwrap();
    let (server, app, held) = app_with_chat(dir.path());
    let patterns = protected_patterns(&server);
    for (method, pattern) in ROUTES {
        assert!(patterns.iter().any(|p| p.as_str() == *pattern), "{method} {pattern} is listed for chats but no route has that pattern");
    }
    let mut wrong = Vec::new();
    for pattern in &patterns {
        let uri = concrete(pattern, PROJECT);
        for method in METHODS {
            let listed = ROUTES.iter().any(|(m, p)| *m == method.as_str() && *p == pattern.as_str());
            let (status, body) = send(&app, method.clone(), &uri, Some(held.token())).await;
            let right = if listed { status != StatusCode::FORBIDDEN && status != StatusCode::UNAUTHORIZED } else { status == StatusCode::FORBIDDEN };
            if !right {
                wrong.push(format!("{method} {uri} ({pattern}, listed={listed}): {status} {}", body.chars().take(160).collect::<String>()));
            }
        }
    }
    assert!(wrong.is_empty(), "a chat token reached the wrong routes:\n{}", wrong.join("\n"));
    // The user's own token is untouched, and no token at all is still refused.
    assert_eq!(send(&app, Method::GET, "/api/auth/check", Some("test-token")).await.0, StatusCode::OK);
    assert_eq!(send(&app, Method::GET, "/api/auth/check", None).await.0, StatusCode::UNAUTHORIZED);
}

/// The routes `build_app` adds outside `api::protect`. None takes a chat token: each MCP endpoint takes only its own
/// per-session token, the previews and the callback their own token or the user's, the sockets only the user's
/// (`ws_guard`, see the test below), and the rest answer without any token. A route added there fails this test until it
/// is listed here with its reason.
const OUTSIDE_PROTECT: &[&str] = &[
    // MCP endpoints: their own per-session tokens.
    "/api/assistant-mcp", "/api/sessions-mcp", "/api/design-mcp", "/api/db-tools-mcp", "/api/tab-tools-mcp", "/api/specs-mcp", "/api/ext-mcp",
    // A preview's own token, or the user's (`api_unmatched_with_auth`).
    "/api/mcp-auth/callback", "/api/design-preview/content/{token}/{*asset}", "/api/html-preview/content/{token}/{*asset}",
    // Public: that the server runs, its version.
    "/api/health", "/api/info",
    // Sockets: the user's token only.
    "/ws/health", "/ws/project/{project}/terminal/{id}", "/ws/project/{project}/group/{id}", "/ws/project/{project}/chat/{id}",
    "/ws/project/{name}/lsp", "/ws/extensions", "/ws/web-browser", "/ws/android", "/ws/remote-desktop", "/ws/console-host-relay", "/ws/global",
    // Share pages (share codes), the API proxy (its own key), the CLI hello (a proof made with the user's token).
    "design_share::routes", "proxy::routes", "ops::cli_hello::routes",
];

#[test]
fn every_route_outside_protect_is_accounted_for() {
    let src = include_str!("main.rs");
    let start = src.find("let app = protected").expect("build_app adds its routes to the protected ones");
    let end = start + src[start..].find(".with_state(state);").expect("build_app ends its router with its state");
    let block = &src[start..end];
    let routes = regex::Regex::new(r#"\.route\(\s*"([^"]+)""#).unwrap();
    let merges = regex::Regex::new(r"\.merge\(([a-z_:]+)\(\)\)").unwrap();
    let mut found: Vec<String> = routes.captures_iter(block).chain(merges.captures_iter(block)).map(|c| c[1].to_owned()).collect();
    let mut listed: Vec<String> = OUTSIDE_PROTECT.iter().map(|s| (*s).to_owned()).collect();
    found.sort();
    listed.sort();
    assert_eq!(found, listed);
}

/// A real HTTP/1.1 upgrade over TCP; the status line is what a client's handshake sees.
async fn handshake(addr: std::net::SocketAddr, uri: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "GET {uri} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    tcp.write_all(request.as_bytes()).await.unwrap();
    let mut seen = Vec::new();
    let mut chunk = [0u8; 512];
    while !seen.windows(2).any(|w| w == b"\r\n") {
        let n = tcp.read(&mut chunk).await.unwrap();
        assert!(n > 0, "closed before a status line: {uri}");
        seen.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8_lossy(&seen).lines().next().unwrap().to_owned()
}

#[tokio::test]
async fn chat_token_cannot_open_any_socket() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, app, held) = app_with_chat(dir.path());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for path in ["/ws/global", "/ws/project/demo/chat/chat-1", "/ws/project/demo/terminal/1", "/ws/project/demo/lsp", "/ws/project/demo/group/1", "/ws/extensions"] {
        let line = handshake(addr, &format!("{path}?token={}", held.token())).await;
        assert_eq!(line, "HTTP/1.1 401 Unauthorized", "{path}");
    }
    assert_eq!(handshake(addr, "/ws/global?token=test-token").await, "HTTP/1.1 101 Switching Protocols", "the user's token still opens it");
}

#[tokio::test]
async fn chat_token_cannot_reach_another_project() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, app, held) = app_with_chat(dir.path());
    for (method, pattern) in ROUTES.iter().filter(|(_, p)| p.contains("{name}")) {
        let method: Method = method.parse().unwrap();
        let (status, body) = send(&app, method.clone(), &concrete(pattern, "other"), Some(held.token())).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {pattern} in another project: {body}");
        assert!(body.contains("own project"), "{body}");
        let (status, body) = send(&app, method.clone(), &concrete(pattern, "other%20proj"), Some(held.token())).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {pattern}: {body}");
    }
}

#[tokio::test]
async fn chat_token_revoked_on_chat_delete() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let (server, app, held) = app_with_chat(&dir.path().join("home"));
    let path = proj.to_string_lossy().into_owned();
    crate::api::db(server.clone(), move |db| {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [path.as_str()])?;
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('chat-1','demo','New Chat','2026-12-26T00:00:00.000Z')", [])?;
        Ok(())
    })
    .await
    .map_err(|e| e.1)
    .unwrap();
    let token = held.token().to_owned();
    let gone = "/api/project/demo/chat/sessions/chat-1";
    assert_eq!(send(&app, Method::DELETE, gone, Some(token.as_str())).await.0, StatusCode::FORBIDDEN, "a chat cannot delete a chat");
    let before = send(&app, Method::GET, "/api/logs/issues", Some(token.as_str())).await.0;
    assert!(before != StatusCode::FORBIDDEN && before != StatusCode::UNAUTHORIZED, "{before}");
    let (status, body) = send(&app, Method::DELETE, gone, Some("test-token")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(server.chat_cli_tokens.resolve(&token), None, "the deleted chat's token still works");
    assert_eq!(send(&app, Method::GET, "/api/logs/issues", Some(token.as_str())).await.0, StatusCode::UNAUTHORIZED);
    // The process that carried it lets go later: nothing comes back.
    drop(held);
    assert_eq!(server.chat_cli_tokens.len(), 0);
}

