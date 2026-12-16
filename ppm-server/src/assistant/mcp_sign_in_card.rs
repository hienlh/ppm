//! The MCP sign-in notice's rules (TS `src/shared/mcp-sign-in-card.ts`, ppm/259): which card it is, which chats it stands
//! for, and which tool call says a chat was blocked for want of a sign-in.
//!
//! Signing in to an MCP server never waits on the user: they sign in when they need the server, from Settings or the
//! chat's sign-in bar. So the notice is no approval. It is a `failed` card (a tool call failed), outside the waiting
//! counts, never sent to the phone, dismissed with one press, and made only when a chat actually called one of the
//! server's tools and was refused for want of a sign-in. One per server, however many chats ran into it.
//!
//! Cards made before this (an `approval` with `answerInPpm: "mcp_sign_in"`) are still recognised, so they can be closed.
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

/// The kind a sign-in notice is filed under: a call failed, and nothing waits on the user.
pub const MCP_SIGN_IN_NOTICE_KIND: &str = "failed";

/// Kinds the user may dismiss (TS `DISMISSABLE_CARD_KINDS`).
pub const DISMISSABLE_CARD_KINDS: [&str; 5] = ["needs_decision", "urgent", "done", "failed", "budget"];

/// A sign-in card made before notices: an approval counted as waiting, closed when PPM starts.
pub fn is_legacy_mcp_sign_in_card(card: &Value) -> bool {
    card["kind"] == "approval" && card["payload"]["answerInPpm"] == "mcp_sign_in"
}

/// Whether the card is about an MCP server that needs a sign-in (a notice, or a legacy card).
pub fn is_mcp_sign_in_card(card: &Value) -> bool {
    if is_legacy_mcp_sign_in_card(card) {
        return true;
    }
    card["kind"] == MCP_SIGN_IN_NOTICE_KIND && card["payload"]["mcpServer"].as_str().is_some_and(|s| !s.is_empty())
}

/// Whether the user may dismiss the card: a report, or an MCP sign-in card.
pub fn card_dismissable(card: &Value) -> bool {
    DISMISSABLE_CARD_KINDS.contains(&card["kind"].as_str().unwrap_or("")) || is_mcp_sign_in_card(card)
}

/// The chats a sign-in card stands for (`McpSignInChat[]`). A card made before `mcpChats` existed stands for its own chat
/// only, with the project it was filed under.
pub fn mcp_sign_in_chats(card: &Value) -> Vec<Value> {
    if let Some(chats) = card["payload"]["mcpChats"].as_array().filter(|a| !a.is_empty()) {
        return chats.clone();
    }
    let Some(session_id) = card["sessionId"].as_str() else { return Vec::new() };
    // A stored row keeps the project's name in its payload; a card shown to a screen, beside it.
    let project = card["projectName"].as_str().or_else(|| card["payload"]["projectName"].as_str());
    let mut chat = json!({"sessionId": session_id, "projectName": project});
    let own = &card["payload"]["chat"];
    if own.is_object() {
        chat["title"] = own["title"].clone();
        chat["providerId"] = own["providerId"].clone();
    }
    vec![chat]
}

/// The prefixes the CLI gives a server's tools (`mcp__<server>__<tool>`). The name is normalised the way the CLI does it:
/// anything but letters, digits, `_` and `-` becomes `_`; a claude.ai connector's name also has its runs of `_` collapsed
/// and its ends trimmed, so both are tried.
pub fn mcp_tool_prefixes(server: &str) -> Vec<String> {
    let plain: String = server.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    let mut collapsed = String::with_capacity(plain.len());
    for c in plain.chars() {
        if c == '_' && collapsed.ends_with('_') {
            continue;
        }
        collapsed.push(c);
    }
    let collapsed = collapsed.strip_prefix('_').unwrap_or(&collapsed);
    let collapsed = collapsed.strip_suffix('_').unwrap_or(collapsed).to_owned();
    let mut names = vec![plain];
    if !names.contains(&collapsed) {
        names.push(collapsed);
    }
    names.into_iter().filter(|n| !n.is_empty()).map(|n| format!("mcp__{n}__")).collect()
}

/// Which of `servers` the tool belongs to; None for a tool of none of them (or not an MCP tool).
pub fn mcp_server_of_tool<'a>(tool: &str, servers: impl IntoIterator<Item = &'a String>) -> Option<String> {
    if !tool.starts_with("mcp__") {
        return None;
    }
    servers.into_iter().find(|server| mcp_tool_prefixes(server).iter().any(|p| tool.starts_with(p.as_str()))).cloned()
}

static AUTH_FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    // JS `\b` is an ASCII word boundary; `(?-u:\b)` is the same here.
    Regex::new(
        r"(?i)(?-u:\b)401(?-u:\b)[^\n]{0,40}(?-u:\b)(?:unauthori|auth)|unauthori[sz]ed|unauthenticated|needs[- ]auth|not (?:signed in|authenticated)|not_authed|invalid_auth|authentication (?:required|failed)|invalid[_ ]token|bad credentials|token (?:has )?expired|re-?authenticate",
    )
    .expect("a valid pattern")
});

