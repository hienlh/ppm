//! What one call that would ask gets, from the fixed rules and the chat's mode, before remembered
//! rules and the judge. Exact port of `src/services/smart-approval/smart-approval-decision.ts`
//! (TS `76b70b9d1`).
//!
//! - a hard limit asks in every mode that reaches here (a remembered waiver may still allow it).
//!   Bypass reaches here only while "Always-ask limits also in Bypass" is on;
//! - a read-only call runs in every mode;
//! - Bypass runs everything else when the provider brings every untrusted call (Codex);
//! - Smart (`acceptEdits`) runs edits inside the project and pull-request discussion, asks about an
//!   edit to a file that tells agents what to do, and sends anything else to the judge;
//! - Ask (`default`) and Plan ask for anything else.

use super::{classifier::SmartFacts, types::HardLimitHit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AllowSource {
    ReadOnly,
    ProjectEdit,
    PrDiscussion,
    Bypass,
}

impl AllowSource {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::ProjectEdit => "project_edit",
            Self::PrDiscussion => "pr_discussion",
            Self::Bypass => "bypass",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SmartDecision {
    Allow { source: AllowSource, reason: String },
    Judge { reason: String },
    Ask { hard_limits: Vec<HardLimitHit>, reason: String },
}

pub(crate) fn decide_smart(
    facts: &SmartFacts,
    mode: Option<&str>,
    bypass_asks_for_everything: bool,
) -> SmartDecision {
    if !facts.hard_limits.is_empty() {
        let reason = facts
            .hard_limits
            .iter()
            .map(|h| h.reason.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return SmartDecision::Ask { hard_limits: facts.hard_limits.clone(), reason };
    }
    if mode == Some("bypassPermissions") && bypass_asks_for_everything {
        return SmartDecision::Allow {
            source: AllowSource::Bypass,
            reason: "Bypass runs every tool but the hard limits".into(),
        };
    }
    if let Some(reason) = &facts.read_only {
        return SmartDecision::Allow { source: AllowSource::ReadOnly, reason: reason.clone() };
    }
    let smart = mode == Some("acceptEdits");
    if smart {
        if let Some(reason) = &facts.project_edit {
            return SmartDecision::Allow { source: AllowSource::ProjectEdit, reason: reason.clone() };
        }
        if let Some(reason) = &facts.pr_discussion {
            return SmartDecision::Allow { source: AllowSource::PrDiscussion, reason: reason.clone() };
        }
        if let Some(reason) = &facts.agent_rules {
            return SmartDecision::Ask { hard_limits: Vec::new(), reason: reason.clone() };
        }
        return SmartDecision::Judge {
            reason: "neither read-only nor an edit inside the project".into(),
        };
    }
    SmartDecision::Ask {
        hard_limits: Vec::new(),
        reason: "Ask mode asks for everything that is not read-only".into(),
    }
}
