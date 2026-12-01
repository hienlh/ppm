//! One-tap Telegram connect: PPM shows `t.me/<bot>?start=<token>`, the user taps it, Telegram sends
//! `/start <token>` to the bot and that chat joins the alert list. The token is minted for a signed-in
//! user, is 128 random bits, works once and expires in ten minutes. While a link is open this module
//! reads the bot's messages itself; Telegram allows one reader per bot.
use super::telegram;
use crate::{api, Server};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::{LazyLock, Mutex};

pub const TTL_MS: i64 = 10 * 60_000;
const POLL_TIMEOUT_S: u64 = 25;

struct Pending {
    token: String,
    expires_at: i64,
}
#[derive(Default)]
struct State {
    pending: Option<Pending>,
    last_error: Option<String>,
    poller: Option<tokio::task::AbortHandle>,
}
static STATE: LazyLock<Mutex<State>> = LazyLock::new(Default::default);

pub struct Failure(pub u16, pub String);

fn open(state: &State, now: i64) -> bool {
    state.pending.as_ref().is_some_and(|p| now < p.expires_at)
}

pub fn status() -> Value {
    let state = STATE.lock().unwrap();
    let active = open(&state, super::now_ms());
    json!({
        "active": active,
        "expiresAt": if active { json!(state.pending.as_ref().map(|p| p.expires_at)) } else { Value::Null },
        "error": state.last_error,
    })
}

