//! What an overnight chat may do with a call, at the night's autonomy level (ppm/162 design §5.4).
//!
//! - *Off* and *Manager decides*: a call on the dangerous list is refused and queued for the morning
//!   ("Waiting for you"), with the work prepared up to it. Writing outside the worktree is refused outright.
//! - *No limits*: Overnight adds no refusal of its own; PPM's hard limits (Smart approvals) still apply, and at night
//!   a hard limit is refused because nobody can answer its card. Every outbound call is still logged.

use super::danger::{classify, CallContext, Category, Hit};
use super::settings::Autonomy;
use crate::smart_approval::smart_call::SmartCall;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Verdict {
    Allow {
        /// Outbound categories the call hits (logged after it runs, at *No limits*).
        outbound: Vec<Hit>,
    },
    /// Not done; queued for the morning as a "Waiting for you" entry.
    Defer { hits: Vec<Hit>, message: String },
    /// Not done, not queued: the call has no business in an overnight chat at this level.
    Refuse { message: String },
}

/// The reason text the agent reads. It tells it to carry on with everything else.
fn defer_message(hits: &[Hit]) -> String {
    let what: Vec<String> = hits.iter().map(|h| format!("{} ({})", h.category.label().to_lowercase(), h.reason)).collect();
    format!(
        "Overnight: not done now. This is on the project's dangerous list: {}. PPM has queued it for the user to decide in \
         the morning. Leave the work ready up to this step, write in NOTES.md what is waiting and why, and carry on with \
         everything else you can do without it. Do not try another way to do the same thing.",
        what.join("; ")
    )
}

/// Paths a file tool writes, outside the worktree.
fn edits_outside(call: &SmartCall, ctx: &CallContext<'_>) -> Option<String> {
    match call {
        SmartCall::Edit { paths, .. } => paths.iter().find(|p| super::danger::outside(ctx.worktree, p)).cloned(),
        _ => None,
    }
}

/// The MCP tools a night's chat may call at *Off* and *Manager decides*: reading memory, sessions and tasks, and its
/// own journal. Everything else on an MCP server is refused, PPM's own included: `send_to_session`, `create_session`,
/// `session_schedule_create`, `run_in_terminal`, `open_url` and the browser tools would each hand the work to something
/// this hook never sees (another chat, a terminal, a browser), and any other server is a door nobody checked.
const NIGHT_MCP_TOOLS: &[&str] = &[
    "memory_search",
    "memory_read",
    "journal_read",
    "journal_append",
    "journal_write_section",
    "work_stats",
    "ppm_task_get",
    "ppm_task_list",
    "ppm_task_project",
    "search_sessions",
    "list_session_turns",
    "read_session_turns",
];

/// `Some(name)` for an MCP tool a night's chat may not call below *No limits*.
fn mcp_refused(tool: &str) -> Option<String> {
    let rest = tool.strip_prefix("mcp__")?;
    let allowed = match rest.split_once("__") {
        Some((server, name)) => {
            matches!(server, "ppm-tabs" | "ppm_tabs" | "ppm-sessions" | "ppm_sessions") && NIGHT_MCP_TOOLS.contains(&name)
        }
        None => false,
    };
    (!allowed).then(|| tool.to_owned())
}

