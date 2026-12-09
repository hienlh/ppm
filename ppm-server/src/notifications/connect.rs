//! Shared one-tap Telegram connect (`telegram-connect.service.ts`): PPM shows `t.me/<bot>?start=<token>`,
//! the user taps it, Telegram sends `/start <token>` to the bot, and that chat is connected.
//!
//! There is one link per bot owner: Notifications (`Settings → Notifications`) adds the chat to the alert
//! list; Assistant (`Settings → PPM Assistant → Telegram`) approves a private chat in `clawbot_paired_chats`.
//! Telegram allows only one `getUpdates` reader per bot, so this module owns a single per-bot poller map
//! shared by both links, and yields any bot currently read by the Assistant's Telegram bridge
//! (`bridge_reading` / `bridge_reading_wait`).
use super::telegram;
use crate::{
    api,
    assistant::telegram::{
        bots,
        client::{Client, SendOptions},
        ports::BoxFut,
    },
    Server,
};
use regex::Regex;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
};

pub const TTL_MS: i64 = 10 * 60_000;
const POLL_TIMEOUT_S: u64 = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    Notifications,
    Assistant,
}

const ALL_LINKS: [LinkKind; 2] = [LinkKind::Notifications, LinkKind::Assistant];

impl LinkKind {
    fn where_text(self) -> &'static str {
        match self {
            Self::Notifications => "Settings → Notifications",
            Self::Assistant => "Settings → PPM Assistant → Telegram",
        }
    }

    fn private_only(self) -> bool {
        matches!(self, Self::Assistant)
    }
}

pub struct Failure(pub u16, pub String);

struct Pending {
    token: String,
    expires_at: i64,
}

#[derive(Default)]
struct LinkState {
    pending: Option<Pending>,
    last_error: Option<String>,
}

impl LinkState {
    fn is_open(&self, now: i64) -> bool {
        self.pending.as_ref().is_some_and(|p| now < p.expires_at)
    }

    fn status(&self, now: i64) -> Value {
        let active = self.is_open(now);
        json!({
            "active": active,
            "expiresAt": if active { json!(self.pending.as_ref().map(|p| p.expires_at)) } else { Value::Null },
            "error": self.last_error,
        })
    }
}

struct PollerEntry {
    id: u64,
    token: String,
    handle: tokio::task::JoinHandle<()>,
    done_rx: tokio::sync::watch::Receiver<bool>,
}

/// Signals `true` when dropped — including when the poller task is aborted — strictly after any
/// inner `get_updates` future (and its child `curl` process) declared later in `run_poller` drops.
struct ExitSignal(tokio::sync::watch::Sender<bool>);

impl Drop for ExitSignal {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

#[derive(Default)]
struct HubState {
    notify: LinkState,
    assistant: LinkState,
    /// The id of the bot the Assistant's Telegram bridge is reading, while it runs.
    bridge_bot: Option<String>,
    /// Active connect pollers keyed by Telegram bot id (digits before `:`).
    pollers: HashMap<String, PollerEntry>,
    /// Aborted pollers still unwinding, keyed by bot id, so concurrent handoffs or restarts wait for them.
    retiring: HashMap<String, Vec<tokio::sync::watch::Receiver<bool>>>,
    next_poller_id: u64,
}

impl HubState {
    fn link(&self, kind: LinkKind) -> &LinkState {
        match kind {
            LinkKind::Notifications => &self.notify,
            LinkKind::Assistant => &self.assistant,
        }
    }

    fn link_mut(&mut self, kind: LinkKind) -> &mut LinkState {
        match kind {
            LinkKind::Notifications => &mut self.notify,
            LinkKind::Assistant => &mut self.assistant,
        }
    }
}

trait ConnectOps: Send + Sync + 'static {
    fn tokens(&self) -> (String, String);
    fn get_updates(&self, token: String, offset: i64, timeout_s: u64) -> BoxFut<Result<Value, String>>;
    fn send_message(&self, token: String, chat_id: String, html: String) -> BoxFut<Result<Value, String>>;
    fn save_connection(
        &self,
        kind: LinkKind,
        chat_id: String,
        user_id: String,
        name: String,
    ) -> BoxFut<Result<String, String>>;
}

struct LiveOps(Server);

impl ConnectOps for LiveOps {
    fn tokens(&self) -> (String, String) {
        let Ok(db) = crate::storage::open_known(&self.0.home, Some(self.0.db_id)) else {
            return (String::new(), String::new());
        };
        (telegram::token(&db), bots::token(&db))
    }

    fn get_updates(&self, token: String, offset: i64, timeout_s: u64) -> BoxFut<Result<Value, String>> {
        Box::pin(async move { telegram::get_updates(&token, offset, timeout_s).await })
    }

    fn send_message(&self, token: String, chat_id: String, html: String) -> BoxFut<Result<Value, String>> {
        Box::pin(async move { telegram::send_message(&token, &chat_id, &html).await })
    }

    fn save_connection(
        &self,
        kind: LinkKind,
        chat_id: String,
        user_id: String,
        name: String,
    ) -> BoxFut<Result<String, String>> {
        let s = self.0.clone();
        Box::pin(async move {
            api::db(s, move |db| {
                match kind {
                    LinkKind::Notifications => telegram::add_chat(db, &chat_id, &user_id, &name)?,
                    LinkKind::Assistant => bots::upsert_approved_pairing(db, &chat_id, &user_id, &name)?,
                }
                Ok(super::device_name(db))
            })
            .await
            .map_err(|f| f.1)
        })
    }
}

