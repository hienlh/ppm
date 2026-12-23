//! Tool requests on a subscription (OAuth) account: `/proxy/v1/messages` passes them straight to Anthropic.
//!
//! The SDK bridge answers OAuth requests with a plan-mode Claude CLI on this machine, so a client's `tools` would be
//! lost and the model would say it is in plan mode. A client that sends `tools` (or a `tool_use`/`tool_result`
//! block) runs its tools itself, so its request goes upstream as sent, with the account's OAuth credential, and the
//! stream comes back untouched. Nothing runs on this machine for it: no CLI, no SDK host, no proxy workspace.
use super::agent::{acquire_slot_in, TurnSlot};
use super::format::json_response;
use crate::Server;
use axum::{http::StatusCode, response::Response};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

/// The `config` row of the switch (`"true"` / `"false"`, as `proxy_enabled`). Off unless the user switched it on:
/// passing tool requests through gives whoever holds the proxy key raw use of a subscription account.
pub const TOOL_PASSTHROUGH_CONFIG_KEY: &str = "proxy_oauth_tool_passthrough";
/// The Settings route that flips only this switch, for the API Proxy pane and the Assistant's settings tools.
pub const TOOL_PASSTHROUGH_ROUTE: &str = "/api/settings/proxy/oauth-tool-passthrough";

/// Whether the user switched tool pass-through on.
pub fn tool_passthrough_on(db: &Connection) -> bool {
    db.query_row("SELECT value FROM config WHERE key=?1", [TOOL_PASSTHROUGH_CONFIG_KEY], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .as_deref()
        == Some("true")
}

/// The answer to a subscription tool request while the switch is off: a refusal that names the switch, never the
/// plan-mode bridge (which would drop the tools without a word).
pub(super) fn tool_passthrough_off() -> Response {
    json_response(
        StatusCode::FORBIDDEN,
        json!({ "type": "error", "error": { "type": "permission_error", "message": "PPM proxy: this request carries tools, and the Claude account it would use is a subscription account. Passing such requests straight to Anthropic is off on this PPM. Its owner can switch it on in Settings → API Proxy → \"Pass tool requests through on subscription accounts\" (setting proxy.oauth_tool_passthrough). PPM does not answer tool requests through its plan-mode bridge." } }),
    )
}

const ANTHROPIC_API_BASE: &str = "https://api.anthropic.com";

/// The beta Anthropic asks for on an OAuth (subscription) bearer token.
pub(super) const OAUTH_BETA: &str = "oauth-2025-04-20";

/// Tool-request streams passed through at once. A pass-through is one `curl` here, far lighter than a bridge turn
/// (capped at 4), so the cap is higher; it still exists because a proxy-key holder could otherwise flood the
/// subscription accounts PPM's own chats use, and a request flood has wedged the server before.
pub const MAX_CONCURRENT_PASSTHROUGH_STREAMS: usize = 16;

/// Added to an upstream error's message on a tool pass-through, so the caller knows PPM did not fall back.
pub(super) const TOOL_PASSTHROUGH_ERROR_NOTE: &str = " (PPM proxy: this tool request was passed straight to Anthropic on a Claude subscription account; PPM does not answer tool requests through its plan-mode bridge.)";

/// Upstream error bodies read whole to add the note; a larger one is passed on as it came.
pub(super) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

#[cfg(test)]
tokio::task_local! { pub(crate) static TEST_UPSTREAM_BASE: String; }

/// Where `/v1/...` requests go: Anthropic, or a test's fake upstream.
pub(super) fn api_base() -> String {
    #[cfg(test)]
    if let Ok(base) = TEST_UPSTREAM_BASE.try_with(Clone::clone) {
        return base;
    }
    ANTHROPIC_API_BASE.to_string()
}

/// The client declared tools of its own (a non-empty `tools` array).
pub fn has_client_tools(body: &Value) -> bool {
    body["tools"].as_array().is_some_and(|t| !t.is_empty())
}

/// A request from a client that runs its own tools: it declares tools, or its history holds a tool call or result.
pub fn is_tool_request(body: &Value) -> bool {
    has_client_tools(body)
        || body["messages"].as_array().into_iter().flatten().any(|m| {
            m["content"].as_array().into_iter().flatten().any(|b| {
                matches!(b["type"].as_str(), Some("tool_use" | "tool_result"))
            })
        })
}

fn header<'a>(req_headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    req_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

/// The caller's `anthropic-beta` list with the OAuth beta added when it is missing.
pub(super) fn with_oauth_beta(caller: Option<&str>) -> String {
    let mut betas: Vec<&str> = caller
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .collect();
    if !betas.contains(&OAUTH_BETA) {
        betas.push(OAUTH_BETA);
    }
    betas.join(",")
}

/// Headers for the upstream request. `req_headers` holds only what `collect_anthropic_headers` picked from the
/// caller, never its `authorization` or `x-api-key` (the proxy key): the only credential sent is the account's.
/// An API key goes in `x-api-key` as before. An OAuth token goes in `Authorization: Bearer` with the OAuth beta,
/// and the caller's own `user-agent` and `x-app` are forwarded as sent: PPM does not make up a client identity.
pub(super) fn upstream_headers(req_headers: &[(String, String)], token: &str) -> Vec<(String, String)> {
    let oauth = token.starts_with("sk-ant-oat");
    let mut out = vec![("Content-Type".to_string(), "application/json".to_string())];
    let agent = if oauth { header(req_headers, "user-agent") } else { None };
    out.push(("User-Agent".into(), agent.unwrap_or("ppm-proxy/1.0").into()));
    if oauth {
        out.push(("Authorization".into(), format!("Bearer {token}")));
        if let Some(app) = header(req_headers, "x-app") {
            out.push(("x-app".into(), app.into()));
        }
    } else {
        out.push(("x-api-key".into(), token.into()));
    }
    if let Some(version) = header(req_headers, "anthropic-version") {
        out.push(("anthropic-version".into(), version.into()));
    }
    let caller_beta = header(req_headers, "anthropic-beta");
    if oauth {
        out.push(("anthropic-beta".into(), with_oauth_beta(caller_beta)));
    } else if let Some(beta) = caller_beta {
        out.push(("anthropic-beta".into(), beta.into()));
    }
    out
}

/// Upstream response headers handed back to the caller: what a client reads to pace itself and report errors.
pub(super) fn is_returned_header(name: &str) -> bool {
    matches!(name, "content-type" | "x-request-id" | "request-id" | "retry-after")
        || name.starts_with("anthropic-ratelimit-")
}

/// An upstream error body with `note` added to `error.message`; `None` (pass it on as it came) when it is not
/// Anthropic's JSON error shape or is too large.
pub(super) fn error_body_with_note(body: &[u8], note: &str) -> Option<Vec<u8>> {
    if body.len() > MAX_ERROR_BODY_BYTES {
        return None;
    }
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let message = v.get("error")?.get("message")?.as_str()?.to_string();
    v["error"]["message"] = Value::from(format!("{message}{note}"));
    serde_json::to_vec(&v).ok()
}

/// A place for one tool pass-through stream, separate from the bridge's places.
pub(super) fn acquire_passthrough_slot(s: &Server) -> Result<TurnSlot, String> {
    acquire_slot_in(&s.proxy.passthrough_streams, MAX_CONCURRENT_PASSTHROUGH_STREAMS)
}
