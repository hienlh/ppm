//! Whether the safety net actually did something the user should hear about (`rescue-notice.ts`): its
//! `Rescue` task ran because nobody saw the PC for `RESCUE_MINUTES`, and turned the virtual display on
//! (or found no driver to turn on). Read from `state\last-run.json`, which any later run replaces.

use crate::assistant::system_tools::parse_iso_date_ms;
use serde_json::{json, Value};

/// Older than this, the notice explains nothing the user is looking at any more.
pub(crate) const RESCUE_NOTICE_MAX_AGE_MS: i64 = 24 * 60 * 60_000;

/// `last-run.json` → `{ at, outcome }`, or null when the last run was anything else. Pure.
pub(crate) fn rescue_notice_from(last_run: Option<&Value>, now_ms: i64) -> Value {
    let Some(run) = last_run.filter(|r| r.is_object()) else { return Value::Null };
    if run.get("action").and_then(Value::as_str) != Some("Rescue") || run.get("ok") != Some(&Value::Bool(true)) {
        return Value::Null;
    }
    let (Some(message), Some(at)) = (run.get("message").and_then(Value::as_str), run.get("at").and_then(Value::as_str)) else {
        return Value::Null;
    };
    // "Nothing was waiting" and "Not due yet" are runs where the net did nothing.
    if !message.starts_with("Safety net ran:") {
        return Value::Null;
    }
    match parse_iso_date_ms(at) {
        Some(ms) if now_ms - ms <= RESCUE_NOTICE_MAX_AGE_MS => {}
        _ => return Value::Null,
    }
    if message.contains("Turned the virtual display on") {
        return json!({ "at": at, "outcome": "display-on" });
    }
    if message.contains("No virtual display driver") {
        return json!({ "at": at, "outcome": "no-driver" });
    }
    // "The session at this PC has a screen": the net looked and nothing needed doing.
    Value::Null
}