#[derive(Default)]
struct ConnectHub {
    state: Mutex<HubState>,
}

static HUB: LazyLock<Arc<ConnectHub>> = LazyLock::new(|| Arc::new(ConnectHub::default()));

fn random_token() -> Result<String, String> {
    use base64::Engine;
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "No random source".to_owned())?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

pub fn display_name(from: &Value) -> String {
    match (from["username"].as_str(), from["first_name"].as_str()) {
        (Some(u), Some(f)) => format!("{f} (@{u})"),
        (Some(u), None) => format!("@{u}"),
        (None, Some(f)) => f.to_owned(),
        (None, None) => "Telegram".to_owned(),
    }
}

fn links_on_bot(bot_id: &str, notify_token: &str, assistant_token: &str) -> Vec<LinkKind> {
    let mut out = Vec::with_capacity(2);
    if bots::bot_id_of(notify_token) == Some(bot_id) {
        out.push(LinkKind::Notifications);
    }
    if bots::bot_id_of(assistant_token) == Some(bot_id) {
        out.push(LinkKind::Assistant);
    }
    out
}

impl ConnectHub {
    fn status(&self, kind: LinkKind) -> Value {
        self.state.lock().unwrap().link(kind).status(super::now_ms())
    }

    fn open_link(self: &Arc<Self>, ops: Arc<dyn ConnectOps>, kind: LinkKind, token: String, expires_at: i64) {
        let (notify_tok, assistant_tok) = ops.tokens();
        let mut hub = self.state.lock().unwrap();
        let link = hub.link_mut(kind);
        link.pending = Some(Pending { token, expires_at });
        link.last_error = None;
        self.sync_pollers_locked(&mut hub, ops, &notify_tok, &assistant_tok);
    }

    fn cancel_link(self: &Arc<Self>, ops: Arc<dyn ConnectOps>, kind: LinkKind) {
        let (notify_tok, assistant_tok) = ops.tokens();
        let mut hub = self.state.lock().unwrap();
        hub.link_mut(kind).pending = None;
        self.sync_pollers_locked(&mut hub, ops, &notify_tok, &assistant_tok);
    }

    fn set_bridge_reading(
        self: &Arc<Self>,
        ops: Arc<dyn ConnectOps>,
        token: Option<&str>,
    ) -> Vec<tokio::sync::watch::Receiver<bool>> {
        let (notify_tok, assistant_tok) = ops.tokens();
        let bot_id = token.and_then(bots::bot_id_of);
        let mut hub = self.state.lock().unwrap();
        hub.bridge_bot = bot_id.map(str::to_owned);
        self.sync_pollers_locked(&mut hub, ops, &notify_tok, &assistant_tok);
        bot_id
            .and_then(|id| hub.retiring.get(id).cloned())
            .unwrap_or_default()
    }

    async fn bridge_reading_wait_ops(self: &Arc<Self>, ops: Arc<dyn ConnectOps>, token: Option<&str>) {
        let waiters = self.set_bridge_reading(ops, token);
        for mut rx in waiters {
            let _ = rx.wait_for(|done| *done).await;
        }
        Self::prune_retiring(&mut self.state.lock().unwrap());
    }

    fn prune_retiring(hub: &mut HubState) {
        hub.retiring.retain(|_, list| {
            list.retain(|rx| !*rx.borrow() && rx.has_changed().is_ok());
            !list.is_empty()
        });
    }

    fn sync_pollers(self: &Arc<Self>, ops: Arc<dyn ConnectOps>) {
        let (notify_tok, assistant_tok) = ops.tokens();
        let mut hub = self.state.lock().unwrap();
        self.sync_pollers_locked(&mut hub, ops, &notify_tok, &assistant_tok);
    }

    /// Poll each bot that has an open link and is not the Assistant bridge's to read; abort every other poller.
    fn sync_pollers_locked(
        self: &Arc<Self>,
        hub: &mut HubState,
        ops: Arc<dyn ConnectOps>,
        notify_tok: &str,
        assistant_tok: &str,
    ) {
        let now = super::now_ms();
        Self::prune_retiring(hub);
        let mut wanted: HashMap<String, String> = HashMap::new();
        for (kind, tok) in [(LinkKind::Notifications, notify_tok), (LinkKind::Assistant, assistant_tok)] {
            if !hub.link(kind).is_open(now) {
                continue;
            }
            if let Some(id) = bots::bot_id_of(tok) {
                if hub.bridge_bot.as_deref() != Some(id) && telegram::token_valid(tok) {
                    wanted.insert(id.to_owned(), tok.to_owned());
                }
            }
        }
        let to_stop: Vec<String> = hub
            .pollers
            .iter()
            .filter(|(id, entry)| wanted.get(*id).map(String::as_str) != Some(entry.token.as_str()))
            .map(|(id, _)| id.clone())
            .collect();
        for id in to_stop {
            if let Some(entry) = hub.pollers.remove(&id) {
                entry.handle.abort();
                hub.retiring.entry(id).or_default().push(entry.done_rx);
            }
        }
        for (bot_id, token) in wanted {
            if hub.pollers.contains_key(&bot_id) {
                continue;
            }
            hub.next_poller_id += 1;
            let poller_id = hub.next_poller_id;
            let prior_retiring = hub.retiring.get(&bot_id).cloned().unwrap_or_default();
            let (done_tx, done_rx) = tokio::sync::watch::channel(false);
            let exit_signal = ExitSignal(done_tx);
            let hub_arc = Arc::clone(self);
            let ops_arc = Arc::clone(&ops);
            let b_id = bot_id.clone();
            let tok = token.clone();
            let handle = tokio::spawn(async move {
                hub_arc
                    .run_poller(ops_arc, b_id, poller_id, tok, prior_retiring, exit_signal)
                    .await;
            });
            hub.pollers.insert(bot_id, PollerEntry { id: poller_id, token, handle, done_rx });
        }
    }

