//! `/proxy/v1/messages` on a subscription (OAuth) account: a request with tools goes straight to Anthropic (here a
//! fake upstream on 127.0.0.1) with nothing run on this machine; one without tools still takes the plan-mode bridge.
use super::oauth_passthrough::*;
use super::upstream::on_rate_limit;
use crate::Server;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, Uri},
    response::Response,
};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const SUB_TOKEN: &str = "sk-ant-oat01-test-only-subscription";
const PROXY_KEY: &str = "ppm-proxy-test-key";

/// One request the fake upstream received.
#[derive(Clone)]
struct Seen {
    path: String,
    headers: HeaderMap,
    body: Bytes,
}

struct Upstream {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

/// A fake Anthropic that records each request and answers `status`, `body` and `headers`.
async fn fake_upstream(status: u16, body: &'static str, headers: &'static [(&'static str, &'static str)]) -> Upstream {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let app = axum::Router::new().fallback(move |uri: Uri, h: HeaderMap, b: Bytes| {
        let log = log.clone();
        async move {
            log.lock().unwrap().push(Seen { path: uri.path().to_string(), headers: h, body: b });
            let mut resp = Response::new(axum::body::Body::from(body));
            *resp.status_mut() = StatusCode::from_u16(status).unwrap();
            for &(name, value) in headers {
                resp.headers_mut().insert(name, HeaderValue::from_static(value));
            }
            resp
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Upstream { base, seen }
}

/// A raw HTTP upstream for what axum will not send: it reads the request, writes `head` then `body`, then keeps the
/// connection open (`hold`, a stalled Anthropic) or closes it (a body cut short of its Content-Length).
async fn raw_upstream(head: &'static str, body: Vec<u8>, hold: bool) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let body = body.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                // Drain the request: curl sends it at once; stop after a quiet moment.
                while let Ok(Ok(n)) = tokio::time::timeout(std::time::Duration::from_millis(300), sock.read(&mut buf)).await {
                    if n == 0 {
                        break;
                    }
                }
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.flush().await;
                if hold {
                    tokio::time::sleep(std::time::Duration::from_secs(120)).await;
                } else {
                    let _ = sock.shutdown().await;
                }
            });
        }
    });
    base
}

/// Waits up to 15 s for `done`, a place given back by the pump task.
async fn wait_until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..150 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("{what}");
}

const SSE_HEAD: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";

/// [`post`] with the idle limit shortened to `secs`.
async fn post_idle(s: &Server, base: &str, body: &str, secs: u64) -> Response {
    TEST_STREAM_IDLE_SECS.scope(secs, post(s, base, claude_code_headers(), body)).await
}

/// A server with the proxy on, a proxy key, one subscription account, and tool pass-through switched on.
fn setup() -> (tempfile::TempDir, Server) {
    setup_with_passthrough(true)
}

fn setup_with_passthrough(on: bool) -> (tempfile::TempDir, Server) {
    let tmp = tempfile::tempdir().unwrap();
    let s = crate::test_server(tmp.path().join("home"));
    {
        let db = s._db_anchor.lock().unwrap();
        db.execute("INSERT OR REPLACE INTO config(key, value) VALUES('proxy_enabled', 'true')", []).unwrap();
        db.execute("INSERT OR REPLACE INTO config(key, value) VALUES('proxy_auth_key', ?1)", [PROXY_KEY]).unwrap();
        if on {
            db.execute("INSERT OR REPLACE INTO config(key, value) VALUES(?1, 'true')", [TOOL_PASSTHROUGH_CONFIG_KEY]).unwrap();
        }
    }
    crate::accounts::seed_claude_account(&s, "acct-sub", SUB_TOKEN);
    (tmp, s)
}

