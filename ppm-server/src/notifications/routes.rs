use super::{connect, feed, ntfy, settings, telegram};
use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get, post},
    Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/notifications/settings", get(get_settings).put(put_settings))
        .route("/api/notifications/feed", get(list_feed))
        .route("/api/notifications/feed/read-all", post(read_all))
        .route("/api/notifications/feed/{id}/read", post(|s: State<Server>, p: Path<String>| set_read(s, p, true)))
        .route("/api/notifications/feed/{id}/unread", post(|s: State<Server>, p: Path<String>| set_read(s, p, false)))
        .route("/api/notifications/ntfy", get(get_ntfy).put(put_ntfy).delete(delete_ntfy))
        .route("/api/notifications/ntfy/test", post(test_ntfy))
        .route("/api/notifications/telegram", get(get_telegram))
        .route("/api/notifications/telegram/connect", post(start_connect).delete(cancel_connect))
        .route("/api/notifications/telegram/chats/{chat_id}", delete(remove_chat))
        .route("/api/settings/telegram", get(get_bot).put(put_bot))
        .route("/api/settings/telegram/test", post(test_telegram))
}

fn fail(status: u16, message: impl Into<String>) -> api::Failure {
    api::Failure(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), message.into())
}

/// A body that is not a JSON object reads as `null`, as the reference's `.json().catch(() => null)` does.
fn body(raw: &Bytes) -> Value {
    serde_json::from_slice(raw).unwrap_or(Value::Null)
}

/// JavaScript's `Number(text)` for the plain decimals a query string carries: `NaN` for anything else.
fn js_number(text: &str) -> f64 {
    let t = text.trim();
    if t.is_empty() || t.chars().any(|c| !(c.is_ascii_digit() || "+-.eE".contains(c))) {
        return f64::NAN;
    }
    t.parse().unwrap_or(f64::NAN)
}

async fn get_settings(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| Ok(api::ok(settings::resolve(super::read(db, "notifications").as_ref())))).await
}

async fn put_settings(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let patch = settings::parse_patch(&body(&raw)).map_err(api::bad)?;
    api::db(s, move |db| {
        let next = settings::apply(&settings::resolve(super::read(db, "notifications").as_ref()), &patch);
        super::write(db, "notifications", &next)?;
        Ok(api::ok(next))
    })
    .await
}

async fn list_feed(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> api::Reply {
    let limit = match q.get("limit").filter(|v| !v.is_empty()) {
        Some(v) => {
            let n = js_number(v);
            if n.fract() != 0.0 || !n.is_finite() || n < 1.0 {
                return Err(api::bad("limit must be a positive integer"));
            }
            Some(n)
        }
        None => None,
    };
    let before = match q.get("before").filter(|v| !v.is_empty()) {
        Some(v) => {
            let n = js_number(v);
            if !n.is_finite() {
                return Err(api::bad("before must be a number"));
            }
            Some(n)
        }
        None => None,
    };
    api::db(s, move |db| Ok(api::ok(feed::list(db, limit, before)?))).await
}

async fn read_all(State(s): State<Server>) -> api::Reply {
    let events = s.events.clone();
    api::db(s, |db| Ok(feed::read_all(db)?)).await?;
    let _ = events.send(json!({"type":feed::CHANGED_EVENT}).to_string());
    Ok(api::ok(json!({"readAll":true})))
}

async fn set_read(State(s): State<Server>, Path(id): Path<String>, read: bool) -> api::Reply {
    let number = js_number(&id);
    if number.fract() != 0.0 || !number.is_finite() || number < 1.0 {
        return Err(api::bad("Invalid notification id"));
    }
    let id = number as i64;
    let events = s.events.clone();
    let row = api::db(s, move |db| Ok(feed::set_read(db, id, read)?)).await?;
    let row = row.ok_or_else(|| fail(404, format!("Notification {id} not found")))?;
    let _ = events.send(json!({"type":feed::CHANGED_EVENT}).to_string());
    Ok(api::ok(row))
}

async fn get_ntfy(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| Ok(api::ok(ntfy::status(&ntfy::stored(db))))).await
}

/// Save the server, topic and token once the server answers as ntfy and takes the token. A token left out is
/// kept, unless the server changed: it belongs to the old server and is never sent to another one.
async fn put_ntfy(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let b = body(&raw);
    let server = b["server"].as_str().and_then(ntfy::normalize_server).ok_or_else(|| api::bad("Enter the server's address, such as https://ntfy.sh"))?;
    let topic = b["topic"].as_str().map(str::trim).unwrap_or("").to_owned();
    if !ntfy::topic_valid(&topic) {
        return Err(api::bad("A topic is 1 to 64 letters, digits, - or _"));
    }
    if !b["token"].is_null() && !b["token"].is_string() {
        return Err(api::bad("token must be a string"));
    }
    let current = api::db(s.clone(), |db| Ok(ntfy::stored(db))).await?;
    let token = match b["token"].as_str() {
        Some(t) => t.trim().to_owned(),
        None if current.server == server => current.token.clone(),
        None => String::new(),
    };
    if token.chars().any(char::is_whitespace) {
        return Err(api::bad("An access token has no spaces in it"));
    }
    let next = ntfy::Config { server, topic, token };
    ntfy::check_server(&next).await.map_err(|e| fail(e.status, e.message))?;
    api::db(s, move |db| {
        ntfy::save(db, &next)?;
        Ok(api::ok(ntfy::status(&next)))
    })
    .await
}

