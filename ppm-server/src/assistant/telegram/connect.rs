//! The one link that lets a chat talk to the PPM Assistant (`telegram-connect.service.ts`, `ppmbotConnect`):
//! PPM shows `t.me/<bot>?start=<token>`, the person taps it, and that private chat is approved in
//! `clawbot_paired_chats`. The token is 128 random bits, works once and expires in ten minutes.
//!
//! Someone has to read the bot's messages for the `/start` to arrive. While the bridge runs it reads its own
//! bot and hands every message to `handle_message` first; with it stopped, an open link is polled here.
//! Telegram allows one reader per bot, so this poller never runs while the bridge reads the same bot.
//! Gap: a bot still shared with notifications is also polled by the notification link; the two would
//! answer 409 to each other (TS has one poller per bot). A fresh Rust home has no shared bot.
use super::bots;
use crate::notifications::telegram as api_client;
use crate::{api, Server};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::{LazyLock, Mutex};

pub const TTL_MS: i64 = 10 * 60_000;
const POLL_TIMEOUT_S: u64 = 25;

#[derive(Default)]
struct State {
    pending: Option<(String, i64)>,
    last_error: Option<String>,
    poller: Option<tokio::task::AbortHandle>,
    /// The id of the bot the bridge is reading, while it runs.
    bridge_bot: Option<String>,
}
static STATE: LazyLock<Mutex<State>> = LazyLock::new(Default::default);

pub struct Failure(pub u16, pub String);

fn now() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}
fn open(state: &State) -> bool {
    state.pending.as_ref().is_some_and(|(_, expires)| now() < *expires)
}

pub fn status() -> Value {
    let state = STATE.lock().unwrap();
    let active = open(&state);
    json!({"active":active,"expiresAt":if active { json!(state.pending.as_ref().map(|p| p.1)) } else { Value::Null },"error":state.last_error})
}

