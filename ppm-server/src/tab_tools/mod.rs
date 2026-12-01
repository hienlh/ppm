//! `/api/tab-tools-mcp` (`tab-tools-mcp-endpoint.ts`, `tab-tools-mcp-tokens.ts`, `mcp-http-endpoint.ts` of the pinned reference): the
//! AI's tab tools, served to one chat's own agent. Mounted before the login, because the caller is a Claude or Codex process
//! holding a per-session capability token and nothing else.
//!
//! A token names one session and nothing more; the project is looked up per call. It lives in memory only (a restart revokes
//! every token), is looked up by its SHA-256, stays the same for as long as its session lives (a Claude query keeps the MCP config
//! it started with), and goes when the session is deleted. A request that carries an `Origin` came from a browser and is refused.
mod open;
pub(crate) use open::parse_tab_open_result;

use crate::{
    api,
    assistant::device_broker::tab_open_broker,
    mcp_http::{err, message, text_result},
    Server,
};
use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use base64::Engine;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};

const MAX_TOKENS: usize = 256;
const MAX_TOKEN_CHARS: usize = 200;
/// The providers' own timeout for a call; it exceeds the longest wait of any tool here.
const TOOLS_TIMEOUT_MS: u64 = 60_000;
pub(crate) const CODEX_TOKEN_ENV: &str = "PPM_TAB_TOOLS_MCP_TOKEN";

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

#[derive(Default)]
struct Store {
    by_digest: HashMap<[u8; 32], String>,
    /// Least recently used first: (session, token).
    order: Vec<(String, String)>,
    /// Tokens a running process still carries; one is skipped when the store evicts to make room.
    held: HashMap<String, usize>,
}

/// Capability tokens, one per chat session.
#[derive(Clone, Default)]
pub(crate) struct Tokens(Arc<Mutex<Store>>);

impl Tokens {
    /// The session's token, minted on first use and the same one thereafter.
    pub(crate) fn mint(&self, session: &str) -> String {
        let mut store = self.0.lock().unwrap();
        if let Some(at) = store.order.iter().position(|(s, _)| s == session) {
            // Re-inserted so the order stays least-recently-used first.
            let entry = store.order.remove(at);
            let token = entry.1.clone();
            store.order.push(entry);
            return token;
        }
        // Least recently used first, skipping tokens a running process still carries. When every one is held the store grows
        // past its maximum: the running processes bound it instead.
        let mut at = 0;
        while store.order.len() >= MAX_TOKENS && at < store.order.len() {
            if store.held.get(&store.order[at].1).is_some_and(|n| *n > 0) {
                at += 1;
            } else {
                let (_, token) = store.order.remove(at);
                store.by_digest.remove(&digest(&token));
            }
        }
        let mut bytes = [0u8; 32];
        bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        store.by_digest.insert(digest(&token), session.to_owned());
        store.order.push((session.to_owned(), token.clone()));
        token
    }

    /// The session a presented token grants, or `None`.
    pub(crate) fn resolve(&self, token: &str) -> Option<String> {
        if token.is_empty() || token.encode_utf16().count() > MAX_TOKEN_CHARS {
            return None;
        }
        self.0.lock().unwrap().by_digest.get(&digest(token)).cloned()
    }

    /// The session's token stops working (the session was deleted).
    pub(crate) fn revoke(&self, session: &str) {
        let mut store = self.0.lock().unwrap();
        if let Some(at) = store.order.iter().position(|(s, _)| s == session) {
            let (_, token) = store.order.remove(at);
            store.by_digest.remove(&digest(&token));
        }
    }