async fn delete_ntfy(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| {
        let empty = ntfy::Config::default();
        ntfy::save(db, &empty)?;
        Ok(api::ok(ntfy::status(&empty)))
    })
    .await
}

async fn test_ntfy(State(s): State<Server>) -> api::Reply {
    let (config, device) = api::db(s, |db| Ok((ntfy::saved(db), super::device_name(db)))).await?;
    let config = config.ok_or_else(|| api::bad("Set up ntfy first"))?;
    ntfy::send_test(&config, &device).await.map_err(|e| fail(e.status, e.message))?;
    Ok(api::ok(json!({"sent":true})))
}

fn masked(bot: &Value) -> Value {
    let token = bot["bot_token"].as_str().unwrap_or("");
    json!({
        "bot_token": if token.is_empty() { String::new() } else { format!("{}...", token.chars().take(6).collect::<String>()) },
        "bot_username": if token.is_empty() { Value::Null } else { bot["bot_username"].clone() },
    })
}

async fn get_telegram(State(s): State<Server>) -> api::Reply {
    let (bot, chats) = api::db(s.clone(), |db| Ok((telegram::bot(db), telegram::chats(db)))).await?;
    let configured = bot["bot_token"].as_str().is_some_and(|t| !t.is_empty());
    // Tokens saved before PPM stored the bot's name get it now, the first time it is needed.
    let username = if !configured {
        Value::Null
    } else if bot["bot_username"].is_string() {
        bot["bot_username"].clone()
    } else {
        connect::username(&s).await.map_or(Value::Null, |n| json!(n))
    };
    Ok(api::ok(json!({
        "configured": configured,
        "botUsername": username,
        "sharedWithPPMBot": false,
        "chats": chats.iter().map(|c| json!({"chatId":c["chatId"],"name":c["name"]})).collect::<Vec<_>>(),
        "connect": connect::status(),
    })))
}

async fn start_connect(State(s): State<Server>) -> api::Reply {
    connect::start(&s).await.map(api::ok).map_err(|f| fail(f.0, f.1))
}

async fn cancel_connect(State(s): State<Server>) -> api::Reply {
    connect::cancel(&s);
    Ok(api::ok(json!({"cancelled":true})))
}

/// Stop sending alerts to a chat.
async fn remove_chat(State(s): State<Server>, Path(chat_id): Path<String>) -> api::Reply {
    let removed = api::db(s, move |db| Ok(telegram::remove_chat(db, &chat_id)?)).await?;
    if removed { Ok(api::ok(json!({"removed":true}))) } else { Err(fail(404, "That chat is not connected")) }
}

async fn get_bot(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| Ok(api::ok(masked(&telegram::bot(db))))).await
}

/// Save the notification bot's token. Telegram is asked whether the token is real before it is kept; an empty
/// token removes the bot.
async fn put_bot(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let b = serde_json::from_slice::<Value>(&raw).map_err(|e| fail(400, e.to_string()))?;
    let current = api::db(s.clone(), |db| Ok(telegram::token(db))).await?;
    let requested = match b["bot_token"].as_str() {
        Some(t) => t.trim().to_owned(),
        None => current.trim().to_owned(),
    };
    let (token, username) = if requested.is_empty() {
        (String::new(), None)
    } else {
        match telegram::identity(&requested).await {
            telegram::Identity::Ok(name) => (requested, Some(name)),
            telegram::Identity::Invalid(m) => return Err(fail(400, m)),
            telegram::Identity::Unreachable(m) => return Err(fail(502, m)),
        }
    };
    let (saved, name) = (token.clone(), username.clone());
    let changed = token != current;
    api::db(s.clone(), move |db| Ok(telegram::save_bot(db, &saved, name.as_deref())?)).await?;
    if changed {
        // An open connect link names the old bot.
        connect::reset(&s);
    }
    Ok(api::ok(masked(&json!({"bot_token":token,"bot_username":username}))))
}

async fn test_telegram(State(s): State<Server>) -> api::Reply {
    let (token, chats, device) = api::db(s, |db| Ok((telegram::token(db), telegram::chats(db), super::device_name(db)))).await?;
    if token.is_empty() {
        return Err(fail(400, "Bot token not configured"));
    }
    telegram::send_test(&token, &chats, &device).await.map_err(|e| fail(500, e))?;
    Ok(api::ok(json!({"sent":true})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn query_numbers_read_like_javascript() {
        assert_eq!(js_number(" 5 "), 5.0);
        assert_eq!(js_number("1e2"), 100.0);
        assert!(js_number("abc").is_nan());
        assert!(js_number("inf").is_nan());
        assert!(js_number("").is_nan());
        assert_eq!(js_number("1.5").fract(), 0.5);
    }
}