/// Off (the default): a subscription tool request is refused with the switch named, and goes nowhere else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_switch_off_a_subscription_tool_request_is_refused_by_name() {
    let (_tmp, s) = setup_with_passthrough(false);
    let up = fake_upstream(200, SSE, &[("content-type", "text/event-stream")]).await;
    let resp = post(&s, &up.base, claude_code_headers(), TOOL_REQUEST).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let v: Value = serde_json::from_slice(&body_of(resp).await).unwrap();
    assert_eq!(v["error"]["type"], "permission_error");
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(msg.contains("proxy.oauth_tool_passthrough") && msg.contains("Settings → API Proxy"), "{msg}");
    assert!(up.seen.lock().unwrap().is_empty(), "nothing went upstream");
    assert!(!workspace(&s).exists(), "and no silent fallback to the plan-mode bridge");
    assert_eq!(s.proxy.passthrough_streams.load(Ordering::SeqCst), 0);
    // Switched on, the same request passes.
    s._db_anchor.lock().unwrap().execute("INSERT OR REPLACE INTO config(key, value) VALUES(?1, 'true')", [TOOL_PASSTHROUGH_CONFIG_KEY]).unwrap();
    let resp = post(&s, &up.base, claude_code_headers(), TOOL_REQUEST).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_of(resp).await, SSE.as_bytes());
    assert_eq!(up.seen.lock().unwrap().len(), 1);
}

/// What Claude Code sends with ANTHROPIC_BASE_URL on the proxy and the proxy key as its credential.
fn claude_code_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert("authorization", HeaderValue::from_str(&format!("Bearer {PROXY_KEY}")).unwrap());
    h.insert("x-api-key", HeaderValue::from_static(PROXY_KEY));
    h.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    // With a 1M-context beta, which the proxy drops.
    h.insert("anthropic-beta", HeaderValue::from_static("claude-code-20250219,context-1m-2025-08-07,interleaved-thinking-2025-05-14"));
    h.insert("user-agent", HeaderValue::from_static("claude-cli/2.1.0 (external, cli)"));
    h.insert("x-app", HeaderValue::from_static("cli"));
    h.insert("content-type", HeaderValue::from_static("application/json"));
    h
}

/// A Claude Code tool request, spaced and ordered oddly on purpose: it must reach upstream byte for byte.
const TOOL_REQUEST: &str = r#"{"model":"claude-sonnet-4-5",  "max_tokens":1024,"stream":true,
 "system":[{"type":"text","text":"You are Claude Code, Anthropic's official CLI for Claude."},{"type":"text","text":"Ünïcode ✓ é"}],
 "tools":[{"name":"Bash","description":"Run a command","input_schema":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}}],
 "messages":[{"role":"user","content":"list the files"}]}"#;

const SSE: &str = "event: message_start\ndata: {\"type\":\"message_start\"}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Bash\",\"input\":{}}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

async fn post(s: &Server, base: &str, headers: HeaderMap, body: &str) -> Response {
    TEST_UPSTREAM_BASE
        .scope(base.to_string(), super::post_messages(State(s.clone()), headers, Bytes::from(body.to_string())))
        .await
}

async fn body_of(resp: Response) -> Bytes {
    axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()
}

fn workspace(s: &Server) -> std::path::PathBuf {
    s.home.join("proxy-agent-workspace")
}

#[test]
fn a_tool_request_is_one_that_declares_tools_or_carries_a_tool_call() {
    assert!(is_tool_request(&json!({"tools": [{"name": "Bash"}], "messages": []})));
    let result_only = json!({"messages": [
        {"role": "assistant", "content": [{"type": "tool_use", "id": "t", "name": "Bash", "input": {}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t", "content": "ok"}]}
    ]});
    assert!(is_tool_request(&result_only), "a tool result without tools is still a tool client");
    assert!(!is_tool_request(&json!({"tools": [], "messages": [{"role": "user", "content": "hi"}]})), "empty tools");
    assert!(!is_tool_request(&json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]})));
    assert!(!has_client_tools(&result_only));
}

#[test]
fn the_oauth_beta_is_added_once_and_the_callers_betas_kept() {
    assert_eq!(with_oauth_beta(None), OAUTH_BETA);
    assert_eq!(with_oauth_beta(Some("a, b")), format!("a,b,{OAUTH_BETA}"));
    assert_eq!(with_oauth_beta(Some(&format!("{OAUTH_BETA},a"))), format!("{OAUTH_BETA},a"));
}

#[test]
fn a_proxied_request_never_gets_the_1m_context_beta() {
    assert_eq!(with_oauth_beta(Some("context-1m-2025-08-07")), OAUTH_BETA);
    assert_eq!(
        with_oauth_beta(Some("claude-code-20250219, context-1m-2025-08-07,context-1m-2026-01-01,x")),
        format!("claude-code-20250219,x,{OAUTH_BETA}")
    );
}

