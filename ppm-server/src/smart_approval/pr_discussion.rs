//! Pull request creation and PR/issue commenting exemptions.
//! Exact port of `src/services/smart-approval/pr-discussion.ts` (TS `76b70b9d1`).

use super::{
    shell_groups::{MARK_CLOSE, MARK_OPEN_INLINE, MARK_OPEN_SUBSHELL, MARK_TOO_DEEP, MARK_UNREADABLE},
    shell_words::{split_commands, split_commands_raw, Dialect},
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
    // A body written as `"$(cat <<'EOF' … EOF)"` is still one command. What runs inside a group may only print text it
    // was given: `cat` of a heredoc (no file), `echo`, `printf`, read as written (no wrapper such as `npx`) and with no
    // redirection.
    let mut depth = 0usize;
    let mut raw_top: Vec<Vec<String>> = Vec::new();
    for words in split_commands_raw(command, Dialect::Bash) {
        match words.first().map(String::as_str) {
            Some(MARK_OPEN_SUBSHELL | MARK_OPEN_INLINE) => depth += 1,
            Some(MARK_CLOSE) => depth = depth.saturating_sub(1),
            Some(MARK_TOO_DEEP | MARK_UNREADABLE) => return false,
            _ if depth == 0 => raw_top.push(words),
            Some(prog) if depth > 0 => {
                let prints = match prog {
                    "cat" => words.len() == 1,
                    "echo" | "printf" => true,
                    _ => false,
                };
                if !prints || words.iter().any(|w| w.contains(['<', '>'])) {
                    return false;
                }
            }
            _ => {}
        }
    }
    let top: Vec<Vec<String>> = split_commands(command, Dialect::Bash)
        .into_iter()
        .scan(0usize, |depth, words| {
            let first = words.first().map(String::as_str);
            match first {
                Some(MARK_OPEN_SUBSHELL | MARK_OPEN_INLINE) => *depth += 1,
                Some(MARK_CLOSE) => *depth = depth.saturating_sub(1),
                _ => {}
            }
            Some((*depth == 0 && !matches!(first, Some(MARK_CLOSE | MARK_TOO_DEEP))).then_some(words))
        })
        .flatten()
        .collect();
    if top.len() != 1 {
        return false;
    }
    // As written, the command is `gh` itself (no assignment, wrapper or path such as `./gh`), and it posts no file:
    // `-F`/`--body-file`/`--input` and `@file` read one.
    let Some(raw) = raw_top.first().filter(|_| raw_top.len() == 1) else {
        return false;
    };
    if raw.first().map(String::as_str) != Some("gh")
        || raw.iter().any(|w| {
            matches!(w.as_str(), "-F" | "--body-file" | "--input" | "--field")
                || w.starts_with("--body-file=")
                || w.starts_with("--input=")
                || w.starts_with('@')
                || w.contains("=@")
        })
    {
        return false;
    }
    let words = &top[0];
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
        // Read by bash's rules, a PowerShell command could hide another one (`\"` is no escape there): not exempt.
        SmartCall::Shell { tool, command, .. } if tool != "PowerShell" && is_pr_discussion_command(command) => {
            Some("it opens or comments on a pull request or issue")
        }
        SmartCall::Tool { tool, .. } if is_pr_discussion_tool(tool) => {
            Some("it opens or comments on a pull request or issue")
        }
        _ => None,
    }
}
