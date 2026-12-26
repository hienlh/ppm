//! The `ppm` CLI in an AI chat's shell: it presents the chat's token, never reads the user's, never falls back to it or
//! to the database, and refuses the socket commands and the token doors. Run against a real hello listener (the proof
//! signed with the chat token) and a stand-in API that records what it was sent.

use super::*;
use crate::{
    cli::{
        client::{CliClient, ClientError, AUTH_TABLE_READS},
        direct,
    },
    ops::{
        cli_hello::{start_cli_hello_listener, unmark_edge_forwarded_port},
        endpoint_file::{publish_server_endpoint_for_pid, EndpointGuard, PublishEndpointInfo},
        upgrade::VERSION,
    },
};
use axum::{
    extract::OriginalUri,
    http::{HeaderMap, StatusCode},
    routing::any,
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(5);
const ROUTE_REFUSAL: &str = crate::chat_cli_token_routes::ROUTE_REFUSAL;

/// `(path, Authorization, X-PPM-AI-Chat)` of every request the stand-in API received.
type Calls = Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>>;

/// A scratch PPM: the real hello listener of a test server (whose database holds the user's token) in front of an API
/// that answers `…/refused` with a 403, `…/unauthorized` with a 401 and anything else with `{"seen": true}`.
struct FakePpm {
    server: crate::Server,
    port: u16,
    calls: Calls,
    handle: tokio::task::JoinHandle<()>,
    _endpoint: EndpointGuard,
    _home: tempfile::TempDir,
}

impl Drop for FakePpm {
    fn drop(&mut self) {
        self.handle.abort();
        // The hello listener marked the port; a later test bound to the same number must not find it marked.
        unmark_edge_forwarded_port(self.port);
    }
}

fn answer(path: &str) -> (StatusCode, Json<Value>) {
    if path.ends_with("/refused") {
        (StatusCode::FORBIDDEN, Json(json!({"ok": false, "error": ROUTE_REFUSAL})))
    } else if path.ends_with("/unauthorized") {
        (StatusCode::UNAUTHORIZED, Json(json!({"ok": false, "error": "Unauthorized"})))
    } else {
        (StatusCode::OK, Json(json!({"ok": true, "data": {"seen": true}})))
    }
}

async fn fake_ppm() -> FakePpm {
    let home = tempfile::tempdir().unwrap();
    let server = crate::test_server(home.path());
    // The user's token sits in the scratch database, readable: a chat's CLI must still not read it.
    crate::storage::open_known(&server.home, Some(server.db_id))
        .unwrap()
        .execute("UPDATE auth SET token = 'test-token'", [])
        .unwrap();
    let calls: Calls = Arc::default();
    let rec = calls.clone();
    let app = Router::new().fallback(any(move |uri: OriginalUri, headers: HeaderMap| {
        let rec = rec.clone();
        async move {
            let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
            let path = uri.0.path().to_owned();
            rec.lock().unwrap().push((path.clone(), header("authorization"), header("x-ppm-ai-chat")));
            answer(&path)
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hello_port = start_cli_hello_listener(server.clone(), port).await.expect("hello listener");
    let endpoint = publish_server_endpoint_for_pid(
        &server.home,
        std::process::id(),
        &PublishEndpointInfo {
            port,
            host: "127.0.0.1",
            db_file: "ppm-rs.db",
            version: VERSION,
            instance_id: &server.instance_id,
            hello_port: Some(hello_port),
        },
    )
    .unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    FakePpm { server, port, calls, handle, _endpoint: endpoint, _home: home }
}

fn ctx(home: &Path, instance: Option<&str>) -> CliContext {
    CliContext {
        home: home.to_path_buf(),
        profile: None,
        db_file: "ppm-rs.db".into(),
        db_path: home.join("ppm-rs.db"),
        strict_instance: instance.map(str::to_owned),
    }
}

fn auth_reads() -> usize {
    AUTH_TABLE_READS.with(|n| n.get())
}

#[tokio::test]
async fn cli_in_ai_chat_sends_chat_token_and_never_reads_auth_table() {
    let fake = fake_ppm().await;
    let held = fake.server.chat_cli_tokens.open("chat-1", "demo");
    AUTH_TABLE_READS.with(|n| n.set(0));

    let mut chat = CliClient::with_chat_token(ctx(&fake.server.home, Some(fake.server.instance_id.as_str())), Some(held.token().to_owned()));
    assert_eq!(chat.request("GET", "/extensions", None, WAIT).await.unwrap(), json!({"seen": true}));
    assert_eq!(auth_reads(), 0, "the chat's CLI read the user's token");

    // The user's terminal against the same server: the token read from the database, as before.
    let mut user = CliClient::with_chat_token(ctx(&fake.server.home, Some(fake.server.instance_id.as_str())), None);
    assert_eq!(user.request("GET", "/extensions", None, WAIT).await.unwrap(), json!({"seen": true}));
    assert_eq!(auth_reads(), 1);

    let calls = fake.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let chat_bearer = format!("Bearer {}", held.token());
    assert_eq!(calls[0].0, "/api/extensions");
    assert_eq!(calls[0].1.as_deref(), Some(chat_bearer.as_str()));
    assert_eq!(calls[0].2.as_deref(), Some("1"), "a chat's request says it is one");
    assert_eq!(calls[1].1.as_deref(), Some("Bearer test-token"));
}

#[tokio::test]
async fn cli_in_ai_chat_does_not_fall_back_to_auth_on_refusal() {
    let fake = fake_ppm().await;
    let held = fake.server.chat_cli_tokens.open("chat-1", "demo");
    AUTH_TABLE_READS.with(|n| n.set(0));
    let mut chat = CliClient::with_chat_token(ctx(&fake.server.home, Some(fake.server.instance_id.as_str())), Some(held.token().to_owned()));

    // A 403 is the server's own answer, word for word.
    let refused = chat.request("GET", "/x/refused", None, WAIT).await.unwrap_err();
    assert!(matches!(refused, ClientError::ServerHttp(ref m) if m == ROUTE_REFUSAL), "{refused}");
    // A 401 says the chat's token was turned away, and nothing else is tried.
    let unauthorized = chat.request("GET", "/x/unauthorized", None, WAIT).await.unwrap_err();
    assert!(
        matches!(unauthorized, ClientError::ServerRefused(ref m) if m.contains("did not accept this chat's token") && m.contains("Unauthorized")),
        "{unauthorized}"
    );
    let chat_bearer = format!("Bearer {}", held.token());
    {
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.len(), 2, "one request each, no second try: {calls:?}");
        assert!(calls.iter().all(|c| c.1.as_deref() == Some(chat_bearer.as_str())), "{calls:?}");
    }

    // A revoked token gets no hello proof, so nothing at all is sent.
    fake.server.chat_cli_tokens.revoke("chat-1");
    let mut revoked = CliClient::with_chat_token(ctx(&fake.server.home, Some(fake.server.instance_id.as_str())), Some(held.token().to_owned()));
    let err = revoked.request("GET", "/extensions", None, WAIT).await.unwrap_err();
    assert!(matches!(err, ClientError::ServerRefused(ref m) if m.contains("did not prove it holds this chat's PPM token")), "{err}");
    assert_eq!(fake.calls.lock().unwrap().len(), 2);
    assert_eq!(auth_reads(), 0);
}

#[tokio::test]
async fn a_chat_cli_with_no_server_never_works_on_the_database() {
    let dir = tempfile::tempdir().unwrap();
    crate::storage::open(dir.path()).unwrap();
    AUTH_TABLE_READS.with(|n| n.set(0));
    let mut chat = CliClient::with_chat_token(ctx(dir.path(), None), Some("chat-token".into()));
    // With the user's token no server means `ServerDown`, and `request_with_fallback` runs the route on the database
    // itself; a chat's CLI is refused instead, so nothing runs past the server's limits on its token.
    let err = direct::request_with_fallback(&mut chat, "GET", "/projects", None, WAIT).await.unwrap_err();
    assert!(matches!(err, ClientError::ServerRefused(ref m) if m.contains("nothing was written directly")), "{err}");
    assert_eq!(auth_reads(), 0);
}

#[test]
fn a_chat_cli_never_opens_the_database() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ppm-rs.db"), b"not a sqlite database").unwrap();
    let c = ctx(dir.path(), None);
    assert_eq!(credential_for(&c, Some("chat-token"), false).unwrap(), (CliBearer::Chat("chat-token".into()), 0));
    assert_eq!(credential_for(&c, Some("chat-token"), true).unwrap(), (CliBearer::Chat("chat-token".into()), 0));
    let err = credential_for(&c, None, false).unwrap_err();
    assert!(err.contains("Failed to read"), "the user's path does open it: {err}");

    let chat = CliBearer::Chat("t".into());
    assert_eq!((chat.header_token(), chat.hello_token(), chat.is_chat()), (Some("t"), "t", true));
    let off = CliBearer::User { token: "u".into(), auth_enabled: false };
    assert_eq!((off.header_token(), off.hello_token(), off.is_chat()), (None, "u", false));
}

/// A shell still marked as an AI chat's whose chat token was dropped (`env -u`), or that was never given one, is refused
/// before anything is read or sent: it never falls back to the user's token, even with a server and a readable `auth`.
#[tokio::test]
async fn cli_marked_ai_chat_without_token_never_reads_auth() {
    let fake = fake_ppm().await;
    AUTH_TABLE_READS.with(|n| n.set(0));
    let c = || ctx(&fake.server.home, Some(fake.server.instance_id.as_str()));

    assert_eq!(credential_for(&c(), None, true).unwrap_err(), NO_CHAT_TOKEN_REFUSAL);
    for blank in [None, Some(String::new())] {
        let mut marked = CliClient::with_marks(c(), blank, true);
        let err = marked.request("GET", "/extensions", None, WAIT).await.unwrap_err();
        assert!(matches!(err, ClientError::ServerRefused(ref m) if m == NO_CHAT_TOKEN_REFUSAL), "{err}");
        // No server means a refusal too, never the database run in-process.
        let mut down = CliClient::with_marks(ctx(&fake.server.home, None), None, true);
        let err = direct::request_with_fallback(&mut down, "GET", "/projects", None, WAIT).await.unwrap_err();
        assert!(matches!(err, ClientError::ServerRefused(ref m) if m == NO_CHAT_TOKEN_REFUSAL), "{err}");
    }
    assert_eq!(auth_reads(), 0, "a marked chat's CLI read the user's token");
    assert!(fake.calls.lock().unwrap().is_empty(), "nothing is sent");
    assert!(NO_CHAT_TOKEN_REFUSAL.contains("PPM tools") && NO_CHAT_TOKEN_REFUSAL.contains("ask the user"));

    // The user's terminal (no mark) still reads its token and is served.
    let mut user = CliClient::with_marks(c(), None, false);
    assert_eq!(user.request("GET", "/extensions", None, WAIT).await.unwrap(), json!({"seen": true}));
    assert_eq!(auth_reads(), 1);
}

#[tokio::test]
async fn socket_commands_refuse_in_ai_chat() {
    let dir = tempfile::tempdir().unwrap();
    let mut chat = CliClient::with_chat_token(ctx(dir.path(), None), Some("chat-token".into()));
    assert_eq!(chat.socket_refusal(), Some(SOCKET_REFUSAL));
    // `ppm chat send`, `resume` and `stop` open the socket through `socket_endpoint`: refused before anything is asked.
    let err = chat.socket_endpoint().await.err().expect("a chat client is refused the socket");
    assert!(matches!(err, ClientError::ServerRefused(ref m) if m == SOCKET_REFUSAL), "{err}");
    for tool in ["send_to_session", "create_session", "session_status"] {
        assert!(SOCKET_REFUSAL.contains(tool), "{tool}");
    }
    assert_eq!(CliClient::with_chat_token(ctx(dir.path(), None), None).socket_refusal(), None);
    assert_eq!(CliClient::with_chat_token(ctx(dir.path(), None), Some(String::new())).socket_refusal(), None);
}

#[test]
fn dev_door_token_refused_in_ai_chat() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        AiShellMarks::from_lookup(move |k| pairs.iter().find(|(name, _)| *name == k).map(|(_, v)| (*v).to_owned()))
    };
    for marks in [env(&[("PPM_AI_CHAT", "1")]), env(&[("PPM_CHAT_TOKEN", "tok")]), env(&[("PPM_AI_CHAT", "1"), ("PPM_CHAT_TOKEN", "tok")])] {
        assert!(marks.in_ai_chat(), "{marks:?}");
        assert_eq!(dev_door_refusal("token", marks), Some(ACCESS_TOKEN_REFUSAL));
        assert_eq!(dev_door_refusal("check-claude", marks), None, "that door shows no token");
    }
    // The user's own terminal: still allowed.
    for marks in [env(&[]), env(&[("PPM_AI_CHAT", "0")]), env(&[("PPM_CHAT_TOKEN", "  ")])] {
        assert!(!marks.in_ai_chat(), "{marks:?}");
        assert_eq!(dev_door_refusal("token", marks), None);
    }
    assert_eq!(chat_token_in(|_| Some(" tok \n".into())), Some("tok".into()));
}