#[test]
fn an_api_key_account_still_sends_x_api_key_and_ppms_user_agent() {
    let caller = vec![
        ("anthropic-version".to_string(), "2023-06-01".to_string()),
        ("user-agent".to_string(), "claude-cli/2.1.0".to_string()),
    ];
    let h = upstream_headers(&caller, "sk-ant-api03-test");
    let get = |k: &str| h.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str());
    assert_eq!(get("x-api-key"), Some("sk-ant-api03-test"));
    assert_eq!(get("user-agent"), Some("ppm-proxy/1.0"));
    assert_eq!((get("authorization"), get("anthropic-beta")), (None, None));
    assert_eq!(get("anthropic-version"), Some("2023-06-01"));
}

#[test]
fn an_error_note_is_added_only_to_anthropics_error_json() {
    let raw = br#"{"type":"error","error":{"type":"invalid_request_error","message":"nope"},"request_id":"req_1"}"#;
    let v: Value = serde_json::from_slice(&error_body_with_note(raw, " (note)").unwrap()).unwrap();
    assert_eq!(v["error"]["message"], "nope (note)");
    assert_eq!((v["error"]["type"].as_str(), v["request_id"].as_str()), (Some("invalid_request_error"), Some("req_1")));
    assert!(error_body_with_note(b"<html>bad gateway</html>", " (note)").is_none());
}

#[cfg(unix)]
const FAKE_BRIDGE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
open(os.path.join(here, "argv.log"), "a").write(json.dumps(sys.argv[1:]) + "\n")
sys.stdin.readline()
print(json.dumps({"type": "assistant", "message": {"content": [{"type": "text", "text": "bridged"}]}}), flush=True)
print(json.dumps({"type": "result", "subtype": "success", "is_error": False, "result": "bridged", "usage": {"input_tokens": 1, "output_tokens": 1}}), flush=True)
"#;

