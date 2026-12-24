//! `/proxy` — 10 HTTP routes exposing PPM accounts behind Anthropic & OpenAI API dialects.
//! Mounted ahead of PPM's auth middleware; authenticates with its own `proxy_auth_key`.
pub mod agent;
mod direct_stream;
pub mod format;
pub mod oauth_passthrough;
#[cfg(test)]
mod oauth_passthrough_tests;
pub mod upstream;

use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
    Router,
};
use format::{anthropic_error, json_response, openai_error};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use upstream::{forward_direct, parse_model, pick_claude_account, DirectOpts};

#[derive(Clone, Default)]
pub struct ProxyState {
    pub request_count: Arc<AtomicU64>,
    /// Bridge and agent turns running now (each one runs Claude on this machine).
    pub active_turns: Arc<AtomicUsize>,
    /// Subscription tool requests being passed straight to Anthropic now.
    pub passthrough_streams: Arc<AtomicUsize>,
    pub retry_counts: Arc<Mutex<HashMap<String, u32>>>,
    pub image_dir_locks: Arc<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>>,
}

impl ProxyState {
    pub fn request_count(&self) -> u64 {
        self.request_count.load(Ordering::Relaxed)
    }
    pub fn inc_request_count(&self) {
        self.request_count.fetch_add(1, Ordering::Relaxed);
    }
    pub fn image_dir_lock(&self, dir: &FsPath) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.image_dir_locks.lock().unwrap();
        map.entry(dir.to_path_buf())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }
}

#[derive(Clone, Debug)]
pub struct CallerMeta {
    pub caller_ip: String,
    pub caller_ua: String,
}

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/proxy/v1/messages", post(post_messages))
        .route("/proxy/v1/chat/completions", post(post_chat_completions))
        .route("/proxy/v1/messages/count_tokens", post(post_count_tokens))
        .route("/proxy/stats", get(get_stats))
        .route("/proxy/{provider}/v1/messages", post(post_provider_messages))
        .route(
            "/proxy/{provider}/v1/chat/completions",
            post(post_provider_chat),
        )
        .route(
            "/proxy/{provider}/v1/images/generations",
            post(post_provider_image_gen),
        )
        .route(
            "/proxy/{provider}/v1/images/edits",
            post(post_provider_image_edit),
        )
        .route("/proxy/{provider}/v1/models", get(get_provider_models))
}

pub fn cleanup_old_requests(db: &Connection, days: i64) -> rusqlite::Result<usize> {
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
    db.execute("DELETE FROM proxy_requests WHERE created_at < ?1", [cutoff])
}

