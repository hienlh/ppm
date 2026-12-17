//! `next_step` (ppm/155): the chat's AI fills the next-step box under its answer (`crate::next_step`). Nothing waits on
//! the user, so the call answers at once; the box is drawn when the turn ends.
use crate::{mcp_http::text_result, next_step};
use serde_json::Value;

pub(super) const TOOLS: [&str; 1] = [next_step::TOOL];

pub(super) fn call(session: &str, args: &Value) -> Value {
    let step = match next_step::parse_args(args) {
        Ok(step) => step,
        Err(e) => return text_result(&format!("Not shown: {e}. Call next_step again with that fixed."), true),
    };
    let boxed = step.has_box();
    if let Some(svc) = next_step::live::service() {
        if let Err(e) = svc.accept(session, step) {
            return text_result(&format!("Not shown: {e}."), true);
        }
    }
    text_result(if boxed { "Shown under your answer when this turn ends." } else { "Recap noted; no box, since nothing waits on the user." }, false)
}