    async fn say(ops: &Arc<dyn ConnectOps>, token: &str, via: Option<&Client>, chat: &str, html: &str) {
        match via {
            Some(c) => {
                let _ = c.send_message(chat, html, &SendOptions::default()).await;
            }
            None => {
                let _ = ops.send_message(token.to_owned(), chat.to_owned(), html.to_owned()).await;
            }
        }
    }

    async fn handle_message(
        self: &Arc<Self>,
        ops: Arc<dyn ConnectOps>,
        bot_token: &str,
        message: &Value,
        via: Option<&Client>,
    ) -> bool {
        static START: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^/start(?:@\w+)?\s+([A-Za-z0-9_-]{16,64})\s*$").unwrap());
        let Some(caps) = message["text"].as_str().and_then(|t| START.captures(t)) else {
            return false;
        };
        if message["chat"]["id"].is_null() {
            return false;
        }
        let chat_id = message["chat"]["id"].to_string();
        let given = caps[1].to_owned();
        let private = message["chat"]["type"] == "private";

        let (notify_tok, assistant_tok) = ops.tokens();
        let on_this_bot: Vec<LinkKind> = match bots::bot_id_of(bot_token) {
            Some(bot_id) => links_on_bot(bot_id, &notify_tok, &assistant_tok),
            None => Vec::new(),
        };

        enum MatchOutcome {
            Accepted { kind: LinkKind, bridge_running: bool },
            NotPrivate { kind: LinkKind },
            Rejected,
        }

        let outcome = {
            let mut hub = self.state.lock().unwrap();
            let now = super::now_ms();
            let mut found = MatchOutcome::Rejected;
            for &kind in &on_this_bot {
                let valid = hub
                    .link(kind)
                    .pending
                    .as_ref()
                    .is_some_and(|p| now < p.expires_at && same(&given, &p.token));
                if !valid {
                    continue;
                }
                if kind.private_only() && !private {
                    // A link opened in a group is refused and left unused, so it still works in the private chat it was meant for.
                    found = MatchOutcome::NotPrivate { kind };
                    break;
                }
                hub.link_mut(kind).pending = None;
                found = MatchOutcome::Accepted {
                    kind,
                    bridge_running: hub.bridge_bot.is_some(),
                };
                break;
            }
            found
        };

        match outcome {
            MatchOutcome::Rejected => {
                log_warn!("telegram", "Connect rejected for chat {chat_id}: link expired or invalid");
                let where_text = match on_this_bot.as_slice() {
                    [only] => only.where_text(),
                    _ => "Settings",
                };
                let text = format!(
                    "This link has expired or was already used. In PPM, open <b>{where_text}</b> and tap <b>Connect Telegram</b> again."
                );
                Self::say(&ops, bot_token, via, &chat_id, &text).await;
            }
            MatchOutcome::NotPrivate { kind } => {
                log_warn!("telegram", "Connect refused for chat {chat_id} in {}: not a private chat", kind.where_text());
                Self::say(
                    &ops,
                    bot_token,
                    via,
                    &chat_id,
                    "Only a private chat can be connected here. Open the link in a private chat with the bot.",
                )
                .await;
            }
            MatchOutcome::Accepted { kind, bridge_running } => {
                let from = &message["from"];
                let user_id = from["id"].as_i64().map(|v| v.to_string()).unwrap_or_default();
                let name = display_name(from);
                let Ok(device) = ops.save_connection(kind, chat_id.clone(), user_id, name).await else {
                    return true;
                };
                log_info!("telegram", "Chat connected in {}: chat {chat_id}", kind.where_text());
                let device = super::format::escape_html(&device);
                let text = match kind {
                    LinkKind::Notifications => {
                        format!("✅ Connected to <b>{device}</b>. PPM notifications will arrive in this chat.")
                    }
                    LinkKind::Assistant if bridge_running => {
                        format!("✅ Connected to <b>{device}</b>. You can chat with PPM Assistant here — just send a message.")
                    }
                    LinkKind::Assistant => {
                        format!("✅ Connected to <b>{device}</b>. PPM Assistant will answer here once it is turned on in PPM.")
                    }
                };
                Self::say(&ops, bot_token, via, &chat_id, &text).await;
            }
        }
        true
    }

