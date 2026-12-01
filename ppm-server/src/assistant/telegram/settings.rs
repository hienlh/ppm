//! `/api/settings/clawbot*`: the Assistant's Telegram switches, its paired chats, its bot and the connect link
//! (`settings.ts`, kept under PPMBot's `clawbot` key and routes).
use super::{bots, bridge, connect};
use crate::{api::{self, Failure, Reply}, notifications, Server};
use axum::{body::Bytes, extract::{Path, State}, http::StatusCode, routing::get, Router};
use serde_json::{json, Map, Value};

pub const QUIET_CHANGED_EVENT: &str = "assistant:telegram_quiet_changed";
const CARD_REMINDER_MINUTES: (i64, i64, i64) = (1, 240, 5);
const KEYS: [&str; 7] = ["enabled", "show_tool_calls", "debounce_ms", "quiet_while_in_ppm", "card_reminders", "card_reminder_minutes", "card_desk"];

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/settings/clawbot", get(get_config).put(put_config))
        .route("/api/settings/clawbot/paired", get(paired))
        .route("/api/settings/clawbot/paired/{chat_id}", axum::routing::delete(revoke))
        .route("/api/settings/clawbot/telegram", get(get_bot).put(put_bot))
        .route("/api/settings/clawbot/telegram/connect", axum::routing::post(start_connect).delete(cancel_connect))
}

fn whole(v: &Value) -> Option<i64> {
    v.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0).map(|f| f as i64)
}
/// `validReminderMinutes`.
fn valid_minutes(v: &Value) -> Option<i64> {
    whole(v).filter(|n| (CARD_REMINDER_MINUTES.0..=CARD_REMINDER_MINUTES.1).contains(n))
}

/// `assistantTelegramConfig()`: the stored row with every default filled in. `card_desk` stays absent until chosen.
pub fn config(db: &rusqlite::Connection) -> Value {
    let c = notifications::read(db, "clawbot").unwrap_or(Value::Null);
    let mut out = json!({
        "enabled": c["enabled"] == true,
        "show_tool_calls": c["show_tool_calls"] != false,
        "debounce_ms": if c["debounce_ms"].is_number() { c["debounce_ms"].clone() } else { json!(2000) },
        "quiet_while_in_ppm": c["quiet_while_in_ppm"] != false,
        "card_reminders": c["card_reminders"] != false,
        "card_reminder_minutes": valid_minutes(&c["card_reminder_minutes"]).unwrap_or(CARD_REMINDER_MINUTES.2),
    });
    if let Some(b) = c["card_desk"].as_bool() {
        out["card_desk"] = json!(b);
    }
    out
}

async fn get_config(State(s): State<Server>) -> Reply {
    api::db(s, |db| Ok(api::ok(config(db)))).await
}

async fn put_config(State(s): State<Server>, raw: Bytes) -> Reply {
    let body: Value = serde_json::from_slice(&raw).map_err(|_| api::bad("Body must be JSON"))?;
    let Some(fields) = body.as_object() else { return Err(api::bad("Body must be an object")) };
    for key in ["enabled", "show_tool_calls", "quiet_while_in_ppm", "card_reminders", "card_desk"] {
        if fields.get(key).is_some_and(|v| !v.is_boolean()) {
            return Err(api::bad(format!("{key} must be true or false")));
        }
    }
    if let Some(d) = fields.get("debounce_ms") {
        if !whole(d).is_some_and(|n| (0..=30000).contains(&n)) {
            return Err(api::bad("debounce_ms must be a whole number from 0 to 30000"));
        }
    }
    if fields.get("card_reminder_minutes").is_some_and(|v| valid_minutes(v).is_none()) {
        return Err(api::bad(format!("card_reminder_minutes must be a whole number from {} to {}", CARD_REMINDER_MINUTES.0, CARD_REMINDER_MINUTES.1)));
    }
    let patch: Map<String, Value> = KEYS.iter().filter_map(|k| fields.get(*k).map(|v| ((*k).to_owned(), v.clone()))).collect();
    let quiet = patch.get("quiet_while_in_ppm").and_then(Value::as_bool);
    let desk = patch.contains_key("card_desk");
    let events = s.clone();
    let updated = api::db(s.clone(), move |db| {
        let mut updated = config(db);
        for (k, v) in patch {
            updated[k] = v;
        }
        notifications::write(db, "clawbot", &updated)?;
        Ok(updated)
    })
    .await?;
    if let Some(on) = quiet {
        let _ = events.events.send(json!({"type":QUIET_CHANGED_EVENT,"on":on}).to_string());
    }
    if desk {
        bridge::refresh_card_desk(&s);
    }
    bridge::sync(&s, false).await;
    Ok(api::ok(updated))
}

