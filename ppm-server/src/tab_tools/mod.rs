//! `/api/tab-tools-mcp` (`tab-tools-mcp-endpoint.ts`, `tab-tools-mcp-tokens.ts`, `mcp-http-endpoint.ts` of the pinned reference): the
//! AI's tab tools, served to one chat's own agent. Mounted before the login, because the caller is a Claude or Codex process
//! holding a per-session capability token and nothing else.
//!
//! A token names one session and nothing more; the project is looked up per call. It lives in memory only (a restart revokes
//! every token), is looked up by its SHA-256, stays the same for as long as its session lives (a Claude query keeps the MCP config
//! it started with), and goes when the session is deleted. A request that carries an `Origin` came from a browser and is refused.
mod browser;
mod browser_grant;
pub(crate) mod codex_turns;
mod journal;
mod memory;
pub(crate) mod next_step;
mod open;
mod open_branch_review;
mod open_url;
pub(crate) mod references;
pub(crate) mod session_history;
pub(crate) mod tabs;
pub(crate) mod terminal;
mod terminal_text;
mod turn_admission;
mod turn_grants;
pub(crate) mod turn_refs;
pub(crate) mod turn_view;
mod work_stats;
pub(crate) use browser::read_wb_setting;
pub(crate) use open::parse_tab_open_result;
pub(crate) use turn_refs::{decode_turn_refs, session_id_ok};
pub(crate) use turn_admission::{admit as admit_turn_refs, Admitted};
pub(crate) use turn_grants::{delete as delete_turn_grants, GrantScope};
#[cfg(test)]
pub(crate) use turn_grants::{ledger_exists as turn_grant_ledger_exists, record_sample as record_sample_turn_grant};
pub(crate) use turn_refs::{encode_turn_refs, to_json as turn_refs_json, TurnRef, MAX_TURN_REFS};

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
/// Claude's own timeout for a call, after which its CLI reports the call failed while PPM goes on with it. It exceeds
/// the longest a tool here can take: a `browser_*` call waits for the user's card inside the call, then works
/// (`browser::BROWSER_TOOL_BUDGET`), plus 2 min margin (ppm/271).
const TOOLS_TIMEOUT_MS: u64 = crate::collab::approvals::APPROVAL_WAIT.as_millis() as u64 + browser::BROWSER_TOOL_BUDGET.as_millis() as u64 + 120_000;
/// Codex's: it is given no tool of this server that shows a card (`TAB_TOOLS`).
const CODEX_TOOLS_TIMEOUT_SEC: u64 = 60;
/// `TAB_TOOLS` of the pinned `ppm-tools.ts`, in its order: what a Codex thread is told it may use from this server.
/// `list_tabs` and `close_tabs` are ppm-rs's own (`tabs.rs`) and come after the pinned build's tab tools.
/// `ppm_logs_search` is ppm-rs's own here too: the Assistant's read of PPM's logs, offered to every chat (`docs/deviations.md`).
/// `find_references` is ppm-rs's own too (ppm/245): who uses a TypeScript symbol, by the checkout's own TypeScript.
/// `next_step` is ppm-rs's own too (ppm/155): the next-step box under the answer.
const TAB_TOOLS: [&str; 23] = [
    "open_file", "open_preview", "open_url", "open_branch_review", "list_tabs", "close_tabs", "read_terminal", "run_in_terminal", "search_sessions", "list_session_turns",
    "read_session_turns", "memory_search", "memory_read", "memory_write", "memory_forget", "journal_append", "journal_read", "journal_write_section",
    "work_stats", "ppm_logs_search", "usage_breakdown", "find_references", "next_step",
];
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
    /// Tokens handed to agy, which ends every call after 3 minutes (`collab::ANSWER_BY`).
    agy: std::collections::HashSet<String>,
}

/// Capability tokens, one per chat session.
#[derive(Clone, Default)]
pub(crate) struct Tokens(Arc<Mutex<Store>>);

impl Tokens {
    /// The session's token, minted on first use and the same one thereafter.
    #[cfg(test)]
    pub(crate) fn mint(&self, session: &str) -> String {
        self.mint_with(session, false)
    }

    /// The session's token, minted on first use, and held in the same critical section: a process is about to carry it, so a
    /// concurrent mint at capacity cannot evict it between the mint and the hold. The caller releases it with `hold(.., false)`.
    pub(crate) fn mint_held(&self, session: &str) -> String {
        self.mint_with(session, true)
    }

