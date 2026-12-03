//! Pull request creation and PR/issue commenting exemptions.
//! Exact port of `src/services/smart-approval/pr-discussion.ts` (TS `76b70b9d1`).

use super::{
    shell_words::simple_commands,
    smart_call::{mcp_parts, SmartCall},
};
use regex::Regex;
use std::sync::LazyLock;

pub(crate) static PR_API_COMMENT_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|/)(pulls|issues)/[0-9]+/comments(/[0-9]+/replies)?$|(^|/)pulls/comments/[0-9]+/replies$")
        .unwrap()
});

static GITHUB_PR_TOOLS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(create_pull_request|update_pull_request|add_issue_comment|add_pull_request_review_comment|add_comment_to_pending_review|add_reply_to_pull_request_comment|create_pending_pull_request_review|submit_pending_pull_request_review|create_and_submit_pull_request_review|pull_request_review_write)$").unwrap()
});

/// `gh pr create|comment|review|edit`, `gh issue comment`, and `gh api` PR/issue comments/replies.
/// Only a command that does nothing else counts (no chaining).
pub(crate) fn is_pr_discussion_command(command: &str) -> bool {
    let commands = simple_commands(command, false);
    if commands.len() != 1 {
        return false;
    }
    let words = &commands[0];
    let prog = words.first().map(String::as_str).unwrap_or("");
    let sub = words.get(1).map(String::as_str).unwrap_or("");
    let verb = words.get(2).map(String::as_str).unwrap_or("");
    if prog != "gh" {
        return false;
    }
    if sub == "api" {
        return words[2..].iter().any(|a| PR_API_COMMENT_PATH.is_match(a));
    }
    (sub == "pr" && matches!(verb, "create" | "comment" | "review" | "edit"))
        || (sub == "issue" && verb == "comment")
}

/// A GitHub MCP server's tools that open a pull request or comment on one or on an issue.
pub(crate) fn is_pr_discussion_tool(tool: &str) -> bool {
    let Some((server, name)) = mcp_parts(tool) else {
        return false;
    };
    server.to_ascii_lowercase().contains("github") && GITHUB_PR_TOOLS.is_match(&name)
}

/// Why the call is a PR/issue discussion action, or `None`.
pub(crate) fn pr_discussion_reason(call: &SmartCall) -> Option<&'static str> {
    match call {
        SmartCall::Shell { command, .. } if is_pr_discussion_command(command) => {
            Some("it opens or comments on a pull request or issue")
        }
        SmartCall::Tool { tool, .. } if is_pr_discussion_tool(tool) => {
            Some("it opens or comments on a pull request or issue")
        }
        _ => None,
    }
}