    async fn run_poller(
        self: Arc<Self>,
        ops: Arc<dyn ConnectOps>,
        bot_id: String,
        poller_id: u64,
        token: String,
        prior_retiring: Vec<tokio::sync::watch::Receiver<bool>>,
        exit_signal: ExitSignal,
    ) {
        let _exit = exit_signal;
        for mut rx in prior_retiring {
            let _ = rx.wait_for(|done| *done).await;
        }
        let mut offset = 0i64;
        loop {
            let (notify_tok, assistant_tok) = ops.tokens();
            let keep_going = {
                let hub = self.state.lock().unwrap();
                let is_me = hub.pollers.get(&bot_id).is_some_and(|p| p.id == poller_id);
                let now = super::now_ms();
                let any_open = links_on_bot(&bot_id, &notify_tok, &assistant_tok)
                    .into_iter()
                    .any(|k| hub.link(k).is_open(now));
                is_me && any_open && hub.bridge_bot.as_deref() != Some(bot_id.as_str())
            };
            if !keep_going {
                break;
            }
            match ops.get_updates(token.clone(), offset, POLL_TIMEOUT_S).await {
                Ok(v) if v["ok"] == true => {
                    for update in v["result"].as_array().into_iter().flatten() {
                        offset = update["update_id"].as_i64().unwrap_or(offset) + 1;
                        if update["message"].is_object() {
                            self.handle_message(Arc::clone(&ops), &token, &update["message"], None)
                                .await;
                        }
                    }
                }
                Ok(v) => {
                    // 409 is a webhook on this bot, or another program reading it.
                    let error = v["description"]
                        .as_str()
                        .unwrap_or("Telegram refused to deliver the bot's messages")
                        .to_owned();
                    log_warn!("telegram", "Connect poller stopped: {} {error}", v["error_code"]);
                    let (nt, at) = ops.tokens();
                    let mut hub = self.state.lock().unwrap();
                    if hub.pollers.get(&bot_id).is_some_and(|p| p.id == poller_id) {
                        for k in links_on_bot(&bot_id, &nt, &at) {
                            hub.link_mut(k).last_error = Some(error.clone());
                        }
                    }
                    break;
                }
                Err(e) => {
                    let error = format!("Could not reach Telegram: {e}");
                    log_warn!("telegram", "Connect poller stopped: {error}");
                    let (nt, at) = ops.tokens();
                    let mut hub = self.state.lock().unwrap();
                    if hub.pollers.get(&bot_id).is_some_and(|p| p.id == poller_id) {
                        for k in links_on_bot(&bot_id, &nt, &at) {
                            hub.link_mut(k).last_error = Some(error.clone());
                        }
                    }
                    break;
                }
            }
        }
        // Confirm the last batch, or the next reader gets the same /start again and answers it as an expired link.
        // Skip if another reader (bridge or newer poller) already took over this bot.
        let still_me = self
            .state
            .lock()
            .unwrap()
            .pollers
            .get(&bot_id)
            .is_some_and(|p| p.id == poller_id);
        if offset > 0 && still_me {
            let _ = ops.get_updates(token, offset, 0).await;
        }
        let (nt, at) = ops.tokens();
        let reopen = {
            let mut hub = self.state.lock().unwrap();
            if hub.pollers.get(&bot_id).is_some_and(|p| p.id == poller_id) {
                hub.pollers.remove(&bot_id);
                let now = super::now_ms();
                // A link opened while this poller was confirming found it still registered and started no other.
                // Links showing this poller's error are not retried here so a broken bot does not loop forever.
                hub.bridge_bot.as_deref() != Some(bot_id.as_str())
                    && ALL_LINKS
                        .into_iter()
                        .filter(|k| links_on_bot(&bot_id, &nt, &at).contains(k))
                        .any(|k| {
                            let l = hub.link(k);
                            l.is_open(now) && l.last_error.is_none()
                        })
            } else {
                false
            }
        };
        if reopen {
            self.sync_pollers(ops);
        }
    }
}

// ---- Shared entry points for Notifications and Assistant Telegram connect links

pub fn status_for(kind: LinkKind) -> Value {
    HUB.status(kind)
}

/// The bot's @username for `kind`, asked of Telegram once and then kept with its token.
pub async fn username_for(s: &Server, kind: LinkKind) -> Result<String, Failure> {
    loop {
        let bot = api::db(s.clone(), move |db| {
            Ok(match kind {
                LinkKind::Notifications => telegram::bot(db),
                LinkKind::Assistant => bots::bot(db),
            })
        })
        .await
        .map_err(|f| Failure(500, f.1))?;
        let token = bot["bot_token"].as_str().unwrap_or("").to_owned();
        if token.is_empty() {
            return Err(Failure(400, "Save a bot token first".into()));
        }
        if let Some(name) = bot["bot_username"].as_str() {
            return Ok(name.to_owned());
        }
        let identity = telegram::identity(&token).await;
        // Another token saved while Telegram answered: saving this one would put the old token back.
        let current = api::db(s.clone(), move |db| {
            Ok(match kind {
                LinkKind::Notifications => telegram::token(db),
                LinkKind::Assistant => bots::token(db),
            })
        })
        .await
        .map_err(|f| Failure(500, f.1))?;
        if current != token {
            continue;
        }
        return match identity {
            telegram::Identity::Ok(name) => {
                let kept = name.clone();
                api::db(s.clone(), move |db| {
                    match kind {
                        LinkKind::Notifications => telegram::save_bot(db, &token, Some(&kept))?,
                        LinkKind::Assistant => bots::save_bot(db, &json!({"bot_token":token,"bot_username":kept}))?,
                    }
                    Ok(())
                })
                .await
                .map_err(|f| Failure(500, f.1))?;
                Ok(name)
            }
            telegram::Identity::Invalid(m) => Err(Failure(400, m)),
            telegram::Identity::Unreachable(m) => Err(Failure(502, m)),
        };
    }
}

pub async fn start_for(s: &Server, kind: LinkKind) -> Result<Value, Failure> {
    let name = username_for(s, kind).await?;
    let token = random_token().map_err(|e| Failure(500, e))?;
    let expires_at = super::now_ms() + TTL_MS;
    HUB.open_link(Arc::new(LiveOps(s.clone())), kind, token.clone(), expires_at);
    Ok(json!({"url":format!("https://t.me/{name}?start={token}"),"expiresAt":expires_at}))
}

