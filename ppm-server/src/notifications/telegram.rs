//! Telegram alerts: the Bot API calls the notification side needs, the bot and the chats saved in the
//! settings store, and the delivery of one notification to every connected chat.
use super::{format, http, Payload};
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{LazyLock, Mutex};

pub const API_BASE_ENV: &str = "PPM_TELEGRAM_API_BASE";
const DEFAULT_BASE: &str = "https://api.telegram.org";
const REQUEST_TIMEOUT_S: u64 = 10;

pub fn token_valid(token: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+:[A-Za-z0-9_-]{30,50}$").unwrap());
    RE.is_match(token)
}

/// `http(s)://<loopback>:<port>` and nothing else. The bot token travels in the URL path, so an
/// override that could name another machine would hand that machine the token.
pub fn loopback_base(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let (scheme, rest) = raw.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.contains(['/', '?', '#', '@']) {
        return None;
    }
    let (host, port) = authority.rsplit_once(':')?;
    let host = host.to_ascii_lowercase();
    if !["127.0.0.1", "localhost", "[::1]"].contains(&host.as_str()) {
        return None;
    }
    let number: u32 = port.parse().ok().filter(|_| port.bytes().all(|b| b.is_ascii_digit()))?;
    let default = if scheme == "http" { 80 } else { 443 };
    if number == 0 || number > 65535 || number == default {
        return None;
    }
    Some(format!("{scheme}://{host}:{number}"))
}

pub fn api_base() -> String {
    static WARNED: Mutex<bool> = Mutex::new(false);
    let Ok(raw) = std::env::var(API_BASE_ENV) else { return DEFAULT_BASE.into() };
    if raw.is_empty() {
        return DEFAULT_BASE.into();
    }
    loopback_base(&raw).unwrap_or_else(|| {
        let mut warned = WARNED.lock().unwrap();
        if !*warned {
            *warned = true;
            log_warn!("telegram", "{API_BASE_ENV} ignored: only http(s)://127.0.0.1, localhost or [::1] with a port is accepted");
        }
        DEFAULT_BASE.into()
    })
}

/// An error message with the token taken out.
pub fn scrub(message: &str, token: &str) -> String {
    if token.is_empty() { message.to_owned() } else { message.replace(token, "[REDACTED]") }
}

async fn call(token: &str, method: &str, body: &Value, timeout: u64) -> Result<Value, String> {
    let url = format!("{}/bot{token}/{method}", api_base());
    let reply = http::request("POST", &url, &[("Content-Type", "application/json")], Some(&body.to_string()), timeout)
        .await
        .map_err(|e| scrub(&e, token))?;
    serde_json::from_slice(&reply.body).map_err(|_| format!("Telegram answered {} with something that is not JSON", reply.status))
}

pub enum Identity {
    Ok(String),
    Invalid(String),
    Unreachable(String),
}

/// Ask Telegram who a token belongs to. Distinguishes a wrong token from no network.
pub async fn identity(token: &str) -> Identity {
    if !token_valid(token) {
        return Identity::Invalid("That is not a bot token. It looks like 123456789:AAH… — copy it again from @BotFather.".into());
    }
    match call(token, "getMe", &json!({}), REQUEST_TIMEOUT_S).await {
        Ok(v) if v["ok"] == true && v["result"]["username"].as_str().is_some_and(|u| !u.is_empty()) => {
            Identity::Ok(v["result"]["username"].as_str().unwrap().to_owned())
        }
        Ok(v) => Identity::Invalid(format!(
            "Telegram did not accept this token{}. Copy it again from @BotFather.",
            v["description"].as_str().map(|d| format!(" ({d})")).unwrap_or_default()
        )),
        Err(e) => Identity::Unreachable(format!("Could not reach Telegram to check the token: {}", scrub(&e, token))),
    }
}

pub async fn send_message(token: &str, chat_id: &str, html: &str) -> Result<Value, String> {
    call(
        token,
        "sendMessage",
        &json!({"chat_id":chat_id,"text":html,"parse_mode":"HTML","disable_web_page_preview":true}),
        REQUEST_TIMEOUT_S,
    )
    .await
}

/// Long-poll for messages. `timeout_s` 0 returns at once, which also confirms everything before `offset`.
pub async fn get_updates(token: &str, offset: i64, timeout_s: u64) -> Result<Value, String> {
    call(token, "getUpdates", &json!({"offset":offset,"timeout":timeout_s,"allowed_updates":["message"]}), timeout_s + 10).await
}

pub fn bot(db: &Connection) -> Value {
    let v = super::read(db, "telegram").unwrap_or(Value::Null);
    json!({"bot_token":v["bot_token"].as_str().unwrap_or(""),"bot_username":v["bot_username"]})
}

pub fn token(db: &Connection) -> String {
    bot(db)["bot_token"].as_str().unwrap_or("").to_owned()
}

pub fn save_bot(db: &Connection, token: &str, username: Option<&str>) -> rusqlite::Result<()> {
    let mut v = json!({"bot_token":token});
    if let Some(u) = username {
        v["bot_username"] = json!(u);
    }
    super::write(db, "telegram", &v)
}

/// Newest first.
pub fn chats(db: &Connection) -> Vec<Value> {
    super::read(db, "telegram_notify_chats")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c["chatId"].is_string() && c["name"].is_string())
        .collect()
}

