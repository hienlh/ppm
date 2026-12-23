//! Who sent a queued message, as the chat's queue shows it (`from` on a `queue_state` entry). Read from the flags the
//! server put on the message, never from its words: a browser's frame loses every such flag on the way in
//! (`socket::strip_server_fields`) and gains only `_fromUserSocket`.
//!
//! - `user`: the person typed it, in a PPM tab or in Telegram to the PPM Assistant.
//! - `ppm`: PPM itself sent it: a schedule, a note, a deferred card's outcome, a watch report, a REST or extension turn,
//!   a script's or an internal turn.
//! - `ai`: another chat or the PPM Assistant sent it (send_to_session, the Assistant's deliveries). This is also what a
//!   message with none of the marks above is, as `TurnOrigin::of_message` reads it.
//!
//! An `ai` message is never taken back into the composer to edit: if the person then never sends it, neither chat knows
//! it is gone.

use serde_json::Value;

pub(crate) const USER: &str = "user";
pub(crate) const PPM: &str = "ppm";
pub(crate) const AI: &str = "ai";

pub(crate) fn queued_from(msg: &Value) -> &'static str {
    // A script's loopback chat comes in as a socket message with an origin of its own.
    let script = msg["_traceOrigin"].is_string();
    if (msg["_fromUserSocket"] == true && !script) || msg["_fromTelegram"] == true {
        USER
    } else if script
        || msg["origin"] == "schedule"
        || msg["_systemTurn"] == true
        || msg["_watchTurn"] == true
        || msg["_extension"].is_string()
        || crate::assistant::full_mode::internal_origin(msg).is_some()
    {
        PPM
    } else {
        AI
    }
}