/// Daily 30-day retention sweep for `proxy_requests` (`src/server/index.ts:1109-1119`).
pub(crate) async fn schedule_cleanup(s: Server) {
    if s.minimal_mode {
        return;
    }
    let interval_ms = std::env::var("PPM_PROXY_CLEANUP_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(86_400_000)
        .max(50);
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(interval_ms)).await;
        match api::db(s.clone(), |db| Ok(cleanup_old_requests(db, 30)?)).await {
            Ok(deleted) if deleted > 0 => {
                log_info!("proxy", "cleaned up {deleted} proxy request logs older than 30 days");
            }
            Ok(_) => {}
            Err(e) => log_error!("proxy", "cleanup failed: {}", e.1),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_proxy_request(
    s: &Server,
    endpoint: &str,
    model: Option<String>,
    account_id: Option<String>,
    account_label: Option<String>,
    caller: &CallerMeta,
    status: &str,
    duration_ms: Option<i64>,
) {
    let endpoint = endpoint.to_string();
    let status = status.to_string();
    let ip = caller.caller_ip.clone();
    let ua = caller.caller_ua.clone();
    let _ = api::db(s.clone(), move |db| {
        db.execute(
            "INSERT INTO proxy_requests (endpoint, model, account_id, account_label, caller_ip, caller_ua, status, duration_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![endpoint, model, account_id, account_label, ip, ua, status, duration_ms],
        )?;
        Ok(())
    })
    .await;
}

fn caller_meta(headers: &HeaderMap) -> CallerMeta {
    let ip = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-real-ip")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("unknown")
        .to_string();
    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();
    CallerMeta {
        caller_ip: ip,
        caller_ua: ua,
    }
}

fn extract_auth_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-api-key")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
}

async fn read_proxy_config(s: &Server) -> (bool, Option<String>) {
    api::db(s.clone(), |db| {
        let enabled: Option<String> = db
            .query_row("SELECT value FROM config WHERE key='proxy_enabled'", [], |r| {
                r.get(0)
            })
            .optional()?;
        let key: Option<String> = db
            .query_row(
                "SELECT value FROM config WHERE key='proxy_auth_key'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok((enabled.as_deref() == Some("true"), key.filter(|k| !k.is_empty())))
    })
    .await
    .unwrap_or((false, None))
}

fn key_matches(auth_header: Option<&str>, stored_key: Option<&str>) -> bool {
    use subtle::ConstantTimeEq;
    let (Some(hdr), Some(key)) = (auth_header, stored_key) else {
        return false;
    };
    let token = hdr.strip_prefix("Bearer ").unwrap_or(hdr);
    bool::from(token.as_bytes().ct_eq(key.as_bytes()))
}

#[derive(Clone, Copy)]
enum Dialect {
    Anthropic,
    OpenAi,
}

async fn check_gate(s: &Server, headers: &HeaderMap, dialect: Dialect) -> Option<Response> {
    let (enabled, stored_key) = read_proxy_config(s).await;
    if !enabled {
        return Some(match dialect {
            Dialect::Anthropic => json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "type": "error", "error": { "type": "api_error", "message": "Proxy is disabled" } }),
            ),
            Dialect::OpenAi => json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "error": { "message": "Proxy is disabled", "type": "server_error" } }),
            ),
        });
    }
    let auth = extract_auth_header(headers);
    if !key_matches(auth.as_deref(), stored_key.as_deref()) {
        return Some(match dialect {
            Dialect::Anthropic => json_response(
                StatusCode::UNAUTHORIZED,
                json!({ "type": "error", "error": { "type": "authentication_error", "message": "Invalid proxy auth key" } }),
            ),
            Dialect::OpenAi => json_response(
                StatusCode::UNAUTHORIZED,
                json!({ "error": { "message": "Invalid proxy auth key", "type": "authentication_error" } }),
            ),
        });
    }
    None
}

/// The caller headers an upstream request may carry. Never `authorization` or `x-api-key`: those hold the proxy
/// key, and the only credential upstream is the account's (`oauth_passthrough::upstream_headers`).
fn collect_anthropic_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for key in ["anthropic-version", "anthropic-beta", "content-type", "user-agent", "x-app"] {
        if let Some(val) = headers.get(key).and_then(|v| v.to_str().ok()) {
            out.push((key.to_string(), val.to_string()));
        }
    }
    out
}

async fn post_messages(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(r) = check_gate(&s, &headers, Dialect::Anthropic).await {
        return r;
    }
    let text = String::from_utf8_lossy(&body).into_owned();
    let caller = caller_meta(&headers);
    let Some(account) = pick_claude_account(&s, parse_model(&text).as_deref()).await else {
        insert_proxy_request(&s, "/v1/messages", parse_model(&text), None, None, &caller, "error", None).await;
        return json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "type": "error", "error": { "type": "authentication_error", "message": "No active accounts available" } }),
        );
    };
    if account.access_token.starts_with("sk-ant-oat") && !text.is_empty() {
        let start = Instant::now();
        let parsed = match serde_json::from_str::<Value>(&text) {
            Ok(v) => v,
            Err(e) => {
                insert_proxy_request(
                    &s,
                    "/v1/messages",
                    None,
                    Some(account.id.clone()),
                    Some(account.label().to_string()),
                    &caller,
                    "error",
                    Some(start.elapsed().as_millis() as i64),
                )
                .await;
                return anthropic_error(StatusCode::BAD_GATEWAY, e.to_string());
            }
        };
        // A client that runs its own tools (Claude Code with ANTHROPIC_BASE_URL on this proxy) gets its request
        // passed straight to Anthropic. The plan-mode bridge would drop its tools, and nothing may run here for it.
        if oauth_passthrough::is_tool_request(&parsed) {
            let on = api::db(s.clone(), |db| Ok(oauth_passthrough::tool_passthrough_on(db))).await.unwrap_or(false);
            if !on {
                insert_proxy_request(
                    &s,
                    "/v1/messages",
                    parsed["model"].as_str().map(str::to_string),
                    Some(account.id.clone()),
                    Some(account.label().to_string()),
                    &caller,
                    "error",
                    Some(start.elapsed().as_millis() as i64),
                )
                .await;
                return oauth_passthrough::tool_passthrough_off(oauth_passthrough::Refused::ToolRequest);
            }
            let slot = match oauth_passthrough::acquire_passthrough_slot(&s) {
                Ok(slot) => slot,
                Err(msg) => {
                    insert_proxy_request(
                        &s,
                        "/v1/messages",
                        parsed["model"].as_str().map(str::to_string),
                        Some(account.id.clone()),
                        Some(account.label().to_string()),
                        &caller,
                        "rate_limited",
                        Some(start.elapsed().as_millis() as i64),
                    )
                    .await;
                    return format::with_retry_after(
                        anthropic_error(StatusCode::TOO_MANY_REQUESTS, msg),
                        agent::BUSY_RETRY_AFTER_S,
                    );
                }
            };
            let req_headers = collect_anthropic_headers(&headers);
            let opts = DirectOpts {
                error_note: Some(oauth_passthrough::TOOL_PASSTHROUGH_ERROR_NOTE),
                slot: Some(slot),
            };
            return forward_direct(&s, "/v1/messages", "POST", &req_headers, &text, &account, &caller, opts).await;
        }
        s.proxy.inc_request_count();
        let resp = agent::forward_via_sdk(&s, &parsed, &account).await;
        insert_proxy_request(
            &s,
            "/v1/messages",
            parsed["model"].as_str().map(str::to_string),
            Some(account.id.clone()),
            Some(account.label().to_string()),
            &caller,
            if resp.status().is_success() { "success" } else { "error" },
            Some(start.elapsed().as_millis() as i64),
        )
        .await;
        return resp;
    }
    let req_headers = collect_anthropic_headers(&headers);
    forward_direct(&s, "/v1/messages", "POST", &req_headers, &text, &account, &caller, DirectOpts::default()).await
}