async fn paired(State(s): State<Server>) -> Reply {
    api::db(s, |db| Ok(api::ok(Value::Array(bots::list_paired(db)?)))).await
}

/// Revoke a chat. The bridge forgets it in the same request (its binding, and anything queued for it).
async fn revoke(State(s): State<Server>, Path(chat_id): Path<String>) -> Reply {
    let digits = chat_id.strip_prefix('-').unwrap_or(&chat_id);
    if !(1..=20).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(api::bad("Not a Telegram chat id"));
    }
    let id = chat_id.clone();
    api::db(s.clone(), move |db| Ok(bots::revoke_pairing(db, &id)?)).await?;
    bridge::forget_chat(&s, &chat_id).await;
    Ok(api::ok(json!({"revoked":true})))
}

fn masked(bot: &Value) -> Value {
    let token = bot["bot_token"].as_str().unwrap_or("");
    json!({
        "bot_token": if token.is_empty() { String::new() } else { format!("{}...", token.chars().take(6).collect::<String>()) },
        "bot_username": if token.is_empty() { Value::Null } else { bot.get("bot_username").cloned().unwrap_or(Value::Null) },
    })
}

async fn get_bot(State(s): State<Server>) -> Reply {
    let (bot, notify, rows, cfg) = api::db(s.clone(), |db| Ok((bots::bot(db), bots::notify_token(db), bots::list_paired(db)?, config(db)))).await?;
    let token = bot["bot_token"].as_str().unwrap_or("").to_owned();
    let configured = !token.is_empty();
    // Tokens saved before PPM stored the bot's name get it now, the first time it is needed.
    let username = if !configured {
        Value::Null
    } else if bot["bot_username"].is_string() {
        bot["bot_username"].clone()
    } else {
        connect::username(&s).await.map_or(Value::Null, |n| json!(n))
    };
    let chats: Vec<Value> = rows
        .iter()
        .filter(|r| r["status"] == "approved")
        .map(|r| {
            let id = r["telegram_chat_id"].as_str().unwrap_or("");
            let name = r["display_name"].as_str().filter(|n| !n.is_empty()).map_or_else(|| format!("Chat {id}"), str::to_owned);
            json!({"chatId":id,"name":name})
        })
        .collect();
    Ok(api::ok(json!({
        "configured": configured,
        "botUsername": username,
        "sharedWithNotifications": configured && bots::same_bot(&token, &notify),
        "enabled": cfg["enabled"],
        "running": bridge::running(),
        "chats": chats,
        "connect": connect::status(),
    })))
}

/// Save the Assistant's bot token, checked with Telegram first. An empty token removes the bot.
async fn put_bot(State(s): State<Server>, raw: Bytes) -> Reply {
    let body: Value = serde_json::from_slice(&raw).map_err(|e| api::bad(e.to_string()))?;
    let current = api::db(s.clone(), |db| Ok(bots::bot(db))).await?;
    let current_token = current["bot_token"].as_str().unwrap_or("").to_owned();
    let requested = match body.get("bot_token") {
        None | Some(Value::Null) => current_token.trim().to_owned(),
        Some(Value::String(t)) => t.trim().to_owned(),
        Some(_) => return Err(api::bad("bot_token must be a string")),
    };
    let bot = if requested.is_empty() {
        json!({"bot_token":""})
    } else {
        match notifications::telegram::identity(&requested).await {
            notifications::telegram::Identity::Ok(name) => json!({"bot_token":requested,"bot_username":name}),
            notifications::telegram::Identity::Invalid(m) => return Err(Failure(StatusCode::BAD_REQUEST, m)),
            notifications::telegram::Identity::Unreachable(m) => return Err(Failure(StatusCode::BAD_GATEWAY, m)),
        }
    };
    let saved = bot.clone();
    api::db(s.clone(), move |db| Ok(bots::save_bot(db, &saved)?)).await?;
    if bot["bot_token"].as_str() != Some(current_token.as_str()) {
        // An open connect link names the old bot; the bridge reads the new bot (or, with the token removed, stops).
        connect::cancel(&s);
        bridge::sync(&s, true).await;
    }
    Ok(api::ok(masked(&bot)))
}

async fn start_connect(State(s): State<Server>) -> Reply {
    connect::start(&s).await.map(api::ok).map_err(|f| Failure(StatusCode::from_u16(f.0).unwrap_or(StatusCode::BAD_REQUEST), f.1))
}

async fn cancel_connect(State(s): State<Server>) -> Reply {
    connect::cancel(&s);
    Ok(api::ok(json!({"cancelled":true})))
}