    fn hold(&self, token: &str, held: bool) {
        let mut store = self.0.lock().unwrap();
        let n = store.held.entry(token.to_owned()).or_default();
        if held {
            *n += 1;
        } else {
            *n = n.saturating_sub(1);
        }
        if *n == 0 {
            store.held.remove(token);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.lock().unwrap().order.len()
    }
}

/// How one session's agent reaches the tab tools for one provider process.
pub(crate) struct Access {
    tokens: Tokens,
    token: String,
    url: String,
    file: tempfile::NamedTempFile,
}

impl Access {
    pub(crate) fn new(s: &Server, session: &str) -> io::Result<Self> {
        let port = std::env::var("PPM_RS_PORT").unwrap_or_else(|_| "8303".into());
        let url = format!("http://127.0.0.1:{port}/api/tab-tools-mcp");
        let token = s.tab_tokens.mint(session);
        let mut file = tempfile::NamedTempFile::new_in(&*s.home)?;
        serde_json::to_writer(
            &mut file,
            &json!({"mcpServers":{"ppm-tabs":{"type":"http","url":url,"headers":{"Authorization":format!("Bearer {token}")},"timeout":TOOLS_TIMEOUT_MS}}}),
        )?;
        s.tab_tokens.hold(&token, true);
        Ok(Self { tokens: s.tab_tokens.clone(), token, url, file })
    }
    pub(crate) fn path(&self) -> &str {
        self.file.path().to_str().unwrap()
    }
    pub(crate) fn configure_child(&self, cmd: &mut tokio::process::Command) {
        cmd.env(CODEX_TOKEN_ENV, &self.token);
    }
    pub(crate) fn thread_config(&self) -> Value {
        let names: Vec<Value> = definitions().iter().map(|d| d["name"].clone()).collect();
        json!({"url":self.url,"bearer_token_env_var":CODEX_TOKEN_ENV,"enabled_tools":names,"default_tools_approval_mode":"approve","startup_timeout_sec":10,"tool_timeout_sec":TOOLS_TIMEOUT_MS / 1000})
    }
}
impl Drop for Access {
    fn drop(&mut self) {
        self.tokens.hold(&self.token, false);
    }
}

fn definitions() -> Vec<Value> {
    serde_json::from_str(include_str!("tools.json")).unwrap()
}

/// `ppmToolOn`: a switch the user set wins; `open_file` and `open_preview` otherwise follow the single switch that came before
/// the per-tool ones (`ai.tab_tools`, off unless set); every other tool of this server is on.
fn tool_on(ai: &Value, name: &str) -> bool {
    if let Some(set) = ai["ppm_tools"][name].as_bool() {
        return set;
    }
    if matches!(name, "open_file" | "open_preview") {
        return ai["tab_tools"] == true;
    }
    true
}

/// Whether a chat is given this server at all: at least one of its tools is on.
pub(crate) fn any_on(ai: &Value) -> bool {
    definitions().iter().any(|d| tool_on(ai, d["name"].as_str().unwrap_or("")))
}

/// `Authorization: Bearer <token>` the way the reference reads it: `/^Bearer\s+(\S+)$/i`.
fn bearer_token(req: &Request) -> Option<String> {
    let value = req.headers().get("authorization")?.to_str().ok()?;
    let (scheme, rest) = value.split_at_checked(6)?;
    if !scheme.eq_ignore_ascii_case("bearer") || !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let token = rest.trim_start();
    (!token.is_empty() && !token.contains(char::is_whitespace)).then(|| token.to_owned())
}

/// `String(value)` for an unknown tool's name in the error message.
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::String(s) => s.clone(),
        Value::Object(_) => "[object Object]".into(),
        Value::Array(_) => v.as_array().unwrap().iter().map(|x| if x.is_null() { String::new() } else { js_string(x) }).collect::<Vec<_>>().join(","),
        other => other.to_string(),
    }
}

