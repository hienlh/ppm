//! Approval-only entry point. Creating a proposal never grants permission to apply it.
use crate::{api, org::rules::propose::{self, ProposeCaller, ProposeError}, Server};
use serde_json::{json, Value};
use rusqlite::OptionalExtension;

pub(crate) const TOOL: &str = "manager_rules_propose";

pub(crate) async fn call(s: &Server, caller: &str, args: &Value) -> Result<Value, String> {
    if !matches!(args["scope"].as_str(), Some("global" | "project")) {
        return Err("Use agent_rules_propose with a source message and baseHash for self/reports rules.".into());
    }
    // Keep the large proposal future off the MCP dispatcher's runtime stack (debug builds too).
    let outcome = Box::pin(propose::propose(s, ProposeCaller {
        session_id: caller.into(), is_assistant: true,
    }, args.clone())).await.map_err(|e| match e {
        ProposeError::Refusal(message) | ProposeError::Internal(message) => message,
    })?;
    Ok(crate::collab::org_tools::propose_answer(outcome))
}

/// Read-only settings exposure; deliberately absent from the writable settings catalog.
pub(crate) fn global_setting(db: &rusqlite::Connection) -> Result<Value, api::Failure> {
    let (text, pending) = db.query_row(
        "SELECT coalesce(accepted,approved,''),proposed FROM org_rules WHERE scope_kind='global' AND scope_id='*'",
        [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
    ).optional()?.unwrap_or_default();
    Ok(json!({"key":"manager_rules.global", "label":"Global manager rules",
        "value":text,
        "pending":pending, "readOnly":true, "protection":"approvals/permissions",
        "changes":"Always a Rules change card; only the user's approval applies it, including in Full mode.",
        "useInstead":TOOL}))
}