/// Registers a fake Claude CLI for the proxy workspace; answers where it logs its runs.
#[cfg(unix)]
fn fake_bridge_cli(tmp: &std::path::Path, s: &Server) -> std::path::PathBuf {
    let dir = tmp.join("cli");
    std::fs::create_dir_all(&dir).unwrap();
    let cli = dir.join("fake-claude.py");
    crate::test_fakes::write_fake(&cli, FAKE_BRIDGE_CLI);
    crate::chat::socket::set_test_cli(&workspace(s), cli.as_os_str());
    dir.join("argv.log")
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_subscription_tool_request_goes_straight_upstream_and_runs_nothing_here() {
    let (tmp, s) = setup();
    let argv_log = fake_bridge_cli(tmp.path(), &s);
    let up = fake_upstream(200, SSE, &[("content-type", "text/event-stream"), ("request-id", "req_ok")]).await;
    let resp = post(&s, &up.base, claude_code_headers(), TOOL_REQUEST).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    assert_eq!(resp.headers()["request-id"], "req_ok");
    assert_eq!(body_of(resp).await, SSE.as_bytes(), "the stream comes back untouched, tool_use and all");
    wait_until("the place is given back when the stream ends", || s.proxy.passthrough_streams.load(Ordering::SeqCst) == 0).await;
    let seen = up.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/v1/messages");
    assert_eq!(seen[0].body, TOOL_REQUEST.as_bytes(), "tools and system prompt byte for byte");
    // Nothing ran here: no bridge CLI, no proxy workspace, no bridge place taken.
    assert!(!argv_log.exists(), "no Claude CLI was started");
    assert!(!workspace(&s).exists(), "the bridge was never entered");
    assert_eq!(s.proxy.active_turns.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_that_hangs_up_mid_stream_gives_its_place_back() {
    let (_tmp, s) = setup();
    // Anthropic sends one event, then nothing (still well inside the 120 s idle limit).
    let base = raw_upstream(SSE_HEAD, b"event: ping\ndata: {}\n\n".to_vec(), true).await;
    let resp = post(&s, &base, claude_code_headers(), TOOL_REQUEST).await;
    assert_eq!(resp.status(), StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(s.proxy.passthrough_streams.load(Ordering::SeqCst), 1, "held while the stream runs");
    drop(resp);
    wait_until("the caller hung up: the place is given back at once, not at the idle limit", || {
        s.proxy.passthrough_streams.load(Ordering::SeqCst) == 0
    })
    .await;
}

/// Anthropic goes quiet: curl's low-speed limit ends the request, the caller's stream ends with an error (never as
/// a whole answer), and the place is given back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_upstream_ends_the_stream_at_the_idle_limit_and_frees_the_place() {
    let (_tmp, s) = setup();
    let base = raw_upstream(SSE_HEAD, b"event: ping\ndata: {}\n\n".to_vec(), true).await;
    let resp = post_idle(&s, &base, TOOL_REQUEST, 2).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let read = tokio::time::timeout(std::time::Duration::from_secs(20), axum::body::to_bytes(resp.into_body(), 1 << 20)).await;
    assert!(read.expect("the idle limit ends the stream").is_err(), "a cut stream ends with an error");
    wait_until("the place is given back", || s.proxy.passthrough_streams.load(Ordering::SeqCst) == 0).await;
}

/// The caller keeps the connection but reads nothing: past the idle limit curl is stopped and the place given back
/// while the response is still held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_that_stops_reading_loses_its_place_at_the_idle_limit() {
    let (_tmp, s) = setup();
    let base = raw_upstream(SSE_HEAD, vec![b'x'; 512 * 1024], true).await;
    let resp = post_idle(&s, &base, TOOL_REQUEST, 2).await;
    assert_eq!(resp.status(), StatusCode::OK);
    wait_until("a stalled reader does not pin a place", || s.proxy.passthrough_streams.load(Ordering::SeqCst) == 0).await;
    let read = tokio::time::timeout(std::time::Duration::from_secs(20), axum::body::to_bytes(resp.into_body(), 4 << 20)).await;
    assert!(read.expect("the body ends").is_err(), "what was buffered is followed by an error, not a clean end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_history_with_only_a_tool_result_also_goes_straight_upstream() {
    let (_tmp, s) = setup();
    let up = fake_upstream(200, SSE, &[("content-type", "text/event-stream")]).await;
    let history = r#"{"model":"claude-sonnet-4-5","max_tokens":64,"stream":true,"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"a.txt"}]}]}"#;
    let resp = post(&s, &up.base, claude_code_headers(), history).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = body_of(resp).await;
    assert_eq!(up.seen.lock().unwrap()[0].body, history.as_bytes());
    assert!(!workspace(&s).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_proxy_key_never_reaches_upstream_and_the_callers_client_headers_do() {
    let (_tmp, s) = setup();
    let up = fake_upstream(200, SSE, &[("content-type", "text/event-stream")]).await;
    let mut caller = claude_code_headers();
    // What a browser, a tunnel or a proxy in front would add: none of it is the caller's to pass on.
    caller.insert("cookie", HeaderValue::from_static("ppm_session=secret-cookie"));
    caller.insert("host", HeaderValue::from_static("evil.example"));
    caller.insert("x-forwarded-for", HeaderValue::from_static("10.9.8.7"));
    caller.insert("proxy-authorization", HeaderValue::from_static("Basic c2VjcmV0"));
    let resp = post(&s, &up.base, caller, TOOL_REQUEST).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = body_of(resp).await;
    let seen = up.seen.lock().unwrap().clone();
    let h = &seen[0].headers;
    assert!(h.get("cookie").is_none() && h.get("x-forwarded-for").is_none() && h.get("proxy-authorization").is_none());
    assert!(h["host"] != "evil.example", "curl names the upstream host itself");
    // Asserted, never printed: the headers carry credentials.
    assert_eq!(h.get_all("authorization").iter().count(), 1);
    assert!(h["authorization"] == format!("Bearer {SUB_TOKEN}").as_str(), "the account's OAuth token as a bearer");
    assert!(h.get("x-api-key").is_none(), "no x-api-key: neither the caller's nor the token's");
    for (name, value) in h {
        assert!(!value.as_bytes().windows(PROXY_KEY.len()).any(|w| w == PROXY_KEY.as_bytes()), "the proxy key leaked in {name}");
    }
    let beta = h["anthropic-beta"].to_str().unwrap();
    assert_eq!(beta, format!("claude-code-20250219,interleaved-thinking-2025-05-14,{OAUTH_BETA}"));
    assert_eq!(h["anthropic-version"], "2023-06-01");
    assert_eq!(h["user-agent"], "claude-cli/2.1.0 (external, cli)", "the caller's own identity, not one made up");
    assert_eq!(h["x-app"], "cli");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upstream_refusal_comes_back_as_is_with_a_note_and_no_fallback() {
    let (_tmp, s) = setup();
    let refusal = r#"{"type":"error","error":{"type":"invalid_request_error","message":"This credential is only authorized for use with Claude Code and cannot be used for other API requests."},"request_id":"req_refused"}"#;
    let up = fake_upstream(400, refusal, &[("content-type", "application/json"), ("request-id", "req_refused")]).await;
    let resp = post(&s, &up.base, claude_code_headers(), TOOL_REQUEST).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(resp.headers()["request-id"], "req_refused");
    let v: Value = serde_json::from_slice(&body_of(resp).await).unwrap();
    assert_eq!(v["error"]["type"], "invalid_request_error");
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(msg.starts_with("This credential is only authorized"), "Anthropic's own words first: {msg}");
    assert!(msg.ends_with(TOOL_PASSTHROUGH_ERROR_NOTE), "and PPM says it did not fall back: {msg}");
    assert_eq!(up.seen.lock().unwrap().len(), 1, "one call, no retry");
    assert!(!workspace(&s).exists(), "no silent fallback to the plan-mode bridge");
    assert_eq!(s.proxy.passthrough_streams.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upstream_429_comes_back_with_retry_after_and_cools_the_account() {
    let (_tmp, s) = setup();
    let limited = r#"{"type":"error","error":{"type":"rate_limit_error","message":"Rate limited"}}"#;
    let up = fake_upstream(429, limited, &[("content-type", "application/json"), ("retry-after", "42")]).await;
    let resp = post(&s, &up.base, claude_code_headers(), TOOL_REQUEST).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(resp.headers()["retry-after"], "42");
    let v: Value = serde_json::from_slice(&body_of(resp).await).unwrap();
    assert_eq!(v["error"]["type"], "rate_limit_error");
    assert_eq!(s.proxy.retry_counts.lock().unwrap().get("acct-sub"), Some(&1), "the rate-limit backoff ran");
    assert_eq!(s.proxy.passthrough_streams.load(Ordering::SeqCst), 0, "a 429 gives its place back");
    // The same backoff a direct API-key request gets: the next one doubles it.
    on_rate_limit(&s, "acct-sub").await;
    assert_eq!(s.proxy.retry_counts.lock().unwrap().get("acct-sub"), Some(&2));
}

/// An error body cut short of its Content-Length is not passed on as if whole: a 502, and the place is free.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_off_error_body_is_a_502_and_frees_the_place() {
    let (_tmp, s) = setup();
    let head = "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: 1000\r\n\r\n";
    let base = raw_upstream(head, br#"{"type":"error","error":{"type":"invalid_req"#.to_vec(), false).await;
    let resp = post(&s, &base, claude_code_headers(), TOOL_REQUEST).await;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let v: Value = serde_json::from_slice(&body_of(resp).await).unwrap();
    assert_eq!(v["type"], "error");
    assert_eq!(s.proxy.passthrough_streams.load(Ordering::SeqCst), 0);
}

/// curl cannot reach Anthropic at all (nothing listens): a 502, and the place is free.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_curl_failure_is_a_502_and_frees_the_place() {
    let (_tmp, s) = setup();
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    let resp = post(&s, &closed, claude_code_headers(), TOOL_REQUEST).await;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(s.proxy.passthrough_streams.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_passthrough_has_its_own_cap_of_16_apart_from_the_bridges_4() {
    let (_tmp, s) = setup();
    let up = fake_upstream(200, SSE, &[("content-type", "text/event-stream")]).await;
    // A full bridge does not hold back a tool pass-through.
    s.proxy.active_turns.store(super::agent::MAX_CONCURRENT_PROXY_TURNS, Ordering::SeqCst);
    let resp = post(&s, &up.base, claude_code_headers(), TOOL_REQUEST).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = body_of(resp).await;
    wait_until("the first stream's place is back", || s.proxy.passthrough_streams.load(Ordering::SeqCst) == 0).await;
    s.proxy.active_turns.store(0, Ordering::SeqCst);
    // 16 streams running: the 17th gets the bridge's busy answer, and nothing goes upstream for it.
    assert_eq!(MAX_CONCURRENT_PASSTHROUGH_STREAMS, 16);
    s.proxy.passthrough_streams.store(MAX_CONCURRENT_PASSTHROUGH_STREAMS, Ordering::SeqCst);
    let busy = post(&s, &up.base, claude_code_headers(), TOOL_REQUEST).await;
    assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(busy.headers()["retry-after"], "5");
    let v: Value = serde_json::from_slice(&body_of(busy).await).unwrap();
    assert!(v["error"]["message"].as_str().unwrap().starts_with("Proxy busy: 16 requests"), "{v}");
    assert_eq!(up.seen.lock().unwrap().len(), 1, "only the first request went upstream");
    assert_eq!(s.proxy.passthrough_streams.load(Ordering::SeqCst), MAX_CONCURRENT_PASSTHROUGH_STREAMS, "a refused request takes no place");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_subscription_request_without_tools_still_takes_the_plan_mode_bridge() {
    let (tmp, s) = setup();
    let argv_log = fake_bridge_cli(tmp.path(), &s);
    let up = fake_upstream(200, SSE, &[("content-type", "text/event-stream")]).await;
    let plain = r#"{"model":"claude-sonnet-4-5","max_tokens":64,"stream":false,"messages":[{"role":"user","content":"hello"}]}"#;
    let resp = post(&s, &up.base, claude_code_headers(), plain).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v: Value = serde_json::from_slice(&body_of(resp).await).unwrap();
    assert_eq!(v["content"][0]["text"], "bridged");
    assert!(up.seen.lock().unwrap().is_empty(), "nothing went upstream from here");
    let argv = std::fs::read_to_string(&argv_log).unwrap();
    assert!(argv.contains("\"--permission-mode\", \"plan\""), "the bridge's CLI, in plan mode");
    assert_eq!(s.proxy.passthrough_streams.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn count_tokens_on_a_subscription_account_sends_bearer_and_the_oauth_beta() {
    let (_tmp, s) = setup();
    let up = fake_upstream(200, r#"{"input_tokens":12}"#, &[("content-type", "application/json")]).await;
    let body = r#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]}"#;
    let resp = TEST_UPSTREAM_BASE
        .scope(up.base.clone(), super::post_count_tokens(State(s.clone()), claude_code_headers(), Bytes::from(body)))
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_of(resp).await, r#"{"input_tokens":12}"#.as_bytes());
    let seen = up.seen.lock().unwrap().clone();
    assert_eq!(seen[0].path, "/v1/messages/count_tokens");
    assert!(seen[0].headers["authorization"] == format!("Bearer {SUB_TOKEN}").as_str());
    assert!(seen[0].headers.get("x-api-key").is_none());
    assert!(seen[0].headers["anthropic-beta"].to_str().unwrap().ends_with(OAUTH_BETA));
}

/// Off, a token count on a subscription account is refused like a tool request, by name, and goes nowhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_switch_off_count_tokens_on_a_subscription_account_is_refused() {
    let (_tmp, s) = setup_with_passthrough(false);
    let up = fake_upstream(200, r#"{"input_tokens":12}"#, &[("content-type", "application/json")]).await;
    let body = r#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]}"#;
    let resp = TEST_UPSTREAM_BASE
        .scope(up.base.clone(), super::post_count_tokens(State(s.clone()), claude_code_headers(), Bytes::from(body)))
        .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let v: Value = serde_json::from_slice(&body_of(resp).await).unwrap();
    assert_eq!(v["error"]["type"], "permission_error");
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(msg.contains("token count") && msg.contains("proxy.oauth_tool_passthrough"), "{msg}");
    assert!(up.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_agent_route_refuses_tools_instead_of_dropping_them() {
    let tmp = tempfile::tempdir().unwrap();
    let s = crate::test_server(tmp.path().join("home"));
    let body: Value = serde_json::from_str(TOOL_REQUEST).unwrap();
    let resp = super::agent::forward_agent_messages(&s, "claude", &body).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v: Value = serde_json::from_slice(&body_of(resp).await).unwrap();
    assert_eq!(v["error"]["type"], "invalid_request_error");
    assert!(v["error"]["message"].as_str().unwrap().contains("/proxy/v1/messages"), "{v}");
    assert_eq!(s.proxy.active_turns.load(Ordering::SeqCst), 0, "no agent turn started");
}