pub(crate) fn decide(level: Autonomy, enabled: &[Category], call: &SmartCall, ctx: &CallContext<'_>) -> Verdict {
    let hits = classify(call, ctx);
    if level == Autonomy::NoLimits {
        return Verdict::Allow { outbound: hits.into_iter().filter(|h| h.category.is_outbound()).collect() };
    }
    if let Some(tool) = mcp_refused(call.tool()) {
        return Verdict::Refuse {
            message: format!(
                "Overnight: refused. {tool} is not one of the tools a night's chat may use at this level (memory, journal, \
                 tasks and session history only). Do the work yourself in the worktree, or write in NOTES.md what you needed."
            ),
        };
    }
    if let Some(p) = edits_outside(call, ctx) {
        return Verdict::Refuse {
            message: format!(
                "Overnight: refused. {p} is outside this item's worktree ({}). Work only inside the worktree.",
                ctx.worktree.display()
            ),
        };
    }
    let dangerous: Vec<Hit> = hits.iter().filter(|h| enabled.contains(&h.category)).cloned().collect();
    if dangerous.is_empty() {
        return Verdict::Allow { outbound: Vec::new() };
    }
    Verdict::Defer { message: defer_message(&dangerous), hits: dangerous }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn shell(c: &str) -> SmartCall {
        SmartCall::Shell { tool: "Bash".into(), command: c.into(), cwd: None }
    }

    #[test]
    fn levels() {
        let wt = Path::new("/w/x");
        let ctx = CallContext { worktree: wt, night_branches: &[], extra_commands: &[], extra_paths: &[] };
        let all = Category::ALL.to_vec();
        let push = shell("git push origin HEAD");
        assert!(matches!(decide(Autonomy::Off, &all, &push, &ctx), Verdict::Defer { .. }));
        assert!(matches!(decide(Autonomy::ManagerDecides, &all, &push, &ctx), Verdict::Defer { .. }));
        match decide(Autonomy::NoLimits, &all, &push, &ctx) {
            Verdict::Allow { outbound } => assert_eq!(outbound[0].category, Category::Push),
            v => panic!("{v:?}"),
        }
        // A category the user switched off is allowed.
        let no_push: Vec<Category> = all.iter().copied().filter(|c| *c != Category::Push).collect();
        assert_eq!(decide(Autonomy::ManagerDecides, &no_push, &push, &ctx), Verdict::Allow { outbound: vec![] });
        // Ordinary work goes through.
        assert_eq!(decide(Autonomy::Off, &all, &shell("cargo test"), &ctx), Verdict::Allow { outbound: vec![] });
        // Writing outside the worktree is refused, not queued, below No limits.
        let edit = SmartCall::Edit { tool: "Write".into(), paths: vec!["/home/u/.bashrc".into()] };
        assert!(matches!(decide(Autonomy::Off, &all, &edit, &ctx), Verdict::Refuse { .. }));
        assert!(matches!(decide(Autonomy::NoLimits, &all, &edit, &ctx), Verdict::Allow { .. }));
    }

    #[test]
    fn mcp_tools_that_hand_work_elsewhere_are_refused_below_no_limits() {
        let ctx = CallContext { worktree: Path::new("/w/x"), night_branches: &[], extra_commands: &[], extra_paths: &[] };
        let all = Category::ALL.to_vec();
        let mcp = |t: &str| crate::smart_approval::smart_call::claude_smart_call(t, &serde_json::json!({"x": 1}), None);
        for tool in [
            "mcp__ppm-sessions__send_to_session",
            "mcp__ppm-sessions__create_session",
            "mcp__ppm-sessions__session_schedule_create",
            "mcp__ppm-tabs__run_in_terminal",
            "mcp__ppm-tabs__open_url",
            "mcp__ppm-tabs__browser_open",
            "mcp__ppm-tabs__memory_write",
            "mcp__ppm-db__db_execute",
            "mcp__slack__conversations_add_message",
            "mcp__other__memory_search",
            "mcp__ppm-tabs",
        ] {
            for level in [Autonomy::Off, Autonomy::ManagerDecides] {
                assert!(matches!(decide(level, &all, &mcp(tool), &ctx), Verdict::Refuse { .. }), "{tool} at {level:?}");
            }
            assert!(matches!(decide(Autonomy::NoLimits, &all, &mcp(tool), &ctx), Verdict::Allow { .. }), "{tool}");
        }
        for tool in ["mcp__ppm-tabs__memory_search", "mcp__ppm-tabs__journal_append", "mcp__ppm-sessions__ppm_task_get"] {
            assert_eq!(decide(Autonomy::Off, &all, &mcp(tool), &ctx), Verdict::Allow { outbound: vec![] }, "{tool}");
        }
    }

    #[test]
    fn the_message_tells_the_agent_to_carry_on() {
        let wt = Path::new("/w/x");
        let ctx = CallContext { worktree: wt, night_branches: &[], extra_commands: &[], extra_paths: &[] };
        let Verdict::Defer { message, .. } = decide(Autonomy::Off, &Category::ALL, &shell("bun run db:migrate"), &ctx) else {
            panic!()
        };
        assert!(message.contains("queued it for the user"));
        assert!(message.contains("running database migrations"));
        assert!(message.contains("NOTES.md"));
    }
}