pub(crate) async fn handle(State(s): State<Server>, req: Request) -> Response {
    if req.headers().get("origin").is_some_and(|v| !v.is_empty()) {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "Browser requests are not accepted"}))).into_response();
    }
    let Some(session) = bearer_token(&req).and_then(|t| s.tab_tokens.resolve(&t)) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "A chat session token is required"}))).into_response();
    };
    let msg = match message(req).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = &msg["id"];
    let params = &msg["params"];
    let result = match msg["method"].as_str().unwrap_or("") {
        "initialize" => json!({
            "protocolVersion": match params["protocolVersion"].as_str() { Some(v @ ("2025-03-26" | "2024-11-05")) => v, _ => "2025-06-18" },
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "ppm-tabs", "version": "1.0.0"},
        }),
        "ping" => json!({}),
        method @ ("tools/list" | "tools/call") => {
            let ai = api::db(s.clone(), |db| {
                let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional()?;
                Ok(serde_json::from_str::<Value>(raw.as_deref().unwrap_or("{}"))?)
            })
            .await;
            let Ok(ai) = ai else {
                return Json(err(id, -32603, "Internal error")).into_response();
            };
            let defs = definitions();
            if method == "tools/list" {
                json!({"tools": defs.iter().filter(|d| tool_on(&ai, d["name"].as_str().unwrap_or(""))).collect::<Vec<_>>()})
            } else {
                let name = params["name"].as_str();
                let Some(tool) = name.filter(|n| defs.iter().any(|d| d["name"] == *n)) else {
                    let shown: String = if params.get("name").is_none() { "undefined".into() } else { js_string(&params["name"]).chars().take(60).collect() };
                    return Json(err(id, -32602, &format!("Unknown tool: {shown}"))).into_response();
                };
                if !tool_on(&ai, tool) {
                    text_result(&format!("The user turned off {tool} in PPM's settings (Settings → Tools), so it did nothing."), true)
                } else {
                    match call(&s, &session, tool, &params["arguments"]).await {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("[ppm-tabs] {} failed (session {session}): {}", method.chars().take(60).collect::<String>(), e.1);
                            return Json(err(id, -32603, "Internal error")).into_response();
                        }
                    }
                }
            }
        }
        _ => return Json(err(id, -32601, "Method not found")).into_response(),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

async fn call(s: &Server, session: &str, tool: &str, args: &Value) -> Result<Value, api::Failure> {
    let args = if args.is_object() { args.clone() } else { json!({}) };
    open::call(s, session, tool, &args).await
}

/// A deleted session: its token stops working and its tab calls' rate window goes.
pub(crate) fn forget_session(tokens: &Tokens, session: &str) {
    tokens.revoke(session);
    tab_open_broker().forget(session);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_keeps_one_token_until_it_is_revoked() {
        let t = Tokens::default();
        let a = t.mint("s1");
        assert_eq!(t.mint("s1"), a);
        assert_eq!(t.resolve(&a).as_deref(), Some("s1"));
        assert_ne!(t.mint("s2"), a);
        t.revoke("s1");
        assert_eq!(t.resolve(&a), None);
        assert_ne!(t.mint("s1"), a, "a revoked session is given a fresh token");
        t.revoke("nobody");
    }

    #[test]
    fn what_is_not_a_token_resolves_to_nothing() {
        let t = Tokens::default();
        t.mint("s1");
        for bad in ["", "nope", &"x".repeat(201)] {
            assert_eq!(t.resolve(bad), None);
        }
    }

    #[test]
    fn eviction_drops_the_least_recently_used_unheld_token_and_skips_held_ones() {
        let t = Tokens::default();
        let first = t.mint("s0");
        t.hold(&first, true);
        let second = t.mint("s1");
        for n in 2..MAX_TOKENS {
            t.mint(&format!("s{n}"));
        }
        assert_eq!(t.len(), MAX_TOKENS);
        // Touching s2 makes s1 the oldest unheld one.
        t.mint("s2");
        let newest = t.mint("new");
        assert_eq!(t.resolve(&first).as_deref(), Some("s0"), "a held token survives eviction");
        assert_eq!(t.resolve(&second), None, "the least recently used unheld token went");
        assert_eq!(t.resolve(&newest).as_deref(), Some("new"));
        assert_eq!(t.len(), MAX_TOKENS);
    }

    #[test]
    fn the_store_grows_past_its_maximum_when_every_token_is_held() {
        let t = Tokens::default();
        for n in 0..MAX_TOKENS {
            let token = t.mint(&format!("s{n}"));
            t.hold(&token, true);
        }
        t.mint("extra");
        assert_eq!(t.len(), MAX_TOKENS + 1);
    }

    #[test]
    fn a_switch_the_user_set_wins_and_the_old_single_switch_covers_the_two_open_tools() {
        assert!(!tool_on(&json!({}), "open_file"));
        assert!(tool_on(&json!({"tab_tools": true}), "open_preview"));
        assert!(!tool_on(&json!({"tab_tools": true, "ppm_tools": {"open_preview": false}}), "open_preview"));
        assert!(tool_on(&json!({"ppm_tools": {"open_file": true}}), "open_file"));
        assert!(tool_on(&json!({}), "open_url"));
    }
}