    fn mint_with(&self, session: &str, held: bool) -> String {
        let mut store = self.0.lock().unwrap();
        if let Some(at) = store.order.iter().position(|(s, _)| s == session) {
            // Re-inserted so the order stays least-recently-used first.
            let entry = store.order.remove(at);
            let token = entry.1.clone();
            store.order.push(entry);
            if held {
                *store.held.entry(token.clone()).or_default() += 1;
            }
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
                store.agy.remove(&token);
            }
        }
        let mut bytes = [0u8; 32];
        bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        store.by_digest.insert(digest(&token), session.to_owned());
        store.order.push((session.to_owned(), token.clone()));
        if held {
            *store.held.entry(token.clone()).or_default() += 1;
        }
        token
    }

    /// The session was renamed by its provider (an Antigravity ACP id, a Codex thread): its tokens follow it. A token a running
    /// process carries keeps working, now for the new name.
    pub(crate) fn rekey(&self, old: &str, new: &str) {
        if old == new {
            return;
        }
        let mut guard = self.0.lock().unwrap();
        let store = &mut *guard;
        for (session, token) in store.order.iter_mut() {
            if session == old {
                *session = new.to_owned();
                if let Some(bound) = store.by_digest.get_mut(&digest(token)) {
                    *bound = new.to_owned();
                }
            }
        }
    }

    /// The session a presented token grants, or `None`.
    pub(crate) fn resolve(&self, token: &str) -> Option<String> {
        if token.is_empty() || token.encode_utf16().count() > MAX_TOKEN_CHARS {
            return None;
        }
        self.0.lock().unwrap().by_digest.get(&digest(token)).cloned()
    }

    fn mark_antigravity(&self, token: &str) {
        self.0.lock().unwrap().agy.insert(token.to_owned());
    }

    fn is_antigravity(&self, token: &str) -> bool {
        self.0.lock().unwrap().agy.contains(token)
    }

    /// Every token of the session stops working (the session was deleted).
    pub(crate) fn revoke(&self, session: &str) {
        let mut guard = self.0.lock().unwrap();
        let store = &mut *guard;
        store.order.retain(|(s, token)| {
            let mine = s == session;
            if mine {
                store.by_digest.remove(&digest(token));
                store.held.remove(token);
                store.agy.remove(token);
            }
            !mine
        });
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
    /// The `--mcp-config` file a Claude process reads (`mcp_handoff`); Codex and Antigravity are handed the server another way.
    file: Option<crate::mcp_handoff::McpConfigFile>,
}

impl Access {
    /// The token is minted and held in one step and released by `Drop`, so a failure while the config is written gives it back.
    fn open(s: &Server, session: &str) -> Self {
        let port = s.loopback_port();
        Self { tokens: s.tab_tokens.clone(), token: s.tab_tokens.mint_held(session), url: format!("http://127.0.0.1:{port}/api/tab-tools-mcp"), file: None }
    }
    /// For a Claude process: its `--mcp-config` file.
    pub(crate) fn new(s: &Server, session: &str) -> io::Result<Self> {
        let mut access = Self::open(s, session);
        let config = json!({"mcpServers":{"ppm-tabs":{"type":"http","url":access.url,"headers":{"Authorization":format!("Bearer {}", access.token)},"timeout":TOOLS_TIMEOUT_MS}}});
        access.file = Some(crate::mcp_handoff::McpConfigFile::new(&s.home, config)?);
        Ok(access)
    }
    /// For a Codex thread or an Antigravity ACP session: no file, the server is described on the wire.
    pub(crate) fn remote(s: &Server, session: &str) -> Self {
        Self::open(s, session)
    }
    pub(crate) fn path(&self) -> &str {
        self.config_file().expect("made for a Claude process").path()
    }
    /// A Claude process's `--mcp-config` file; none for a Codex thread or an Antigravity session.
    pub(crate) fn config_file(&self) -> Option<&crate::mcp_handoff::McpConfigFile> {
        self.file.as_ref()
    }
    /// The token travels as a header over the app-server's pipe (`mcp_handoff::codex_http_headers`).
    pub(crate) fn thread_config(&self) -> Value {
        json!({"url":self.url,"http_headers":crate::mcp_handoff::codex_http_headers(&self.token),"enabled_tools":TAB_TOOLS,"default_tools_approval_mode":"approve","startup_timeout_sec":10,"tool_timeout_sec":CODEX_TOOLS_TIMEOUT_SEC})
    }
    /// `session/new` and `session/load`'s entry for the server (`agyMcpServers`).
    pub(crate) fn acp_descriptor(&self) -> Value {
        self.tokens.mark_antigravity(&self.token);
        json!({"type":"http","name":"ppm-tabs","url":self.url,"headers":[{"name":"Authorization","value":format!("Bearer {}", self.token)}]})
    }
    /// The chat was renamed by its provider: the token follows it, so a call after the rename still names the chat.
    pub(crate) fn rekey_session(&self, new_session: &str, old_session: &str) {
        self.tokens.rekey(old_session, new_session);
    }
}
impl Drop for Access {
    fn drop(&mut self) {
        self.tokens.hold(&self.token, false);
    }
}

