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

pub(crate) fn decide(level: Autonomy, enabled: &[Category], call: &SmartCall, ctx: &CallContext<'_>) -> Verdict {
    let hits = classify(call, ctx);
    if level == Autonomy::NoLimits {
        return Verdict::Allow { outbound: hits.into_iter().filter(|h| h.category.is_outbound()).collect() };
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