async fn post_count_tokens(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(r) = check_gate(&s, &headers, Dialect::Anthropic).await {
        return r;
    }
    let text = String::from_utf8_lossy(&body).into_owned();
    let caller = caller_meta(&headers);
    let Some(account) = pick_claude_account(&s, parse_model(&text).as_deref()).await else {
        insert_proxy_request(
            &s,
            "/v1/messages/count_tokens",
            parse_model(&text),
            None,
            None,
            &caller,
            "error",
            None,
        )
        .await;
        return json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "type": "error", "error": { "type": "authentication_error", "message": "No active accounts available" } }),
        );
    };
    // On a subscription account a token count is a raw call on that account too: only with the switch on.
    if account.access_token.starts_with("sk-ant-oat")
        && !api::db(s.clone(), |db| Ok(oauth_passthrough::tool_passthrough_on(db))).await.unwrap_or(false)
    {
        insert_proxy_request(
            &s,
            "/v1/messages/count_tokens",
            parse_model(&text),
            Some(account.id.clone()),
            Some(account.label().to_string()),
            &caller,
            "error",
            None,
        )
        .await;
        return oauth_passthrough::tool_passthrough_off(oauth_passthrough::Refused::TokenCount);
    }
    let req_headers = collect_anthropic_headers(&headers);
    forward_direct(
        &s,
        "/v1/messages/count_tokens",
        "POST",
        &req_headers,
        &text,
        &account,
        &caller,
        DirectOpts::default(),
    )
    .await
}

async fn post_chat_completions(
    State(s): State<Server>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(r) = check_gate(&s, &headers, Dialect::OpenAi).await {
        return r;
    }
    let text = String::from_utf8_lossy(&body).into_owned();
    let caller = caller_meta(&headers);
    let Some(account) = pick_claude_account(&s, parse_model(&text).as_deref()).await else {
        insert_proxy_request(
            &s,
            "/v1/chat/completions",
            parse_model(&text),
            None,
            None,
            &caller,
            "error",
            None,
        )
        .await;
        return json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "error": { "message": "No active accounts available", "type": "server_error" } }),
        );
    };
    let start = Instant::now();
    let parsed = match serde_json::from_str::<Value>(&text) {
        Ok(v) => v,
        Err(e) => {
            insert_proxy_request(
                &s,
                "/v1/chat/completions",
                None,
                Some(account.id.clone()),
                Some(account.label().to_string()),
                &caller,
                "error",
                Some(start.elapsed().as_millis() as i64),
            )
            .await;
            return openai_error(StatusCode::BAD_GATEWAY, e.to_string());
        }
    };
    s.proxy.inc_request_count();
    let resp = agent::forward_openai_via_sdk(&s, &parsed, &account).await;
    insert_proxy_request(
        &s,
        "/v1/chat/completions",
        parsed["model"].as_str().map(str::to_string),
        Some(account.id.clone()),
        Some(account.label().to_string()),
        &caller,
        if resp.status().is_success() { "success" } else { "error" },
        Some(start.elapsed().as_millis() as i64),
    )
    .await;
    resp
}