fn definitions() -> Vec<Value> {
    let mut defs: Vec<Value> = serde_json::from_str(include_str!("tools.json")).unwrap();
    let at = defs.iter().position(|d| d["name"] == "journal_append").unwrap_or(defs.len());
    defs.splice(at..at, browser::definitions());
    defs
}

fn unavailable_reason(ai: &Value, wb: &Value, name: &str) -> Option<String> {
    if browser::is_browser_tool(name) {
        return browser::unavailable(wb).map(str::to_owned);
    }
    (!tool_on(ai, name)).then(|| format!("The user turned off {name} in PPM's settings (Settings → Tools), so it did nothing."))
}

/// `ppmToolOn` (`src/shared/ppm-tools.ts`): a switch the user set wins; a tool of a feature the tour introduces is off until the user
/// decides and then follows the feature's other switches; `open_file` and `open_preview` otherwise follow the single switch that
/// came before the per-tool ones (`ai.tab_tools`, off unless set); every other tool of this server is on.
pub(crate) fn tool_on(ai: &Value, name: &str) -> bool {
    if let Some(set) = ai["ppm_tools"][name].as_bool() {
        return set;
    }
    let intros: Vec<Value> = serde_json::from_str(include_str!("../bootstrap/intros.json")).unwrap();
    if intros.iter().filter_map(|i| i["tools"].as_array()).any(|tools| tools.iter().any(|t| t == name)) {
        return crate::collab::enabled(ai, name);
    }
    if matches!(name, "open_file" | "open_preview") {
        return ai["tab_tools"] == true;
    }
    true
}

/// Every tool this server defines, browser tools included, in its order.
pub(crate) fn tool_names() -> Vec<String> {
    definitions().iter().filter_map(|d| d["name"].as_str().map(str::to_owned)).collect()
}

/// The names `tools/list` returns for these settings (`ai`, `web_browser`): the endpoint's own filter.
pub(crate) fn listed_names(ai: &Value, wb: &Value) -> Vec<String> {
    tool_names().into_iter().filter(|n| unavailable_reason(ai, wb, n).is_none()).collect()
}

