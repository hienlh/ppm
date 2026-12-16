//! Tells when a chat's call to an MCP server was refused for want of a sign-in (TS `chat-mcp-blocked-calls.ts`, ppm/259):
//! the one moment a sign-in notice is made (`waiting_cards::raise_mcp_sign_in`). Two ways:
//!
//! - `refused`: the chat called a tool of a server its CLI reported as `needs-auth` at init (the CLI offers such a server
//!   only an authenticate stand-in, which cannot finish in a chat with no terminal). Certain: told at once.
//! - `suspect`: a call to a server that counted as connected came back as an error whose words look like an expired or
//!   revoked sign-in. Words are not proof — a database's "password authentication failed" or a fetched page's 401 read the
//!   same — so the caller asks the chat's own CLI to reconnect that server and tells only when it then reports `needs-auth`.
//!
//! PPM's own servers (`ppm-db`, `ppm-sessions`, …) are never told: they have no sign-in. A server that is only configured,
//! and never called, is never told either. Each server is told once per chat while PPM runs (a notice the user dismissed
//! does not come back for the same chat), and each is checked at most once per chat while PPM runs. Signing in clears
//! both (`signed_in`).
use crate::assistant::mcp_sign_in_card::{looks_like_mcp_auth_failure, mcp_server_of_tool};
use serde_json::Value;
use std::collections::HashSet;

/// The most in-flight MCP calls remembered; past it the oldest are forgotten.
const IN_FLIGHT_MAX: usize = 200;

/// PPM's own MCP servers: no OAuth, so never a sign-in to ask for.
pub fn is_ppm_own_mcp_server(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() > 3 && b[..3].eq_ignore_ascii_case(b"ppm") && matches!(b[3], b'-' | b'_')
}

/// One chat's MCP call bookkeeping, kept in its `Preview`.
#[derive(Default, Debug)]
pub struct McpCalls {
    /// MCP calls still waiting for their result, oldest first: tool-use id → tool name.
    in_flight: Vec<(String, String)>,
    /// Servers this chat was already told about.
    noticed: HashSet<String>,
    /// Servers whose unauthorized-looking error was already checked with the CLI.
    checked: HashSet<String>,
}

/// What one event says.
#[derive(Default, Debug, PartialEq)]
pub struct Blocked {
    pub refused: Vec<String>,
    pub suspect: Vec<String>,
}

impl McpCalls {
    fn told(&mut self, server: Option<String>) -> Vec<String> {
        match server {
            Some(s) if !is_ppm_own_mcp_server(&s) && self.noticed.insert(s.clone()) => vec![s],
            _ => Vec::new(),
        }
    }

    /// Marks a call to a server refused for want of a sign-in, confirmed by the CLI: told once.
    pub fn confirm_refusal(&mut self, server: &str) -> Vec<String> {
        self.told(Some(server.to_owned()))
    }

    /// Signed in again: a later refusal is news once more.
    pub fn signed_in(&mut self, server: &str) {
        self.noticed.remove(server);
        self.checked.remove(server);
    }

    /// What this event says: a call `refused` for want of a sign-in (each told once), or a call whose error `suspect`s one,
    /// to be checked with the CLI (each checked once). Both empty for anything else. `needs_auth` and `connected` are the
    /// servers the chat's CLI last reported so.
    pub fn blocked(&mut self, needs_auth: &[String], connected: &[String], ev: &Value) -> Blocked {
        match ev["type"].as_str() {
            Some("tool_use") => {
                let Some(tool) = ev["tool"].as_str().filter(|t| t.starts_with("mcp__")) else { return Blocked::default() };
                if let Some(server) = mcp_server_of_tool(tool, needs_auth) {
                    return Blocked { refused: self.told(Some(server)), suspect: Vec::new() };
                }
                if let Some(id) = ev["toolUseId"].as_str() {
                    match self.in_flight.iter_mut().find(|(i, _)| i == id) {
                        Some(call) => call.1 = tool.to_owned(),
                        None => self.in_flight.push((id.to_owned(), tool.to_owned())),
                    }
                    if self.in_flight.len() > IN_FLIGHT_MAX {
                        self.in_flight.remove(0);
                    }
                }
                Blocked::default()
            }
            Some("tool_result") => {
                let Some(id) = ev["toolUseId"].as_str() else { return Blocked::default() };
                let Some(at) = self.in_flight.iter().position(|(i, _)| i == id) else { return Blocked::default() };
                let (_, tool) = self.in_flight.remove(at);
                if ev["isError"] != true || !looks_like_mcp_auth_failure(&ev["output"]) {
                    return Blocked::default();
                }
                let Some(server) = mcp_server_of_tool(&tool, connected.iter().chain(needs_auth)) else { return Blocked::default() };
                if is_ppm_own_mcp_server(&server) || self.noticed.contains(&server) || !self.checked.insert(server.clone()) {
                    return Blocked::default();
                }
                Blocked { refused: Vec::new(), suspect: vec![server] }
            }
            _ => Blocked::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| (*s).to_owned()).collect()
    }
    fn use_(tool: &str, id: &str) -> Value {
        json!({"type": "tool_use", "tool": tool, "toolUseId": id, "input": {}})
    }
    fn result(id: &str, is_error: bool, output: &str) -> Value {
        json!({"type": "tool_result", "toolUseId": id, "isError": is_error, "output": output})
    }

