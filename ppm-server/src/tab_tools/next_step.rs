//! `next_step` (ppm/155): the chat's AI fills the next-step box under its answer (`crate::next_step`). Nothing waits on
//! the user, so the call answers at once; the box is held and drawn when the turn ends, under the answer the AI writes
//! after this call (ppm/315).
use crate::{mcp_http::text_result, next_step, next_step::service::Service};
use serde_json::Value;

pub(super) const TOOLS: [&str; 1] = [next_step::TOOL];

/// The turn has shown the person no text since its last real work, and the AI often believes it has.
const HELD_NO_ANSWER: &str = "Held, not shown yet: the user has not seen your answer. What you wrote in your thinking is not shown to them. End the turn now with your full answer as normal text, with the exact text of any draft, message or command your question is about; PPM shows the box under it. Without that text the box is dropped. Any other work after this call also drops it: call next_step again after that work.";
const HELD: &str = "Held: PPM shows it under your answer when this turn ends. The user reads only what you wrote as normal text since your last tool work, never your thinking. If your full answer, with the exact text of any draft, message or command your question is about, is not in that text, write it now; if it is, end the turn without repeating it. Any other work after this call drops the box: call next_step again after that work.";

pub(super) fn call(session: &str, args: &Value) -> Value {
    answer(next_step::live::service().as_deref(), session, args)
}

/// `service` is `None` before the server started it.
pub(crate) fn answer(service: Option<&Service>, session: &str, args: &Value) -> Value {
    let step = match next_step::parse_args(args) {
        Ok(step) => step,
        Err(e) => {
            if let Some(svc) = service {
                svc.drop_held(session);
            }
            return text_result(&format!("Not shown: {e}. Call next_step again with that fixed."), true);
        }
    };
    let boxed = step.has_box();
    let answered = service.is_some_and(|svc| svc.hold(session, step));
    let text = match (boxed, answered) {
        (false, _) => "Recap noted; no box, since nothing waits on the user.",
        (true, false) => HELD_NO_ANSWER,
        (true, true) => HELD,
    };
    text_result(text, false)
}