fn random_token() -> Result<String, String> {
    use base64::Engine;
    use std::io::Read;
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("No random source: {e}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// The bot's @username, asked of Telegram once and then kept with its token.
pub async fn username(s: &Server) -> Result<String, Failure> {
    loop {
        let bot = api::db(s.clone(), |db| Ok(telegram::bot(db))).await.map_err(|f| Failure(500, f.1))?;
        let token = bot["bot_token"].as_str().unwrap_or("").to_owned();
        if token.is_empty() {
            return Err(Failure(400, "Save a bot token first".into()));
        }
        if let Some(name) = bot["bot_username"].as_str() {
            return Ok(name.to_owned());
        }
        let identity = telegram::identity(&token).await;
        // Another token saved while Telegram answered: saving this one would put the old token back.
        let current = api::db(s.clone(), |db| Ok(telegram::token(db))).await.map_err(|f| Failure(500, f.1))?;
        if current != token {
            continue;
        }
        return match identity {
            telegram::Identity::Ok(name) => {
                let kept = name.clone();
                api::db(s.clone(), move |db| Ok(telegram::save_bot(db, &token, Some(&kept))?)).await.map_err(|f| Failure(500, f.1))?;
                Ok(name)
            }
            telegram::Identity::Invalid(m) => Err(Failure(400, m)),
            telegram::Identity::Unreachable(m) => Err(Failure(502, m)),
        };
    }
}

/// Mint a link, replacing any earlier one, and make sure the bot's messages are being read.
pub async fn start(s: &Server) -> Result<Value, Failure> {
    let name = username(s).await?;
    let token = random_token().map_err(|e| Failure(500, e))?;
    let expires_at = super::now_ms() + TTL_MS;
    {
        let mut state = STATE.lock().unwrap();
        state.pending = Some(Pending { token: token.clone(), expires_at });
        state.last_error = None;
    }
    sync(s);
    Ok(json!({"url":format!("https://t.me/{name}?start={token}"),"expiresAt":expires_at}))
}

pub fn cancel(s: &Server) {
    STATE.lock().unwrap().pending = None;
    sync(s);
}

/// An open link names the old bot once the token changes.
pub fn reset(s: &Server) {
    cancel(s);
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// Start the poller when a link is open and none runs; stop it when no link is left open.
fn sync(s: &Server) {
    let mut state = STATE.lock().unwrap();
    if !open(&state, super::now_ms()) {
        if let Some(handle) = state.poller.take() {
            handle.abort();
        }
        return;
    }
    if state.poller.as_ref().is_some_and(|h| !h.is_finished()) {
        return;
    }
    let server = s.clone();
    state.poller = Some(tokio::spawn(run_poller(server)).abort_handle());
}

async fn handle_message(s: &Server, token: &str, message: &Value) {
    static START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/start(?:@\w+)?\s+([A-Za-z0-9_-]{16,64})\s*$").unwrap());
    let Some(caps) = message["text"].as_str().and_then(|t| START.captures(t)) else { return };
    if message["chat"]["id"].is_null() {
        return;
    }
    let chat_id = message["chat"]["id"].to_string();
    let given = caps[1].to_owned();
    let accepted = {
        let mut state = STATE.lock().unwrap();
        let ok = state
            .pending
            .as_ref()
            .is_some_and(|p| super::now_ms() < p.expires_at && same(&given, &p.token));
        if ok {
            state.pending = None;
        }
        ok
    };
    if !accepted {
        eprintln!("[telegram] Connect rejected for chat {chat_id}: link expired or invalid");
        let _ = telegram::send_message(token, &chat_id, "This link has expired or was already used. In PPM, open <b>Settings → Notifications</b> and tap <b>Connect Telegram</b> again.").await;
        return;
    }
    let from = &message["from"];
    let first = from["first_name"].as_str();
    let name = match (from["username"].as_str(), first) {
        (Some(u), Some(f)) => format!("{f} (@{u})"),
        (Some(u), None) => format!("@{u}"),
        (None, Some(f)) => f.to_owned(),
        (None, None) => "Telegram".to_owned(),
    };
    let user = from["id"].as_i64().map(|v| v.to_string()).unwrap_or_default();
    let (c, n) = (chat_id.clone(), name.clone());
    let device = api::db(s.clone(), move |db| {
        telegram::add_chat(db, &c, &user, &n)?;
        Ok(super::device_name(db))
    })
    .await;
    let Ok(device) = device else { return };
    eprintln!("[telegram] Chat connected in Settings → Notifications: chat {chat_id}");
    let text = format!("✅ Connected to <b>{}</b>. PPM notifications will arrive in this chat.", super::format::escape_html(&device));
    let _ = telegram::send_message(token, &chat_id, &text).await;
}

async fn run_poller(s: Server) {
    let token = match api::db(s.clone(), |db| Ok(telegram::token(db))).await {
        Ok(t) if telegram::token_valid(&t) => t,
        _ => return,
    };
    let mut offset = 0i64;
    loop {
        if !open(&STATE.lock().unwrap(), super::now_ms()) {
            break;
        }
        match telegram::get_updates(&token, offset, POLL_TIMEOUT_S).await {
            Ok(v) if v["ok"] == true => {
                for update in v["result"].as_array().into_iter().flatten() {
                    offset = update["update_id"].as_i64().unwrap_or(offset) + 1;
                    if update["message"].is_object() {
                        handle_message(&s, &token, &update["message"]).await;
                    }
                }
            }
            Ok(v) => {
                // 409 is a webhook on this bot, or another program reading it.
                let error = v["description"].as_str().unwrap_or("Telegram refused to deliver the bot's messages").to_owned();
                eprintln!("[telegram] Connect poller stopped: {} {error}", v["error_code"]);
                STATE.lock().unwrap().last_error = Some(error);
                break;
            }
            Err(e) => {
                let error = format!("Could not reach Telegram: {e}");
                eprintln!("[telegram] Connect poller stopped: {error}");
                STATE.lock().unwrap().last_error = Some(error);
                break;
            }
        }
    }
    // Confirm the last batch, or the next reader gets the same /start again and answers it as an expired link.
    if offset > 0 {
        let _ = telegram::get_updates(&token, offset, 0).await;
    }
    let reopen = {
        let mut state = STATE.lock().unwrap();
        state.poller = None;
        open(&state, super::now_ms()) && state.last_error.is_none()
    };
    // A link opened while this poller was confirming found it still running and started no other.
    if reopen {
        sync(&s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tokens_compare_in_constant_time_shape() {
        assert!(same("abcdefghijklmnop", "abcdefghijklmnop"));
        assert!(!same("abcdefghijklmnop", "abcdefghijklmnoq"));
        assert!(!same("a", "ab"));
    }
}