/// Add a chat, or move one already there to the top under its current name.
pub fn add_chat(db: &Connection, chat_id: &str, user_id: &str, name: &str) -> rusqlite::Result<()> {
    let mut all: Vec<Value> = vec![json!({"chatId":chat_id,"userId":user_id,"name":name,"connectedAt":super::now_ms()})];
    all.extend(chats(db).into_iter().filter(|c| c["chatId"] != chat_id));
    super::write(db, "telegram_notify_chats", &Value::Array(all))
}

/// False when the chat was not on the list.
pub fn remove_chat(db: &Connection, chat_id: &str) -> rusqlite::Result<bool> {
    let all = chats(db);
    let rest: Vec<Value> = all.iter().filter(|c| c["chatId"] != chat_id).cloned().collect();
    if rest.len() == all.len() {
        return Ok(false);
    }
    super::write(db, "telegram_notify_chats", &Value::Array(rest))?;
    Ok(true)
}

static LAST_SKIP: Mutex<Option<String>> = Mutex::new(None);

/// A setup problem warns the first time it is the reason; repeats, and a Telegram never set up, stay quiet.
fn skipped(reason: &str, misconfigured: bool) -> String {
    let mut last = LAST_SKIP.lock().unwrap();
    if misconfigured && last.as_deref() != Some(reason) {
        log_warn!("telegram", "Notification skipped: {reason}");
    }
    *last = Some(reason.to_owned());
    format!("skipped ({reason})")
}

/// Send a notification to every connected chat. Resolves to what happened, for the delivery log line.
pub async fn deliver(token: &str, chats: &[Value], payload: &Payload, device: &str, base_url: Option<&str>) -> String {
    if token.is_empty() {
        return skipped("no bot token", false);
    }
    if !token_valid(token) {
        return skipped("malformed bot token", true);
    }
    if chats.is_empty() {
        return skipped("no connected chats", true);
    }
    *LAST_SKIP.lock().unwrap() = None;
    let text = format::telegram(payload, device, Some(&format::link_with_base(payload, base_url)));
    let results = futures_util::future::join_all(chats.iter().map(|chat| async {
        let id = chat["chatId"].as_str().unwrap_or("");
        match send_message(token, id, &text).await {
            Ok(v) if v["ok"] == true => true,
            Ok(v) => {
                log_error!("telegram", "sendMessage to chat {id} failed: {} {}", v["error_code"], v["description"].as_str().unwrap_or("(no description)"));
                false
            }
            Err(e) => {
                log_error!("telegram", "send to chat {id} error: {}", scrub(&e, token));
                false
            }
        }
    }))
    .await;
    let sent = results.iter().filter(|r| **r).count();
    if sent == results.len() { format!("sent={sent}") } else { format!("sent={sent} failed={}", results.len() - sent) }
}

/// Send a test message to every connected chat.
pub async fn send_test(token: &str, chats: &[Value], device: &str) -> Result<(), String> {
    if !token_valid(token) {
        return Err("Invalid bot token format".into());
    }
    if chats.is_empty() {
        return Err("No chat is connected. Tap Connect Telegram first.".into());
    }
    let text = format!("<b>{} — Test</b>\nTelegram notifications are working!", format::escape_html(device));
    let results = futures_util::future::join_all(chats.iter().map(|chat| async {
        let id = chat["chatId"].as_str().unwrap_or("");
        let v = send_message(token, id, &text).await?;
        if v["ok"] == true { Ok(()) } else { Err(v["description"].as_str().unwrap_or("Unknown error").to_owned()) }
    }))
    .await;
    if results.iter().all(Result::is_err) {
        // Shown in Settings: scrubbed, because a failure can quote the request URL, which holds the token.
        return Err(match results.into_iter().next() {
            Some(Err(e)) if !e.is_empty() => scrub(&e, token),
            _ => "All sends failed".into(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_loopback_base_with_a_port_is_taken() {
        assert_eq!(loopback_base("http://127.0.0.1:9000/").unwrap(), "http://127.0.0.1:9000");
        assert_eq!(loopback_base("HTTP://LOCALHOST:9").unwrap(), "http://localhost:9");
        assert_eq!(loopback_base("http://[::1]:9").unwrap(), "http://[::1]:9");
        for bad in ["http://127.0.0.1", "http://127.0.0.1:80", "http://example.com:9", "http://127.0.0.1:9/x", "http://u@127.0.0.1:9", "ftp://127.0.0.1:9", "http://127.0.0.1:9?x"] {
            assert!(loopback_base(bad).is_none(), "{bad}");
        }
    }
    #[test]
    fn tokens_are_recognised_and_scrubbed() {
        assert!(token_valid("123456:ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef"));
        assert!(!token_valid("123456:short"));
        assert_eq!(scrub("GET /bot1:x failed", "1:x"), "GET /bot[REDACTED] failed");
    }
    #[test]
    fn the_chat_list_moves_a_reconnected_chat_to_the_top() {
        let db = Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL)", []).unwrap();
        add_chat(&db, "1", "u1", "A").unwrap();
        add_chat(&db, "2", "u2", "B").unwrap();
        add_chat(&db, "1", "u1", "A2").unwrap();
        let ids: Vec<_> = chats(&db).iter().map(|c| c["chatId"].as_str().unwrap().to_owned()).collect();
        assert_eq!(ids, ["1", "2"]);
        assert_eq!(chats(&db)[0]["name"], "A2");
        assert!(remove_chat(&db, "2").unwrap());
        assert!(!remove_chat(&db, "2").unwrap());
    }
}