/// Whether a chat is given this server at all: at least one of its tools is on.
pub(crate) fn any_on(ai: &Value) -> bool {
    definitions()
        .iter()
        .filter_map(|d| d["name"].as_str())
        .filter(|n| !browser::is_browser_tool(n))
        .any(|n| tool_on(ai, n))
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
    let token = bearer_token(&req);
    // agy ends the call after 3 minutes: a card it is shown must give up before that.
    let answer_by = token.as_deref().is_some_and(|t| s.tab_tokens.is_antigravity(t)).then(|| tokio::time::Instant::now() + crate::collab::AGY_ANSWER_WITHIN - browser::AGY_WORK_AFTER_CARD);
    let Some(session) = token.and_then(|t| s.tab_tokens.resolve(&t)) else {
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
            let settings = api::db(s.clone(), |db| {
                let read = |key: &str| -> Result<Value, api::Failure> {
                    let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0)).optional()?;
                    Ok(serde_json::from_str::<Value>(raw.as_deref().unwrap_or("{}"))?)
                };
                Ok((read("ai")?, read("web_browser")?))
            })
            .await;
            let Ok((ai, wb)) = settings else {
                return Json(err(id, -32603, "Internal error")).into_response();
            };
            let defs = definitions();
            if method == "tools/list" {
                json!({"tools": defs.iter().filter(|d| unavailable_reason(&ai, &wb, d["name"].as_str().unwrap_or("")).is_none()).collect::<Vec<_>>()})
            } else {
                let name = params["name"].as_str();
                let Some(tool) = name.filter(|n| defs.iter().any(|d| d["name"] == *n)) else {
                    let shown: String = if params.get("name").is_none() { "undefined".into() } else { js_string(&params["name"]).chars().take(60).collect() };
                    return Json(err(id, -32602, &format!("Unknown tool: {shown}"))).into_response();
                };
                if let Some(reason) = unavailable_reason(&ai, &wb, tool) {
                    text_result(&reason, true)
                } else {
                    let outcome = if browser::is_browser_tool(tool) {
                        let args = if params["arguments"].is_object() { params["arguments"].clone() } else { json!({}) };
                        crate::collab::ANSWER_BY.scope(answer_by, browser::call(&s, &session, &wb, tool, &args)).await
                    } else {
                        call(&s, &session, &ai, tool, &params["arguments"]).await
                    };
                    match outcome {
                        Ok(v) => v,
                        Err(e) => {
                            log_error!("ppm-tabs", "{} failed (session {session}): {}", method.chars().take(60).collect::<String>(), e.1);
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

async fn call(s: &Server, session: &str, ai: &Value, tool: &str, args: &Value) -> Result<Value, api::Failure> {
    let args = if args.is_object() { args.clone() } else { json!({}) };
    if memory::TOOLS.contains(&tool) {
        return memory::call(s, session, ai, tool, &args).await;
    }
    if session_history::TOOLS.contains(&tool) {
        return session_history::call(s, session, tool, &args).await;
    }
    if journal::TOOLS.contains(&tool) {
        return journal::call(s, session, tool, &args).await;
    }
    if open_url::TOOLS.contains(&tool) {
        return open_url::call(s, session, &args).await;
    }
    if open_branch_review::TOOLS.contains(&tool) {
        return open_branch_review::call(s, session, &args).await;
    }
    if terminal::TOOLS.contains(&tool) {
        return terminal::call(s, session, ai, tool, &args).await;
    }
    if tabs::TOOLS.contains(&tool) {
        return tabs::call(s, session, tool, &args).await;
    }
    if references::TOOLS.contains(&tool) {
        return references::call(s, ai, &args).await;
    }
    if next_step::TOOLS.contains(&tool) {
        return Ok(next_step::call(session, &args));
    }
    if tool == "ppm_logs_search" {
        // The Assistant's own tool, with its checks, limits and redaction.
        return Ok(match crate::assistant::system_tools::call(s, session, tool, &args).await {
            Ok(text) => text_result(&text, false),
            Err(error) => text_result(&error, true),
        });
    }
    if tool == "usage_breakdown" {
        // ppm-rs's own: where Claude tokens went, read from the transcripts (`usage_breakdown/`).
        // A chat sees its own project's chats by name; the PPM Assistant sees every project's.
        let scope = crate::usage_breakdown::scope_for_session(s, session).await;
        return Ok(match crate::usage_breakdown::answer(s, &args, &scope).await {
            Ok(answer) => text_result(&answer.to_string(), false),
            Err(error) => text_result(&error, true),
        });
    }
    open::call(s, session, tool, &args).await
}

/// A deleted session: its token stops working and its tab calls' rate window goes.
pub(crate) fn forget_session(tokens: &Tokens, session: &str) {
    tokens.revoke(session);
    tab_open_broker().forget(session);
    open_url::forget(session);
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

    #[test]
    fn a_token_minted_held_survives_concurrent_eviction_at_capacity() {
        // Every thread mints a held token for its own session while the store is full of unheld ones: none may lose its token between
        // the mint and the process carrying it.
        let t = Tokens::default();
        for n in 0..MAX_TOKENS {
            t.mint(&format!("old{n}"));
        }
        let handles: Vec<_> = (0..64)
            .map(|n| {
                let t = t.clone();
                std::thread::spawn(move || {
                    let session = format!("new{n}");
                    let token = t.mint_held(&session);
                    for k in 0..50 {
                        t.mint(&format!("churn{n}-{k}"));
                    }
                    assert_eq!(t.resolve(&token).as_deref(), Some(session.as_str()), "a held token was evicted");
                    token
                })
            })
            .collect();
        let tokens: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        for token in &tokens {
            assert!(t.resolve(token).is_some());
        }
        // Released, they are evictable again and the store comes back down to its bound.
        for token in &tokens {
            t.hold(token, false);
        }
        t.mint("one-more");
        assert!(t.len() <= MAX_TOKENS + tokens.len());
    }

    #[test]
    fn a_released_token_is_evictable_and_an_unreleased_one_is_not() {
        let t = Tokens::default();
        let held = t.mint_held("held");
        for n in 0..MAX_TOKENS {
            t.mint(&format!("s{n}"));
        }
        assert_eq!(t.resolve(&held).as_deref(), Some("held"));
        t.hold(&held, false);
        for n in 0..MAX_TOKENS {
            t.mint(&format!("t{n}"));
        }
        assert_eq!(t.resolve(&held), None);
    }

    #[test]
    fn a_renamed_session_keeps_its_token_and_a_deleted_one_loses_every_token() {
        let t = Tokens::default();
        let token = t.mint_held("ppm-id");
        t.rekey("ppm-id", "agy-id");
        assert_eq!(t.resolve(&token).as_deref(), Some("agy-id"));
        assert_eq!(t.mint("agy-id"), token, "the renamed session's token is the one it already has");
        t.rekey("nobody", "x");
        // A token for the old name minted later (a reconnect before the rename was seen) goes with the session too.
        let second = t.mint("ppm-id");
        t.rekey("ppm-id", "agy-id");
        t.revoke("agy-id");
        assert_eq!((t.resolve(&token), t.resolve(&second)), (None, None));
        assert_eq!(t.len(), 0);
    }

    #[test]
    fn a_tool_of_an_introduced_feature_is_off_until_the_user_decides() {
        for tool in ["memory_search", "memory_write", "search_sessions", "find_references"] {
            assert!(!tool_on(&json!({}), tool), "{tool}");
            assert!(tool_on(&json!({"ppm_tools": {tool: true}}), tool));
            assert!(!tool_on(&json!({"ppm_tools": {tool: false}}), tool));
        }
        assert!(tool_on(&json!({"ppm_tools": {"memory_write": true}}), "memory_read"), "a sibling follows the feature once it is decided");
        assert!(tool_on(&json!({}), "open_url"));
    }

    #[test]
    fn every_chat_is_offered_ppm_logs_search_with_the_assistants_definition() {
        let defs = definitions();
        let mine = defs.iter().find(|d| d["name"] == "ppm_logs_search").expect("ppm-tabs serves ppm_logs_search");
        let assistant: Vec<Value> = serde_json::from_str(include_str!("../assistant/system-tools.json")).unwrap();
        let theirs = assistant.iter().find(|d| d["name"] == "ppm_logs_search").unwrap();
        assert_eq!(mine["inputSchema"], theirs["inputSchema"]);
        assert_eq!(mine["annotations"]["readOnlyHint"], true);
        assert!(TAB_TOOLS.contains(&"ppm_logs_search"), "a Codex thread is told it may use it");
        assert!(tool_on(&json!({}), "ppm_logs_search"), "on unless the user turns it off");
        assert!(!tool_on(&json!({"ppm_tools": {"ppm_logs_search": false}}), "ppm_logs_search"));
    }

    #[test]
    fn every_chat_is_offered_usage_breakdown_read_only_and_on_unless_switched_off() {
        let defs = definitions();
        let d = defs.iter().find(|d| d["name"] == "usage_breakdown").expect("ppm-tabs serves usage_breakdown");
        assert_eq!(d["annotations"]["readOnlyHint"], true);
        assert_eq!(d["inputSchema"]["properties"]["group_by"]["enum"], json!(["project", "chat", "model", "account"]));
        assert_eq!(d["inputSchema"]["required"], json!([]));
        assert!(TAB_TOOLS.contains(&"usage_breakdown"), "a Codex thread is told it may use it");
        assert!(tool_on(&json!({}), "usage_breakdown"));
        assert!(!tool_on(&json!({"ppm_tools": {"usage_breakdown": false}}), "usage_breakdown"));
        assert!(listed_names(&json!({}), &json!({})).iter().any(|n| n == "usage_breakdown"));
        assert!(!listed_names(&json!({"ppm_tools": {"usage_breakdown": false}}), &json!({})).iter().any(|n| n == "usage_breakdown"));
    }

    #[tokio::test]
    async fn usage_breakdown_refuses_a_bad_argument_as_a_tool_error_before_reading_anything() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        for bad in [json!({"hours": 0}), json!({"hours": 500}), json!({"top": 0}), json!({"group_by": "weekday"})] {
            let refused = call(&s, "chat-1", &json!({}), "usage_breakdown", &bad).await.unwrap();
            assert_eq!(refused["isError"], true, "{bad}: {refused}");
            let text = refused["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("must be"), "{text}");
        }
    }

    #[tokio::test]
    async fn a_chat_reads_the_logs_with_secrets_and_home_paths_taken_out() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
        std::fs::write(
            tmp.path().join("ppm.log"),
            format!("[{now}] [ERROR] [scheduler] tick failed: Authorization: Bearer {secret} in /home/alice/app\n[{now}] [INFO] [chat] unrelated\n"),
        )
        .unwrap();
        let found = call(&s, "chat-1", &json!({}), "ppm_logs_search", &json!({"pattern": "tick failed"})).await.unwrap();
        assert_eq!(found["isError"], Value::Null, "{found}");
        let text = found["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("tick failed") && text.contains("[REDACTED]"), "{text}");
        assert!(!text.contains(secret) && !text.contains("/home/alice") && !text.contains("unrelated"), "{text}");
        let refused = call(&s, "chat-1", &json!({}), "ppm_logs_search", &json!({"pattern": "(a+)+", "regex": true})).await.unwrap();
        assert_eq!(refused["isError"], true, "an unsafe pattern is refused as for the Assistant: {refused}");
    }

    async fn pending_card(s: &Server, session: &str) -> String {
        for _ in 0..500 {
            if let Some(id) = s.collab_approvals.pending_id_for(session) {
                return id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("no card appeared for {session}");
    }

    fn open_a_page(token: &str) -> Request {
        let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":"http://example.com/"}}});
        Request::builder()
            .method("POST")
            .uri("/api/tab-tools-mcp")
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::from(body.to_string()))
            .unwrap()
    }

    /// ppm/271: agy ends every MCP call after 3 minutes, so the browser's card it is shown gives up before that,
    /// as its other cards do; a Claude chat's card waits the full hour. A call that is dropped (the turn stopped,
    /// the CLI gone) takes its card with it, so nothing can be allowed afterwards.
    #[tokio::test]
    async fn a_browser_card_waits_as_long_as_its_caller_can_and_goes_with_the_call() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        crate::api::db(s.clone(), |db| {
            db.execute(
                "INSERT INTO settings(key,value) VALUES('web_browser',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [json!({"enabled": true, "aiControl": true}).to_string()],
            )?;
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('proj','/tmp/proj',0)", [])?;
            for id in ["agy-1", "claude-1"] {
                db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'proj','New Chat','2026-12-09T00:00:00.000Z')", [id])?;
            }
            Ok(())
        })
        .await
        .map_err(|e| e.1)
        .unwrap();
        let _agy = s.chats.insert_test_handle(&s, "proj", proj.clone(), "agy-1", "thinking");
        let _claude = s.chats.insert_test_handle(&s, "proj", proj.clone(), "claude-1", "thinking");
        let agy_token = Access::remote(&s, "agy-1").acp_descriptor()["headers"][0]["value"]
            .as_str().unwrap().trim_start_matches("Bearer ").to_owned();
        let claude_token = s.tab_tokens.mint("claude-1");

        for (session, token, at_most_ms) in [("agy-1", &agy_token, 145_000), ("claude-1", &claude_token, 3_600_000)] {
            let task = tokio::spawn(handle(State(s.clone()), open_a_page(token)));
            let id = pending_card(&s, session).await;
            let left = s.collab_approvals.expires_at(&id).unwrap() - crate::assistant::startup::now_ms();
            assert!(left <= at_most_ms && left > at_most_ms - 20_000, "{session}: the card waits {left} ms");
            task.abort();
            let _ = task.await;
            assert!(!s.collab_approvals.has(&id), "{session}: the card outlived its call");
        }
    }
}