pub fn cancel_for(s: &Server, kind: LinkKind) {
    HUB.cancel_link(Arc::new(LiveOps(s.clone())), kind);
}

/// The Assistant's Telegram bridge is about to read `token`'s bot (`None`: it stopped).
/// Any shared connect poller on that bot stops first; when the bridge stops, open links on that bot resume.
pub fn bridge_reading(s: &Server, token: Option<&str>) {
    let _ = HUB.set_bridge_reading(Arc::new(LiveOps(s.clone())), token);
}

/// Same as `bridge_reading`, and awaits any aborted connect poller task so its `curl` process has exited
/// before the bridge sends its first `getUpdates` call (preventing a 409 handoff race).
pub async fn bridge_reading_wait(s: &Server, token: Option<&str>) {
    HUB.bridge_reading_wait_ops(Arc::new(LiveOps(s.clone())), token).await;
}

pub async fn handle_message_via(
    s: &Server,
    token: &str,
    message: &Value,
    via: Option<&Client>,
) -> bool {
    HUB.handle_message(Arc::new(LiveOps(s.clone())), token, message, via).await
}

// ---- Notifications link convenience wrappers (used by notifications/routes.rs)

pub fn status() -> Value {
    status_for(LinkKind::Notifications)
}

pub async fn username(s: &Server) -> Result<String, Failure> {
    username_for(s, LinkKind::Notifications).await
}

pub async fn start(s: &Server) -> Result<Value, Failure> {
    start_for(s, LinkKind::Notifications).await
}

pub fn cancel(s: &Server) {
    cancel_for(s, LinkKind::Notifications);
}