async fn post_provider_messages(
    State(s): State<Server>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(r) = check_gate(&s, &headers, Dialect::Anthropic).await {
        return r;
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(&body) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "type": "error", "error": { "type": "invalid_request_error", "message": "Invalid JSON body" } }),
        );
    };
    let caller = caller_meta(&headers);
    let start = Instant::now();
    s.proxy.inc_request_count();
    let resp = agent::forward_agent_messages(&s, &provider, &parsed).await;
    let status_str = if resp.status().is_success() {
        "success"
    } else if resp.status() == StatusCode::TOO_MANY_REQUESTS {
        "rate_limited"
    } else {
        "error"
    };
    insert_proxy_request(
        &s,
        &format!("/{provider}/v1/messages"),
        parsed["model"].as_str().map(str::to_string),
        None,
        Some(provider),
        &caller,
        status_str,
        Some(start.elapsed().as_millis() as i64),
    )
    .await;
    resp
}

async fn post_provider_chat(
    State(s): State<Server>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(r) = check_gate(&s, &headers, Dialect::OpenAi).await {
        return r;
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(&body) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": { "message": "Invalid JSON body", "type": "invalid_request_error" } }),
        );
    };
    let caller = caller_meta(&headers);
    let start = Instant::now();
    s.proxy.inc_request_count();
    let resp = agent::forward_agent_chat(&s, &provider, &parsed).await;
    let status_str = if resp.status().is_success() {
        "success"
    } else if resp.status() == StatusCode::TOO_MANY_REQUESTS {
        "rate_limited"
    } else {
        "error"
    };
    insert_proxy_request(
        &s,
        &format!("/{provider}/v1/chat/completions"),
        parsed["model"].as_str().map(str::to_string),
        None,
        Some(provider),
        &caller,
        status_str,
        Some(start.elapsed().as_millis() as i64),
    )
    .await;
    resp
}

async fn post_provider_image_gen(
    State(s): State<Server>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(r) = check_gate(&s, &headers, Dialect::OpenAi).await {
        return r;
    }
    let parsed = serde_json::from_slice::<Value>(&body).unwrap_or_else(|_| json!({}));
    agent::forward_image_generation(&s, &provider, &parsed).await
}

async fn post_provider_image_edit(
    State(s): State<Server>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(r) = check_gate(&s, &headers, Dialect::OpenAi).await {
        return r;
    }
    let parsed = serde_json::from_slice::<Value>(&body).unwrap_or_else(|_| json!({}));
    agent::forward_image_edit(&s, &provider, &parsed).await
}

async fn get_provider_models(
    State(s): State<Server>,
    Path(provider): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(r) = check_gate(&s, &headers, Dialect::OpenAi).await {
        return r;
    }
    agent::list_provider_models(&s, &provider).await
}

async fn get_stats(State(s): State<Server>, headers: HeaderMap) -> Response {
    let (_, stored_key) = read_proxy_config(&s).await;
    let auth = extract_auth_header(&headers);
    if !key_matches(auth.as_deref(), stored_key.as_deref()) {
        return json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "error": "Invalid proxy auth key" }),
        );
    }
    let req_count = s.proxy.request_count();
    let res = api::db(s, move |db| {
        let query_buckets = |window: &str| -> rusqlite::Result<Vec<Value>> {
            let mut st = db.prepare(&format!(
                "SELECT model, account_label, caller_ip, COUNT(*) as count FROM proxy_requests WHERE created_at >= datetime('now', '{window}') GROUP BY model, account_label, caller_ip ORDER BY count DESC"
            ))?;
            let rows = st.query_map([], |r| {
                Ok(json!({
                    "model": r.get::<_, Option<String>>(0)?,
                    "account_label": r.get::<_, Option<String>>(1)?,
                    "caller_ip": r.get::<_, Option<String>>(2)?,
                    "count": r.get::<_, i64>(3)?,
                }))
            })?;
            rows.collect()
        };
        let last_hour = query_buckets("-1 hour")?;
        let last_24h = query_buckets("-24 hours")?;
        let total: i64 = db.query_row("SELECT COUNT(*) FROM proxy_requests", [], |r| r.get(0))?;
        Ok(json!({
            "lastHour": last_hour,
            "last24h": last_24h,
            "total": total,
            "requestCount": req_count,
        }))
    })
    .await;
    match res {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => json_response(StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": e.1 })),
    }
}