/// Whether an MCP tool's error reads like a lost sign-in: an expired or revoked token answers a call with a 401 while the
/// server still counts as connected. Words only — a database's "password authentication failed" matches too — so a match
/// is only a reason to ask the CLI (`chat/mcp_blocked_calls.rs`), never a notice by itself. Only the first 4000 UTF-16
/// units are read, as TS's `slice(0, 4000)`.
pub fn looks_like_mcp_auth_failure(text: &Value) -> bool {
    let Some(text) = text.as_str() else { return false };
    let mut units = 0;
    let end = text
        .char_indices()
        .find(|(_, c)| {
            units += c.len_utf16();
            units > 4000
        })
        .map_or(text.len(), |(i, _)| i);
    AUTH_FAILURE.is_match(&text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_and_a_legacy_card_are_sign_in_cards_and_dismissable() {
        let notice = json!({"kind": "failed", "payload": {"mcpServer": "linear"}});
        let legacy = json!({"kind": "approval", "payload": {"answerInPpm": "mcp_sign_in", "mcpServer": "linear"}});
        let report = json!({"kind": "failed", "payload": {}});
        let approval = json!({"kind": "approval", "payload": {"requestId": "r1"}});
        assert!(is_mcp_sign_in_card(&notice) && is_mcp_sign_in_card(&legacy));
        assert!(!is_mcp_sign_in_card(&report) && !is_mcp_sign_in_card(&approval));
        assert!(!is_mcp_sign_in_card(&json!({"kind": "failed", "payload": {"mcpServer": ""}})));
        assert!(is_legacy_mcp_sign_in_card(&legacy) && !is_legacy_mcp_sign_in_card(&notice));
        assert!(card_dismissable(&notice) && card_dismissable(&legacy) && card_dismissable(&report));
        assert!(!card_dismissable(&approval));
        // Outside the waiting counts.
        assert!(!super::super::card_store::is_waiting(&json!({"status": "open", "kind": "failed", "payload": {"mcpServer": "linear"}})));
    }

    #[test]
    fn a_card_without_mcp_chats_stands_for_its_own_chat() {
        let old = json!({"sessionId": "s1", "projectName": null, "payload": {"projectName": "app", "chat": {"title": "Fix", "providerId": "claude"}}});
        assert_eq!(mcp_sign_in_chats(&old), vec![json!({"sessionId": "s1", "projectName": "app", "title": "Fix", "providerId": "claude"})]);
        let shown = json!({"sessionId": "s1", "projectName": "web", "payload": {}});
        assert_eq!(mcp_sign_in_chats(&shown), vec![json!({"sessionId": "s1", "projectName": "web"})]);
        let many = json!({"sessionId": "s1", "payload": {"mcpChats": [{"sessionId": "s2", "projectName": "a"}]}});
        assert_eq!(mcp_sign_in_chats(&many), vec![json!({"sessionId": "s2", "projectName": "a"})]);
        assert!(mcp_sign_in_chats(&json!({"sessionId": null, "payload": {}})).is_empty());
    }

    #[test]
    fn tools_are_matched_to_their_server_as_the_cli_names_them() {
        assert_eq!(mcp_tool_prefixes("linear"), ["mcp__linear__"]);
        assert_eq!(mcp_tool_prefixes("claude.ai Linear"), ["mcp__claude_ai_Linear__"]);
        assert_eq!(mcp_tool_prefixes("  a..b  "), ["mcp____a__b____", "mcp__a_b__"]);
        let servers = vec!["slack".to_owned(), "claude.ai Linear".to_owned()];
        assert_eq!(mcp_server_of_tool("mcp__slack__post", &servers).as_deref(), Some("slack"));
        assert_eq!(mcp_server_of_tool("mcp__claude_ai_Linear__list", &servers).as_deref(), Some("claude.ai Linear"));
        assert_eq!(mcp_server_of_tool("Bash", &servers), None);
        assert_eq!(mcp_server_of_tool("mcp__github__x", &servers), None);
    }

    #[test]
    fn auth_failure_words_are_recognised_and_others_are_not() {
        for yes in ["Error: 401 Unauthorized", "HTTP 401: auth required", "invalid_auth", "Token has expired", "please re-authenticate", "NOT SIGNED IN", "needs-auth"] {
            assert!(looks_like_mcp_auth_failure(&json!(yes)), "{yes}");
        }
        for yes in ["Error: HTTP 401 Unauthorized", "invalid_token: the access token expired", "Slack error: invalid_auth", "Request had invalid authentication credentials: UNAUTHENTICATED"] {
            assert!(looks_like_mcp_auth_failure(&json!(yes)), "{yes}");
        }
        for no in ["404 not found", "timeout", "4011 records", "author: x", "Error at line 401: unexpected token", "Test 'NX-12' not found"] {
            assert!(!looks_like_mcp_auth_failure(&json!(no)), "{no}");
        }
        assert!(!looks_like_mcp_auth_failure(&json!(null)));
        // Past the first 4000 units nothing is read.
        assert!(!looks_like_mcp_auth_failure(&json!(format!("{}unauthorized", "x".repeat(4000)))));
        assert!(looks_like_mcp_auth_failure(&json!(format!("{}unauthorized", "x".repeat(3988)))));
    }
}
