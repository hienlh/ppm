//! The Assistant's Telegram bridge handle. The reading loop, inbound routing and relay arrive in the next
//! commits; this holds what Settings already needs from it: whether it runs, a restart request, and forgetting
//! a chat that was disconnected.
use super::{binding, connect};
use crate::{api, Server};

pub fn running() -> bool {
    super::HEALTH.lock().unwrap().running
}

/// Start or stop the bridge to match the switch and the bot (`syncAssistantTelegram`). `restart` reads the
/// bot again with the token it now holds.
pub async fn sync(s: &Server, restart: bool) {
    let _ = (s, restart);
    connect::bridge_reading(s, None);
}

pub fn refresh_card_desk(_s: &Server) {}

/// The chat was disconnected: unbound, and nothing more is sent to it.
pub async fn forget_chat(s: &Server, chat_id: &str) {
    let id = chat_id.to_owned();
    let removed = api::db(s.clone(), move |db| Ok(binding::unbind_chat(db, &id)?)).await.unwrap_or(false);
    if removed {
        binding::announce(s, chat_id, None, None);
    }
}
