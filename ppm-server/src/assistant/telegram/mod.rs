//! The Telegram side of the PPM Assistant (`/api/assistant/telegram`, `assistant-telegram*.ts`):
//! which chats are connected, which conversation each talks to, and "use this conversation on
//! Telegram". Only connected private chats are listed or accepted.
pub mod access;
pub mod approval_cards;
pub mod approval_format;
mod approval_golden;
pub mod backend;
mod unread_reports;
#[cfg(test)]
mod unread_reports_tests;
pub mod binding;
pub mod bots;
pub mod bridge;
pub mod buttons;
pub mod card_format;
pub mod card_move;
pub mod card_relay;
pub mod card_reminders;
pub mod card_replies;
pub mod card_snooze_buttons;
pub mod client;
pub mod commands;
pub mod connect;
pub mod db_notices;
pub mod document_kind;
pub mod documents;
pub mod media;
pub mod deciding_input;
pub mod card_followups;
pub mod cards_desk;
pub mod followup_format;
pub mod inbound;
pub mod markdown;
pub mod mirror;
pub mod own_answers;
pub mod path_links;
pub mod photos;
pub mod poller;
pub(crate) mod read_lease;
pub mod ports;
pub mod question_wizard;
pub mod questions;
pub mod recent_sent;
pub mod redact;
pub mod reply_quote;
pub mod send_queue;
pub mod settings;
pub mod state;
pub mod suggestion_button;
pub mod suggestion_parts;
pub mod task_actions;
pub mod task_card;
pub mod task_card_extras;
pub mod task_common;
pub mod task_created;
pub mod task_followups;
pub mod task_message;
pub mod tasks_deck;
pub mod tasks_deck_draw;
pub mod team;
pub mod team_draw;
pub mod team_list;
pub mod turn_renderer;
pub mod typed_answers;
pub mod voice;
pub mod voice_card;
pub mod voice_live;
pub(crate) mod voice_reply;
pub mod wait_notes;
pub mod wake_gate;
pub mod watch_relay;

use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{body::Bytes, extract::State, routing::{get, post}, Router};
use serde_json::{json, Value};

pub fn routes() -> Router<Server> {
    Router::new()
        .merge(settings::routes())
        .route("/api/assistant/telegram", get(status))
        .route("/api/assistant/telegram/legacy-memories", get(legacy_memories))
        .route("/api/assistant/telegram/bind", post(bind))
}

/// What the bridge reports about itself; written by the bridge task, read by `GET /`.
#[derive(Default)]
pub struct Health {
    pub running: bool,
    pub error: Option<String>,
}
static HEALTH: std::sync::LazyLock<std::sync::Mutex<Health>> = std::sync::LazyLock::new(Default::default);
pub fn set_health(running: bool, error: Option<String>) {
    *HEALTH.lock().unwrap() = Health { running, error };
}

fn clawbot(db: &rusqlite::Connection) -> Value {
    use rusqlite::OptionalExtension;
    db.query_row("SELECT value FROM settings WHERE key='clawbot'", [], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null)
}
/// "Quiet while I'm at PPM": on unless stored as false.
pub fn quiet_while_in_ppm(db: &rusqlite::Connection) -> bool {
    clawbot(db)["quiet_while_in_ppm"] != false
}

async fn status(State(s): State<Server>) -> Reply {
    api::db(s, |db| {
        let chats = access::reachable_chats(db)?
            .into_iter()
            .map(|chat| {
                let bound = binding::bound_session(db, &chat.chat_id)?;
                let title = match &bound {
                    Some(b) => binding::session_title(db, &b.session_id)?,
                    None => None,
                };
                Ok(json!({"chatId":chat.chat_id,"name":chat.name,"sessionId":bound.map(|b|b.session_id),"sessionTitle":title}))
            })
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let health = HEALTH.lock().unwrap();
        Ok(api::ok(json!({
            "enabled": clawbot(db)["enabled"] == true,
            "running": health.running,
            "error": health.error,
            "quietWhileInPpm": quiet_while_in_ppm(db),
            "chats": chats,
        })))
    })
    .await
}

/// How many of PPMBot's memories Settings lists.
const LEGACY_MEMORIES_MAX: i64 = 200;

async fn legacy_memories(State(s): State<Server>) -> Reply {
    api::db(s, |db| {
        let mut stmt = db.prepare(
            "SELECT id, project, category, content, created_at FROM clawbot_memories WHERE superseded_by IS NULL ORDER BY created_at DESC, id DESC LIMIT ?",
        )?;
        let memories = stmt
            .query_map([LEGACY_MEMORIES_MAX], |r| {
                Ok(json!({"id":r.get::<_,i64>(0)?,"project":r.get::<_,String>(1)?,"category":r.get::<_,String>(2)?,"content":r.get::<_,String>(3)?,"createdAt":r.get::<_,i64>(4)?*1000}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(api::ok(json!({"memories":memories})))
    })
    .await
}

/// JS `/^[\w.:-]{1,256}$/`.
fn valid_session_id(id: &str) -> bool {
    (1..=256).contains(&id.chars().count()) && id.chars().all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c))
}

async fn bind(State(s): State<Server>, raw: Bytes) -> Reply {
    let body: Value = serde_json::from_slice(&raw).map_err(|_| api::bad("Body must be JSON"))?;
    let session = body["sessionId"].as_str().filter(|id| valid_session_id(id)).ok_or_else(|| api::bad("sessionId is required"))?.to_owned();
    let asked = match body.get("chatId") {
        None => None,
        Some(Value::String(c)) if (1..=20).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_digit()) => Some(c.clone()),
        Some(_) => return Err(api::bad("chatId must be a Telegram chat id")),
    };
    let events = s.clone();
    api::db(s, move |db| {
        let chat = match asked {
            Some(c) => c,
            None => {
                let mut chats = access::reachable_chats(db)?;
                match chats.len() {
                    0 => return Err(api::bad("No Telegram chat is connected")),
                    1 => chats.remove(0).chat_id,
                    _ => return Err(api::bad("Several Telegram chats are connected: say which one (chatId)")),
                }
            }
        };
        let now = jiff::Timestamp::now().as_millisecond();
        let bound = binding::bind_chat(db, &chat, &session, now).map_err(Failure::from)?;
        binding::announce(&events, &bound.chat_id, Some(&bound.session_id), Some(&bound.provider_id));
        Ok(api::ok(json!({"chatId":bound.chat_id,"sessionId":bound.session_id,"providerId":bound.provider_id})))
    })
    .await
}