/// An open link names the old bot once the token changes.
pub fn reset(s: &Server) {
    cancel(s);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::VecDeque,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    use tokio::sync::Notify;

    const BOT_A: &str = "111111:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const BOT_B: &str = "222222:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

    struct FakeOps {
        tokens: Mutex<(String, String)>,
        updates: Mutex<HashMap<String, VecDeque<Value>>>,
        scripted_err: Mutex<HashMap<String, VecDeque<Value>>>,
        active_polls: Mutex<HashMap<String, usize>>,
        max_concurrent: Mutex<HashMap<String, usize>>,
        poll_count: AtomicUsize,
        confirm_offsets: Mutex<Vec<(String, i64)>>,
        hold_confirm: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
        poll_entered: Notify,
        sent: Mutex<Vec<(String, String, String)>>,
        saved: Mutex<Vec<(LinkKind, String, String, String)>>,
        wake: Notify,
    }

    impl FakeOps {
        fn new(notify: &str, assistant: &str) -> Arc<Self> {
            Arc::new(Self {
                tokens: Mutex::new((notify.to_owned(), assistant.to_owned())),
                updates: Mutex::new(HashMap::new()),
                scripted_err: Mutex::new(HashMap::new()),
                active_polls: Mutex::new(HashMap::new()),
                max_concurrent: Mutex::new(HashMap::new()),
                poll_count: AtomicUsize::new(0),
                confirm_offsets: Mutex::new(Vec::new()),
                hold_confirm: Mutex::new(None),
                poll_entered: Notify::new(),
                sent: Mutex::new(Vec::new()),
                saved: Mutex::new(Vec::new()),
                wake: Notify::new(),
            })
        }

        fn push_update(&self, bot_token: &str, update: Value) {
            self.updates
                .lock()
                .unwrap()
                .entry(bot_token.to_owned())
                .or_default()
                .push_back(update);
            self.wake.notify_waiters();
        }

        fn max_concurrency_for(&self, bot_id: &str) -> usize {
            *self.max_concurrent.lock().unwrap().get(bot_id).unwrap_or(&0)
        }

        fn active_for(&self, bot_id: &str) -> usize {
            *self.active_polls.lock().unwrap().get(bot_id).unwrap_or(&0)
        }
    }

    struct ActiveGuard {
        ops: Arc<FakeOps>,
        bot_id: String,
    }
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            if let Some(c) = self.ops.active_polls.lock().unwrap().get_mut(&self.bot_id) {
                *c = c.saturating_sub(1);
            }
        }
    }

    struct FakeOpsRef(Arc<FakeOps>);

    impl ConnectOps for FakeOpsRef {
        fn tokens(&self) -> (String, String) {
            self.0.tokens.lock().unwrap().clone()
        }

        fn get_updates(&self, token: String, offset: i64, timeout_s: u64) -> BoxFut<Result<Value, String>> {
            let ops = Arc::clone(&self.0);
            Box::pin(async move {
                let bot_id = bots::bot_id_of(&token).unwrap_or("").to_owned();
                ops.poll_count.fetch_add(1, Ordering::SeqCst);
                if timeout_s == 0 {
                    ops.confirm_offsets.lock().unwrap().push((bot_id.clone(), offset));
                    let hold = ops.hold_confirm.lock().unwrap().take();
                    if let Some((entered, release)) = hold {
                        entered.notify_waiters();
                        release.notified().await;
                    }
                    return Ok(json!({"ok":true,"result":[]}));
                }
                let concurrent = {
                    let mut active = ops.active_polls.lock().unwrap();
                    let cur = active.entry(bot_id.clone()).or_insert(0);
                    *cur += 1;
                    let now_active = *cur;
                    let mut max = ops.max_concurrent.lock().unwrap();
                    let m = max.entry(bot_id.clone()).or_insert(0);
                    if now_active > *m {
                        *m = now_active;
                    }
                    now_active
                };
                let _guard = ActiveGuard { ops: Arc::clone(&ops), bot_id: bot_id.clone() };
                ops.poll_entered.notify_waiters();
                if concurrent > 1 {
                    return Ok(json!({"ok":false,"error_code":409,"description":"Conflict: terminated by other getUpdates request"}));
                }
                let err_resp = ops
                    .scripted_err
                    .lock()
                    .unwrap()
                    .get_mut(&token)
                    .and_then(VecDeque::pop_front);
                if let Some(err_resp) = err_resp {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    return Ok(err_resp);
                }
                loop {
                    let batch: Vec<Value> = {
                        let mut q = ops.updates.lock().unwrap();
                        let list = q.entry(token.clone()).or_default();
                        while list
                            .front()
                            .is_some_and(|u| u["update_id"].as_i64().unwrap_or(0) < offset)
                        {
                            list.pop_front();
                        }
                        list.drain(..).collect()
                    };
                    if !batch.is_empty() {
                        return Ok(json!({"ok":true,"result":batch}));
                    }
                    let _ = tokio::time::timeout(Duration::from_millis(20), ops.wake.notified()).await;
                }
            })
        }

        fn send_message(&self, token: String, chat_id: String, html: String) -> BoxFut<Result<Value, String>> {
            let ops = Arc::clone(&self.0);
            Box::pin(async move {
                ops.sent.lock().unwrap().push((token, chat_id, html));
                Ok(json!({"ok":true,"result":{"message_id":1}}))
            })
        }

        fn save_connection(
            &self,
            kind: LinkKind,
            chat_id: String,
            user_id: String,
            name: String,
        ) -> BoxFut<Result<String, String>> {
            let ops = Arc::clone(&self.0);
            Box::pin(async move {
                ops.saved.lock().unwrap().push((kind, chat_id, user_id, name));
                Ok("Desk".into())
            })
        }
    }

    async fn wait_until(mut cond: impl FnMut() -> bool, what: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[test]
    fn tokens_compare_in_constant_time_shape() {
        assert!(same("abcdefghijklmnop", "abcdefghijklmnop"));
        assert!(!same("abcdefghijklmnop", "abcdefghijklmnoq"));
        assert!(!same("a", "ab"));
    }

    #[tokio::test]
    async fn shared_bot_runs_one_poller_for_both_links_and_routes_each_token() {
        let hub = Arc::new(ConnectHub::default());
        let ops_raw = FakeOps::new(BOT_A, BOT_A);
        let ops: Arc<dyn ConnectOps> = Arc::new(FakeOpsRef(Arc::clone(&ops_raw)));

        let exp = crate::notifications::now_ms() + TTL_MS;
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "notify_tok_123456".into(), exp);
        hub.open_link(Arc::clone(&ops), LinkKind::Assistant, "assist_tok_123456".into(), exp);

        // Give the single poller time to start and ensure no second poller ever ran.
        wait_until(|| ops_raw.poll_count.load(Ordering::SeqCst) >= 1, "shared poller start").await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(ops_raw.max_concurrency_for("111111"), 1, "shared bot must never run two pollers");

        // Bad token on shared bot names "Settings" (not a single link's screen).
        ops_raw.push_update(
            BOT_A,
            json!({"update_id":1,"message":{"chat":{"id":42,"type":"private"},"from":{"id":42,"first_name":"Ann"},"text":"/start wrong_tok_1234567"}}),
        );
        wait_until(|| ops_raw.sent.lock().unwrap().len() == 1, "expired reply").await;
        assert!(ops_raw.sent.lock().unwrap()[0].2.contains("<b>Settings</b>"));

        // Assistant token in private chat connects Assistant; Notifications link remains open.
        ops_raw.push_update(
            BOT_A,
            json!({"update_id":2,"message":{"chat":{"id":7,"type":"private"},"from":{"id":7,"first_name":"Ann","username":"ann"},"text":"/start assist_tok_123456"}}),
        );
        wait_until(|| ops_raw.saved.lock().unwrap().len() == 1, "assistant connected").await;
        assert_eq!(ops_raw.saved.lock().unwrap()[0].0, LinkKind::Assistant);
        assert_eq!(hub.status(LinkKind::Assistant)["active"], false);
        assert_eq!(hub.status(LinkKind::Notifications)["active"], true);

        // Notifications token in group chat connects Notifications; poller confirms offset=4 and stops.
        ops_raw.push_update(
            BOT_A,
            json!({"update_id":3,"message":{"chat":{"id":-100,"type":"group"},"from":{"id":7,"first_name":"Ann"},"text":"/start notify_tok_123456"}}),
        );
        wait_until(|| !ops_raw.confirm_offsets.lock().unwrap().is_empty(), "offset confirm").await;
        assert_eq!(ops_raw.saved.lock().unwrap()[1].0, LinkKind::Notifications);
        assert_eq!(ops_raw.confirm_offsets.lock().unwrap()[0], ("111111".into(), 4));
        assert_eq!(ops_raw.max_concurrency_for("111111"), 1);
    }

    #[tokio::test]
    async fn bridge_reading_yields_shared_bot_routes_notify_links_and_resumes_on_stop() {
        let hub = Arc::new(ConnectHub::default());
        let ops_raw = FakeOps::new(BOT_A, BOT_A);
        let ops: Arc<dyn ConnectOps> = Arc::new(FakeOpsRef(Arc::clone(&ops_raw)));

        // Bridge reads BOT_A: opening a Notifications link on BOT_A must NOT start a connect poller.
        let _ = hub.set_bridge_reading(Arc::clone(&ops), Some(BOT_A));
        let exp = crate::notifications::now_ms() + TTL_MS;
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "notify_bridge_1234".into(), exp);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(ops_raw.poll_count.load(Ordering::SeqCst), 0, "must not poll a bot the bridge reads");

        // Bridge delivers `/start <notify_token>` through handle_message -> connects Notifications!
        let handled = hub
            .handle_message(
                Arc::clone(&ops),
                BOT_A,
                &json!({"chat":{"id":-200,"type":"group"},"from":{"id":9,"first_name":"Bo"},"text":"/start notify_bridge_1234"}),
                None,
            )
            .await;
        assert!(handled);
        assert_eq!(ops_raw.saved.lock().unwrap().len(), 1);
        assert_eq!(ops_raw.saved.lock().unwrap()[0].0, LinkKind::Notifications);

        // Open a new Notifications link while bridge runs, then stop the bridge -> poller takes over!
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "notify_resume_1234".into(), exp);
        assert_eq!(ops_raw.poll_count.load(Ordering::SeqCst), 0);
        let _ = hub.set_bridge_reading(Arc::clone(&ops), None);
        wait_until(|| ops_raw.poll_count.load(Ordering::SeqCst) >= 1, "poller resumes after bridge stop").await;

        // Bridge starts again -> connect poller is aborted cleanly and awaited to drop.
        let waiters = hub.set_bridge_reading(Arc::clone(&ops), Some(BOT_A));
        assert_eq!(waiters.len(), 1);
        for mut rx in waiters {
            let _ = rx.wait_for(|done| *done).await;
        }
        assert!(hub.state.lock().unwrap().pollers.is_empty());
        assert_eq!(ops_raw.active_for("111111"), 0);
    }

    #[tokio::test]
    async fn separate_bots_poll_notify_while_bridge_reads_assistant_and_errors_stay_scoped() {
        let hub = Arc::new(ConnectHub::default());
        let ops_raw = FakeOps::new(BOT_A, BOT_B);
        let ops: Arc<dyn ConnectOps> = Arc::new(FakeOpsRef(Arc::clone(&ops_raw)));

        // Bridge reads BOT_B (Assistant); Notifications uses BOT_A -> Notifications still polls BOT_A.
        let _ = hub.set_bridge_reading(Arc::clone(&ops), Some(BOT_B));
        ops_raw.scripted_err.lock().unwrap().entry(BOT_A.into()).or_default().push_back(
            json!({"ok":false,"error_code":409,"description":"Conflict: webhook is active"}),
        );
        let exp = crate::notifications::now_ms() + TTL_MS;
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "notify_err_123456".into(), exp);
        wait_until(|| hub.status(LinkKind::Notifications)["error"].is_string(), "notify error").await;
        assert!(hub.status(LinkKind::Notifications)["error"].as_str().unwrap().contains("webhook"));
        assert!(hub.status(LinkKind::Assistant)["error"].is_null());
        // Must not spin retrying a broken bot.
        let polls_after_err = ops_raw.poll_count.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(ops_raw.poll_count.load(Ordering::SeqCst), polls_after_err);
    }

    #[tokio::test]
    async fn link_opened_during_offset_confirmation_is_read_by_fresh_poller() {
        let hub = Arc::new(ConnectHub::default());
        let ops_raw = FakeOps::new(BOT_A, BOT_B);
        let ops: Arc<dyn ConnectOps> = Arc::new(FakeOpsRef(Arc::clone(&ops_raw)));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        *ops_raw.hold_confirm.lock().unwrap() = Some((Arc::clone(&entered), Arc::clone(&release)));

        let exp = crate::notifications::now_ms() + TTL_MS;
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "first_link_123456".into(), exp);
        ops_raw.push_update(
            BOT_A,
            json!({"update_id":30,"message":{"chat":{"id":1,"type":"private"},"from":{"id":1,"first_name":"A"},"text":"/start first_link_123456"}}),
        );
        // Wait until poller #1 is blocked in its timeout=0 confirmation call.
        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .expect("poller entered confirm");
        assert_eq!(ops_raw.saved.lock().unwrap().len(), 1);

        // Open a second link while poller #1 is still confirming, then release confirmation.
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "second_link_12345".into(), exp);
        release.notify_waiters();
        ops_raw.push_update(
            BOT_A,
            json!({"update_id":31,"message":{"chat":{"id":2,"type":"private"},"from":{"id":2,"first_name":"B"},"text":"/start second_link_12345"}}),
        );
        wait_until(|| ops_raw.saved.lock().unwrap().len() == 2, "second link connected").await;
        assert_eq!(ops_raw.max_concurrency_for("111111"), 1);
    }

    #[tokio::test]
    async fn bridge_handoff_after_cancel_or_concurrent_wait_still_awaits_retiring_poller() {
        use std::future::Future;
        use std::task::{Context, Waker};

        // Case 1: cancel_link empties `pollers` before the aborted task has dropped its active reader.
        let hub = Arc::new(ConnectHub::default());
        let ops_raw = FakeOps::new(BOT_A, BOT_A);
        let ops: Arc<dyn ConnectOps> = Arc::new(FakeOpsRef(Arc::clone(&ops_raw)));
        let exp = crate::notifications::now_ms() + TTL_MS;

        let entered = ops_raw.poll_entered.notified();
        tokio::pin!(entered);
        entered.as_mut().enable();
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "retire_case1_1234".into(), exp);
        tokio::time::timeout(Duration::from_secs(3), entered)
            .await
            .expect("connect poller entered getUpdates");
        assert_eq!(ops_raw.active_for("111111"), 1);

        // cancel_link aborts synchronously without yielding; the aborted reader still holds ActiveGuard.
        hub.cancel_link(Arc::clone(&ops), LinkKind::Notifications);
        assert_eq!(ops_raw.active_for("111111"), 1, "aborted task not yet dropped before await");

        // A bridge handoff immediately after cancel_link must still await the retiring reader.
        hub.bridge_reading_wait_ops(Arc::clone(&ops), Some(BOT_A)).await;
        assert_eq!(
            ops_raw.active_for("111111"),
            0,
            "bridge_reading_wait must not return while an aborted connect poller still holds getUpdates"
        );

        // Case 2: a second concurrent bridge_reading_wait arrives while the first is still awaiting the aborted reader.
        hub.bridge_reading_wait_ops(Arc::clone(&ops), None).await;
        let entered2 = ops_raw.poll_entered.notified();
        tokio::pin!(entered2);
        entered2.as_mut().enable();
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "retire_case2_1234".into(), exp);
        tokio::time::timeout(Duration::from_secs(3), entered2)
            .await
            .expect("second connect poller entered getUpdates");
        assert_eq!(ops_raw.active_for("111111"), 1);

        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let fut1 = hub.bridge_reading_wait_ops(Arc::clone(&ops), Some(BOT_A));
        let fut2 = hub.bridge_reading_wait_ops(Arc::clone(&ops), Some(BOT_A));
        tokio::pin!(fut1);
        tokio::pin!(fut2);
        // First poll removes BOT_A from `pollers`, aborts it, and parks waiting for its drop.
        assert!(fut1.as_mut().poll(&mut cx).is_pending());
        assert_eq!(ops_raw.active_for("111111"), 1);
        // Second concurrent caller must ALSO see the retiring reader as pending, never return Ready early.
        assert!(
            fut2.as_mut().poll(&mut cx).is_pending(),
            "second concurrent bridge_reading_wait returned Ready while aborted connect poller was still active"
        );

        fut1.await;
        fut2.await;
        assert_eq!(ops_raw.active_for("111111"), 0);
        assert_eq!(ops_raw.max_concurrency_for("111111"), 1);

        // Case 3: cancel_link followed immediately by open_link on the same bot also waits for the retiring poller.
        hub.bridge_reading_wait_ops(Arc::clone(&ops), None).await;
        let entered3 = ops_raw.poll_entered.notified();
        tokio::pin!(entered3);
        entered3.as_mut().enable();
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "retire_case3a_123".into(), exp);
        tokio::time::timeout(Duration::from_secs(3), entered3)
            .await
            .expect("third connect poller entered getUpdates");
        assert_eq!(ops_raw.active_for("111111"), 1);

        let entered4 = ops_raw.poll_entered.notified();
        tokio::pin!(entered4);
        entered4.as_mut().enable();
        hub.cancel_link(Arc::clone(&ops), LinkKind::Notifications);
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "retire_case3b_123".into(), exp);
        tokio::time::timeout(Duration::from_secs(3), entered4)
            .await
            .expect("replacement connect poller entered getUpdates");
        assert_eq!(ops_raw.max_concurrency_for("111111"), 1);
        hub.bridge_reading_wait_ops(Arc::clone(&ops), Some(BOT_A)).await;
        assert_eq!(ops_raw.active_for("111111"), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn aborted_before_first_poll_prunes_retiring_list() {
        let hub = Arc::new(ConnectHub::default());
        let ops_raw = FakeOps::new(BOT_A, BOT_A);
        let ops: Arc<dyn ConnectOps> = Arc::new(FakeOpsRef(Arc::clone(&ops_raw)));
        let exp = crate::notifications::now_ms() + TTL_MS;

        // Open and immediately cancel without yielding: on a current_thread runtime the spawned
        // poller has not been polled yet when `cancel_link` aborts it.
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "no_yield_cancel_12".into(), exp);
        hub.cancel_link(Arc::clone(&ops), LinkKind::Notifications);

        // `bridge_reading_wait_ops` waits until the aborted task drops its watch sender, then prunes.
        hub.bridge_reading_wait_ops(Arc::clone(&ops), Some(BOT_A)).await;
        assert!(
            hub.state.lock().unwrap().retiring.is_empty(),
            "retiring list must be empty after cleanup of a poller aborted before first poll"
        );

        // Release bridge, repeat open + immediate cancel + replacement open without yielding:
        // replacement must not accumulate stale retiring receivers.
        hub.bridge_reading_wait_ops(Arc::clone(&ops), None).await;
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "no_yield_cancel_34".into(), exp);
        hub.cancel_link(Arc::clone(&ops), LinkKind::Notifications);
        hub.open_link(Arc::clone(&ops), LinkKind::Notifications, "no_yield_replace56".into(), exp);
        hub.bridge_reading_wait_ops(Arc::clone(&ops), Some(BOT_A)).await;
        assert!(
            hub.state.lock().unwrap().retiring.is_empty(),
            "retiring list must stay empty after replacement + handoff"
        );
    }
}