#[cfg(test)]
mod tests {
    use super::format::{
        build_prompt_from_anthropic, build_prompt_from_openai, decode_image_payload,
        extract_image_payloads, has_unsupported_anthropic_blocks, has_unsupported_openai_blocks,
    };
    use super::*;

    #[test]
    fn wire_format_helpers_match_reference() {
        let oai = json!({
            "messages": [
                { "role": "system", "content": "Be brief." },
                { "role": "user", "content": [
                    { "type": "text", "text": "Look" },
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBORw==" } },
                    { "type": "image_url", "image_url": { "url": "https://example.invalid/x.png" } }
                ]}
            ]
        });
        let (prompt, sys) = build_prompt_from_openai(&oai);
        assert_eq!(sys.as_deref(), Some("Be brief."));
        assert_eq!(prompt, "Human: Look");
        let (datas, remotes) = extract_image_payloads(&oai);
        assert_eq!(datas.len(), 1);
        assert_eq!(remotes, 1);
        assert!(!has_unsupported_openai_blocks(&oai));

        let bad_oai = json!({ "messages": [{ "role": "user", "content": [{ "type": "audio" }] }] });
        assert!(has_unsupported_openai_blocks(&bad_oai));

        let anth = json!({
            "system": [{ "type": "text", "text": "Sys" }],
            "messages": [
                { "role": "user", "content": "Hi" },
                { "role": "assistant", "content": [{ "type": "text", "text": "Hello" }] }
            ]
        });
        let (ap, asp) = build_prompt_from_anthropic(&anth);
        assert_eq!(asp.as_deref(), Some("Sys"));
        assert_eq!(ap, "Human: Hi\n\nAssistant: Hello");
        assert!(!has_unsupported_anthropic_blocks(&anth));

        let bad_anth = json!({ "messages": [{ "role": "user", "content": [{ "type": "image" }] }] });
        assert!(has_unsupported_anthropic_blocks(&bad_anth));

        let (bytes, ext) = decode_image_payload("data:image/jpeg;base64,AQID");
        assert_eq!(ext, ".jpg");
        assert_eq!(bytes, vec![1, 2, 3]);
    }

    #[test]
    fn key_auth_accepts_bearer_and_raw() {
        assert!(key_matches(Some("Bearer ppm-proxy-abc"), Some("ppm-proxy-abc")));
        assert!(key_matches(Some("ppm-proxy-abc"), Some("ppm-proxy-abc")));
        assert!(!key_matches(Some("Bearer wrong"), Some("ppm-proxy-abc")));
        assert!(!key_matches(None, Some("ppm-proxy-abc")));
        assert!(!key_matches(Some("x"), None));
    }

    #[test]
    fn proxy_requests_table_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute(
            "INSERT INTO proxy_requests (endpoint, model, account_label, caller_ip, caller_ua, status, duration_ms) VALUES ('/v1/messages', 'claude-sonnet-4-6', 'acct1', '127.0.0.1', 'test', 'success', 12)",
            [],
        )
        .unwrap();
        let total: i64 = db
            .query_row("SELECT COUNT(*) FROM proxy_requests", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(cleanup_old_requests(&db, 30).unwrap(), 0);

        // Insert a 45-day-old row and verify only expired rows are pruned.
        db.execute(
            "INSERT INTO proxy_requests (endpoint, model, account_label, caller_ip, caller_ua, status, duration_ms, created_at) VALUES ('/v1/messages', 'claude-sonnet-4-6', 'acct1', '127.0.0.1', 'test', 'success', 12, datetime('now', '-45 days'))",
            [],
        )
        .unwrap();
        assert_eq!(cleanup_old_requests(&db, 30).unwrap(), 1);
        let remaining: i64 = db
            .query_row("SELECT COUNT(*) FROM proxy_requests", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 1);
    }

    #[test]
    fn router_builds_without_route_conflicts() {
        let _r = routes();
    }
}
