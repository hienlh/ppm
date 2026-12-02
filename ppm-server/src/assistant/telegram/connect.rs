//! The one link that lets a chat talk to the PPM Assistant (`telegram-connect.service.ts`, `ppmbotConnect`):
//! PPM shows `t.me/<bot>?start=<token>`, the person taps it, and that private chat is approved in
//! `clawbot_paired_chats`. The token is 128 random bits, works once and expires in ten minutes.
//!
//! Polling and `/start <token>` dispatch live in the shared per-bot connect coordinator in
//! `crate::notifications::connect`, so Notifications and the Assistant never run two `getUpdates`
//! readers on a shared bot (no 409 conflict).
use crate::{
    notifications::connect::{self as shared, LinkKind},
    Server,
};
use serde_json::Value;

pub use shared::Failure;
#[cfg(test)]
use shared::display_name;

pub fn status() -> Value {
    shared::status_for(LinkKind::Assistant)
}

/// The bot's @username, asked of Telegram once and then kept with its token.
pub async fn username(s: &Server) -> Result<String, Failure> {
    shared::username_for(s, LinkKind::Assistant).await
}

pub async fn start(s: &Server) -> Result<Value, Failure> {
    shared::start_for(s, LinkKind::Assistant).await
}

pub fn cancel(s: &Server) {
    shared::cancel_for(s, LinkKind::Assistant);
}

/// The bridge is about to read `token`'s bot (None: it stopped). Any shared connect poller on that bot
/// stops first, and once the bridge stops any open link on that bot is read by the connect poller again.
pub fn bridge_reading(s: &Server, token: Option<&str>) {
    shared::bridge_reading(s, token);
}

/// Async handoff for bridge start/restart: aborts any connect poller on `token`'s bot and waits for
/// its task to drop before the bridge starts its own `getUpdates` loop.
pub async fn bridge_reading_wait(s: &Server, token: Option<&str>) {
    shared::bridge_reading_wait(s, token).await;
}

/// Handle `message`, read from the bot `token`, if it is a connect attempt for either link on this bot.
/// True means it was one, answered whatever the outcome, so the caller must not treat it as anything else.
pub async fn handle_message_via(
    s: &Server,
    token: &str,
    message: &Value,
    via: Option<&super::client::Client>,
) -> bool {
    shared::handle_message_via(s, token, message, via).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_follow_the_ts_format() {
        assert_eq!(display_name(&json!({"first_name":"Ann","username":"ann"})), "Ann (@ann)");
        assert_eq!(display_name(&json!({"username":"ann"})), "@ann");
        assert_eq!(display_name(&json!({"first_name":"Ann"})), "Ann");
        assert_eq!(display_name(&json!({})), "Telegram");
    }
}
