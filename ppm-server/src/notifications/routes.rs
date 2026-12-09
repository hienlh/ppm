use super::{connect, feed, ntfy, push::{fcm, service, store}, settings, telegram};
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
        .route("/api/notifications/push", get(get_push))
        .route("/api/notifications/push/subscribe", post(subscribe))
        .route("/api/notifications/push/unsubscribe", post(unsubscribe))
        .route("/api/notifications/push/test", post(test_push))
        .route("/api/notifications/fcm", get(get_fcm).put(put_fcm).delete(delete_fcm))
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
    s.unread_order.flush().await;
    api::db(s, move |db| Ok(api::ok(feed::list(db, limit, before)?))).await
}

async fn read_all(State(s): State<Server>) -> api::Reply {
    let _unread_guard = s.unread_order.enter().await;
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
    let _unread_guard = s.unread_order.enter().await;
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
    let (config, device) = api::db(s.clone(), |db| Ok((ntfy::saved(db), super::device_name(db)))).await?;
    let config = config.ok_or_else(|| api::bad("Set up ntfy first"))?;
    let base_url = super::public_base_url(&s).await;
    ntfy::send_test(&config, &device, base_url.as_deref()).await.map_err(|e| fail(e.status, e.message))?;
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
    let (bot, chats, assistant_token) = api::db(s.clone(), |db| {
        Ok((telegram::bot(db), telegram::chats(db), crate::assistant::telegram::bots::token(db)))
    })
    .await?;
    let token = bot["bot_token"].as_str().unwrap_or("");
    let configured = !token.is_empty();
    let shared_with_ppm_bot = configured && crate::assistant::telegram::bots::same_bot(token, &assistant_token);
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
        "sharedWithPPMBot": shared_with_ppm_bot,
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
    let b = crate::body::parse_or_failure(&raw, StatusCode::BAD_REQUEST)?;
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

async fn get_push(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| {
        let keys = store::vapid(db).map_err(|e| fail(500, e))?;
        let devices: Vec<Value> = store::list(db).iter().map(service::device_info).collect();
        Ok(api::ok(json!({"publicKey":keys.public_key,"devices":devices})))
    })
    .await
}

/// Only an http(s) origin, normalised; anything else is refused.
fn page_origin(value: &Value) -> Option<String> {
    let url = url::Url::parse(value.as_str()?).ok()?;
    matches!(url.scheme(), "https" | "http").then(|| url.origin().ascii_serialization())
}

fn label_of(b: &Value, fallback: &str) -> String {
    let label = service::clip(b["label"].as_str().unwrap_or("").trim(), 80);
    if label.is_empty() { fallback.to_owned() } else { label }
}

async fn subscribe(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let b = body(&raw);
    if b["kind"] == "fcm" {
        // The PPM Android app: a registration token instead of a browser subscription. Its origin is optional.
        let input = service::parse_fcm(&b).map_err(api::bad)?;
        let (label, origin) = (label_of(&b, "Android"), page_origin(&b["origin"]).unwrap_or_default());
        return api::db(s, move |db| {
            let row = store::upsert_fcm(db, store::NewFcm { token: &input.token, label: &label, origin: &origin, keys: input.keys.as_ref().map(|(p, a)| (p.as_str(), a.as_str())), replace_id: input.device_id.as_deref() })?;
            log_info!("web-push", "Firebase device saved: \"{}\" id={}", row.label, row.id);
            Ok(api::ok(service::device_info(&store::Sub::Fcm(row))))
        })
        .await;
    }
    if b.get("kind").is_some_and(|k| k != "webpush") {
        return Err(api::bad("Unknown push kind"));
    }
    let input = service::parse_subscription(&b["subscription"]).map_err(api::bad)?;
    // Where a click on the notification should open PPM again: the page the user is on.
    let origin = page_origin(&b["origin"]).ok_or_else(|| api::bad("Missing page origin"))?;
    let label = label_of(&b, "Browser");
    api::db(s, move |db| {
        let keys = store::vapid(db).map_err(|e| fail(500, e))?;
        let row = store::upsert_web(db, store::NewWeb { endpoint: &input.endpoint, p256dh: &input.p256dh, auth: &input.auth, label: &label, origin: &origin, vapid_key: &keys.public_key })?;
        log_info!("web-push", "Subscription saved: device \"{}\" id={}", row.label, row.id);
        Ok(api::ok(service::device_info(&store::Sub::Web(row))))
    })
    .await
}

async fn unsubscribe(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let b = body(&raw);
    let pick = |k: &str| b[k].as_str().map(str::to_owned);
    let (endpoint, id, token) = (pick("endpoint"), pick("id"), pick("token"));
    if [&endpoint, &id, &token].iter().all(|v| v.as_deref().is_none_or(str::is_empty)) {
        return Err(api::bad("Pass an endpoint, a token or a device id"));
    }
    api::db(s, move |db| {
        let removed = store::remove(db, store::Match { id: id.as_deref(), endpoint: endpoint.as_deref(), token: token.as_deref() })?;
        if removed {
            log_info!("web-push", "Subscription removed on request{}", id.as_deref().filter(|i| !i.is_empty()).map(|i| format!(": id={i}")).unwrap_or_default());
        }
        Ok(api::ok(json!({"removed":removed})))
    })
    .await
}

async fn test_push(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let b = body(&raw);
    let id = b["id"].as_str().filter(|i| !i.is_empty()).map(str::to_owned);
    let device = {
        let id = id.clone();
        api::db(s.clone(), move |db| {
            let devices = store::list(db);
            if id.as_deref().is_some_and(|i| !devices.iter().any(|d| d.id() == i)) {
                return Err(fail(404, "Unknown device"));
            }
            Ok(super::device_name(db))
        })
        .await?
    };
    let message = service::Message {
        title: format!("Test · {device}"),
        body: "Push notifications from PPM are working.".into(),
        path: "/".into(),
        tag: "ppm-test".into(),
        project: String::new(),
        session_id: String::new(),
        provider_id: String::new(),
        kind: None,
        urgent: false,
    };
    let result = service::send(&s, &message, id.as_deref()).await;
    if result.sent == 0 {
        let reason = match &id {
            Some(i) => {
                let i = i.clone();
                api::db(s, move |db| Ok(store::list(db).iter().find(|d| d.id() == i).and_then(|d| d.last_error().map(str::to_owned)))).await?
            }
            None => None,
        };
        let message = reason.unwrap_or_else(|| {
            if result.removed > 0 { "That browser is no longer subscribed. Turn push on again there." } else { "No browser has push turned on." }.into()
        });
        return Err(fail(502, message));
    }
    Ok(api::ok(result.to_value()))
}

/// Firebase for the Android app. The answer is the app's public client config only: nothing from the service
/// account ever leaves the server.
async fn get_fcm(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| Ok(api::ok(fcm::status(fcm::load(db).as_ref())))).await
}

/// Save `google-services.json` and the service-account key; a file left out keeps the saved one.
async fn put_fcm(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let b = body(&raw);
    api::db(s, move |db| {
        let checked = fcm::validate_update(&b, fcm::load(db).as_ref()).map_err(api::bad)?;
        fcm::save(db, &checked)?;
        Ok(api::ok(fcm::status(Some(&checked))))
    })
    .await
}

/// Forget the project. Android devices stay listed, and get push again once it is set up.
async fn delete_fcm(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| {
        fcm::clear(db)?;
        Ok(api::ok(fcm::status(None)))
    })
    .await
}