    #[test]
    fn a_call_to_a_server_needing_a_sign_in_is_refused_once_per_chat() {
        let mut calls = McpCalls::default();
        let (needs, conn) = (names(&["linear"]), names(&["slack"]));
        assert_eq!(calls.blocked(&needs, &conn, &use_("mcp__linear__list", "t1")).refused, ["linear"]);
        assert_eq!(calls.blocked(&needs, &conn, &use_("mcp__linear__get", "t2")), Blocked::default());
        // A configured server never called, an ordinary tool and PPM's own servers are never told.
        assert_eq!(calls.blocked(&needs, &conn, &use_("Bash", "t3")), Blocked::default());
        let own = names(&["ppm-db", "PPM_tabs"]);
        assert_eq!(calls.blocked(&own, &conn, &use_("mcp__ppm-db__db_query", "t4")), Blocked::default());
        assert_eq!(calls.blocked(&own, &conn, &use_("mcp__PPM_tabs__x", "t5")), Blocked::default());
        // Signing in makes a later refusal news again.
        calls.signed_in("linear");
        assert_eq!(calls.blocked(&needs, &conn, &use_("mcp__linear__list", "t6")).refused, ["linear"]);
    }

    #[test]
    fn an_unauthorized_error_from_a_connected_server_is_checked_once() {
        let mut calls = McpCalls::default();
        let (needs, conn) = (Vec::new(), names(&["slack", "ppm-sessions"]));
        calls.blocked(&needs, &conn, &use_("mcp__slack__post", "t1"));
        assert_eq!(calls.blocked(&needs, &conn, &result("t1", true, "Error: 401 Unauthorized")).suspect, ["slack"]);
        // Checked already: the next one is left alone.
        calls.blocked(&needs, &conn, &use_("mcp__slack__post", "t2"));
        assert_eq!(calls.blocked(&needs, &conn, &result("t2", true, "invalid_auth")), Blocked::default());
        // Not an error, other words, an unknown id, PPM's own server: nothing.
        calls.blocked(&needs, &conn, &use_("mcp__slack__read", "t3"));
        calls.signed_in("slack");
        assert_eq!(calls.blocked(&needs, &conn, &result("t3", false, "unauthorized")), Blocked::default());
        calls.blocked(&needs, &conn, &use_("mcp__slack__read", "t4"));
        assert_eq!(calls.blocked(&needs, &conn, &result("t4", true, "timeout")), Blocked::default());
        assert_eq!(calls.blocked(&needs, &conn, &result("nope", true, "unauthorized")), Blocked::default());
        calls.blocked(&needs, &conn, &use_("mcp__ppm-sessions__send_to_session", "t5"));
        assert_eq!(calls.blocked(&needs, &conn, &result("t5", true, "unauthorized")), Blocked::default());
        // Confirmed by the CLI: told once; a server told already is not checked again.
        assert_eq!(calls.confirm_refusal("slack"), ["slack"]);
        assert!(calls.confirm_refusal("slack").is_empty());
        calls.blocked(&needs, &conn, &use_("mcp__slack__read", "t6"));
        assert_eq!(calls.blocked(&needs, &conn, &result("t6", true, "unauthorized")), Blocked::default());
    }

    #[test]
    fn at_most_two_hundred_calls_are_remembered() {
        let mut calls = McpCalls::default();
        let conn = names(&["slack"]);
        for i in 0..=IN_FLIGHT_MAX {
            calls.blocked(&[], &conn, &use_("mcp__slack__post", &format!("t{i}")));
        }
        assert_eq!(calls.in_flight.len(), IN_FLIGHT_MAX);
        // The oldest was forgotten.
        assert_eq!(calls.blocked(&[], &conn, &result("t0", true, "unauthorized")), Blocked::default());
        assert_eq!(calls.blocked(&[], &conn, &result("t1", true, "unauthorized")).suspect, ["slack"]);
    }
}