fn random_token() -> Result<String, String> {
    use base64::Engine;
    use std::io::Read;
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).map_err(|e| format!("No random source: {e}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// The bot's @username, asked of Telegram once and then kept with its token.
pub async fn username(s: &Server) -> Result<String, Failure> {
    loop {
        let bot = api::db(s.clone(), |db| Ok(bots::bot(db))).await.map_err(|f| Failure(500, f.1))?;
        let token = bot["bot_token"].as_str().unwrap_or("").to_owned();
        if token.is_empty() {
            return Err(Failure(400, "Save a bot token first".into()));
        }
        if let Some(name) = bot["bot_username"].as_str() {
            return Ok(name.to_owned());
        }
        let identity = api_client::identity(&token).await;
        // Another token saved while Telegram answered: saving this one would put the old token back.
        let current = api::db(s.clone(), |db| Ok(bots::token(db))).await.map_err(|f| Failure(500, f.1))?;
        if current != token {
            continue;
        }
        return match identity {
            api_client::Identity::Ok(name) => {
                let kept = json!({"bot_token":token,"bot_username":name});
                api::db(s.clone(), move |db| Ok(bots::save_bot(db, &kept)?)).await.map_err(|f| Failure(500, f.1))?;
                Ok(name)
            }
            api_client::Identity::Invalid(m) => Err(Failure(400, m)),
            api_client::Identity::Unreachable(m) => Err(Failure(502, m)),
        };
    }
}

pub async fn start(s: &Server) -> Result<Value, Failure> {
    let name = username(s).await?;
    let token = random_token().map_err(|e| Failure(500, e))?;
    let expires_at = now() + TTL_MS;
    {
        let mut state = STATE.lock().unwrap();
        state.pending = Some((token.clone(), expires_at));
        state.last_error = None;
    }
    sync(s);
    Ok(json!({"url":format!("https://t.me/{name}?start={token}"),"expiresAt":expires_at}))
}

pub fn cancel(s: &Server) {
    STATE.lock().unwrap().pending = None;
    sync(s);
}

/// The bridge is about to read `token`'s bot (None: it stopped). A poller here on that bot stops first, and once
/// the bridge stops a link still open is read here again.
pub fn bridge_reading(s: &Server, token: Option<&str>) {
    STATE.lock().unwrap().bridge_bot = token.and_then(bots::bot_id_of).map(str::to_owned);
    sync(s);
}

fn sync(s: &Server) {
    let mut state = STATE.lock().unwrap();
    if !open(&state) || state.bridge_bot.is_some() {
        if let Some(handle) = state.poller.take() {
            handle.abort();
        }
        return;
    }
    if state.poller.as_ref().is_some_and(|h| !h.is_finished()) {
        return;
    }
    state.poller = Some(tokio::spawn(run_poller(s.clone())).abort_handle());
}

pub fn display_name(from: &Value) -> String {
    match (from["username"].as_str(), from["first_name"].as_str()) {
        (Some(u), Some(f)) => format!("{f} (@{u})"),
        (Some(u), None) => format!("@{u}"),
        (None, Some(f)) => f.to_owned(),
        (None, None) => "Telegram".to_owned(),
    }
}

/// Handle `message`, read from the bot `token`, if it is a connect attempt. True means it was one, answered
/// whatever the outcome, so the caller must not treat it as anything else.
pub async fn handle_message(s: &Server, token: &str, message: &Value) -> bool {
    handle_message_via(s, token, message, None).await
}

/// Answer through the bridge's own client when it reads the bot (its message body), else the plain one the connect
/// poller uses.
async fn say(token: &str, via: Option<&super::client::Client>, chat: &str, text: &str) {
    match via {
        Some(c) => {
            let _ = c.send_message(chat, text, &super::client::SendOptions::default()).await;
        }
        None => {
            let _ = api_client::send_message(token, chat, text).await;
        }
    }
}

pub async fn handle_message_via(s: &Server, token: &str, message: &Value, via: Option<&super::client::Client>) -> bool {
    static START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/start(?:@\w+)?\s+([A-Za-z0-9_-]{16,64})\s*$").unwrap());
    let Some(caps) = message["text"].as_str().and_then(|t| START.captures(t)) else { return false };
    if message["chat"]["id"].is_null() {
        return false;
    }
    let chat_id = message["chat"]["id"].to_string();
    let given = caps[1].to_owned();
    let private = message["chat"]["type"] == "private";
    enum Outcome {
        Accepted,
        NotPrivate,
        Rejected,
    }
    let outcome = {
        let mut state = STATE.lock().unwrap();
        let valid = state.pending.as_ref().is_some_and(|(t, expires)| now() < *expires && same(&given, t));
        if !valid {
            Outcome::Rejected
        } else if !private {
            // A link opened in a group is refused and left unused, so it still works in the private chat it was meant for.
            Outcome::NotPrivate
        } else {
            state.pending = None;
            Outcome::Accepted
        }
    };
    match outcome {
        Outcome::Rejected => {
            eprintln!("[telegram] Connect rejected for chat {chat_id}: link expired or invalid");
            say(token, via, &chat_id, "This link has expired or was already used. In PPM, open <b>Settings → PPM Assistant → Telegram</b> and tap <b>Connect Telegram</b> again.").await;
        }
        Outcome::NotPrivate => {
            eprintln!("[telegram] Connect refused for chat {chat_id}: not a private chat");
            say(token, via, &chat_id, "Only a private chat can be connected here. Open the link in a private chat with the bot.").await;
        }
        Outcome::Accepted => {
            let from = &message["from"];
            let user = from["id"].as_i64().map(|v| v.to_string()).unwrap_or_default();
            let name = display_name(from);
            let (c, u, n) = (chat_id.clone(), user, name);
            let device = api::db(s.clone(), move |db| {
                bots::upsert_approved_pairing(db, &c, &u, &n)?;
                Ok(crate::notifications::device_name(db))
            })
            .await;
            let Ok(device) = device else { return true };
            eprintln!("[telegram] Chat connected in Settings → PPM Assistant → Telegram: chat {chat_id}");
            let running = STATE.lock().unwrap().bridge_bot.is_some();
            let device = crate::notifications::escape_html(&device);
            let text = if running {
                format!("✅ Connected to <b>{device}</b>. You can chat with PPM Assistant here — just send a message.")
            } else {
                format!("✅ Connected to <b>{device}</b>. PPM Assistant will answer here once it is turned on in PPM.")
            };
            say(token, via, &chat_id, &text).await;
        }
    }
    true
}

async fn run_poller(s: Server) {
    let token = match api::db(s.clone(), |db| Ok(bots::token(db))).await {
        Ok(t) if api_client::token_valid(&t) => t,
        _ => return,
    };
    let mut offset = 0i64;
    loop {
        {
            let state = STATE.lock().unwrap();
            if !open(&state) || state.bridge_bot.is_some() {
                break;
            }
        }
        match api_client::get_updates(&token, offset, POLL_TIMEOUT_S).await {
            Ok(v) if v["ok"] == true => {
                for update in v["result"].as_array().into_iter().flatten() {
                    offset = update["update_id"].as_i64().unwrap_or(offset) + 1;
                    if update["message"].is_object() {
                        handle_message(&s, &token, &update["message"]).await;
                    }
                }
            }
            Ok(v) => {
                let error = v["description"].as_str().unwrap_or("Telegram refused to deliver the bot's messages").to_owned();
                eprintln!("[telegram] Assistant connect poller stopped: {} {error}", v["error_code"]);
                STATE.lock().unwrap().last_error = Some(error);
                break;
            }
            Err(e) => {
                let error = format!("Could not reach Telegram: {e}");
                eprintln!("[telegram] Assistant connect poller stopped: {error}");
                STATE.lock().unwrap().last_error = Some(error);
                break;
            }
        }
    }
    // Confirm the last batch, or the next reader gets the same /start again and answers it as an expired link.
    if offset > 0 {
        let _ = api_client::get_updates(&token, offset, 0).await;
    }
    let reopen = {
        let mut state = STATE.lock().unwrap();
        state.poller = None;
        open(&state) && state.bridge_bot.is_none() && state.last_error.is_none()
    };
    if reopen {
        sync(&s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_ts_format() {
        assert_eq!(display_name(&json!({"first_name":"Ann","username":"ann"})), "Ann (@ann)");
        assert_eq!(display_name(&json!({"username":"ann"})), "@ann");
        assert_eq!(display_name(&json!({"first_name":"Ann"})), "Ann");
        assert_eq!(display_name(&json!({})), "Telegram");
    }
}
