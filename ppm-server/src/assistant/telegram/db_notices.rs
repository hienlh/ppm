//! Tells the user on Telegram when a chat's database tool or vault card waits on them
//! (`assistant-telegram-db-notices.ts`):
//!
//! - `db_execute` approval shown (and once more shortly before expiry),
//! - a password-prompted database connection nobody has logged in to since PPM started,
//! - a vault unlock/propose card waiting in a chat.
//!
//! Notices only, with no Allow/Deny buttons: approving takes PPM's password and vault/database
//! passwords are never asked for or taken on Telegram. A database approval's notice names only the project, the
//! connection, its environment (PROD, STAGING, DEMO, DEV) and the rows expected, with a link to Waiting on you: never the
//! SQL or the AI's reason, which can carry a client's data.
use super::{
    card_format::js_space,
    card_reminders::{CardReminders, ReminderRequest},
    cards_desk::{CardsDesk, DeskEntry},
    followup_format::{place_link, OPEN_IN_PPM},
    ports::BoxFut,
    redact::redact_for_telegram,
    send_queue::{send_message_task, Message, SendQueue, SendTaskOptions},
};
use crate::{
    assistant::digest::{Cancel, Clock},
    database::mcp::DbAttentionEvent,
    notifications::{escape_html, format::truncate_text},
    vault::broker::VaultCardShown,
};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::{Arc, LazyLock, Mutex};

const NAME_MAX: usize = 80;
const MIN_TIMER_MS: i64 = 1000;
const MAX_HELD: usize = 100;

pub const ANSWER_IN_PPM: &str = "Answer in PPM: approving needs PPM's password, which is never asked for here.";
pub const LOGIN_IN_PPM: &str = "Log in from PPM's Database panel, then ask the chat to try again. The password is never asked for here.";
pub const VAULT_ANSWER_IN_PPM: &str = "Open PPM to answer it. The password is typed there, never here.";
pub const OPEN_VAULT: &str = "Open Vault";
pub const OPEN_WAITING: &str = "Open Waiting on you";
/// Where a database approval is answered: PPM's Waiting on you window.
pub const WAITING_PATH: &str = "/waiting";

/// Environment words, most dangerous first (the same reading as `src/shared/db-environment-label.ts`): the first rule that
/// matches the connection's folder and name wins.
static ENVIRONMENT_RULES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        ("PROD", r"(^|[^a-z])(prod|prd|production|live)([^a-z]|$)"),
        ("STAGING", r"staging|(^|[^a-z])(stage|uat|preprod|pre-prod)([^a-z]|$)"),
        ("DEMO", r"(^|[^a-z])demo([^a-z]|$)"),
        ("DEV", r"(^|[^a-z])(dev|develop|development|test|testing|local|sandbox)([^a-z]|$)"),
    ]
    .into_iter()
    .map(|(word, pattern)| (word, Regex::new(pattern).unwrap()))
    .collect()
});

/// PROD, STAGING, DEMO or DEV for a connection, from the folder it sits in and its name; None when neither says.
pub fn db_environment(group: Option<&str>, connection_name: &str) -> Option<&'static str> {
    let text = format!("{}\n{connection_name}", group.unwrap_or("")).to_lowercase();
    ENVIRONMENT_RULES.iter().find(|(_, rule)| rule.is_match(&text)).map(|(word, _)| *word)
}
static VAULT_ITEM_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap());

/// The address inside PPM that opens Settings → Vault, on one item when given: `/?openVault=<id>` (`all` otherwise).
pub fn vault_settings_path(item_id: Option<&str>) -> String {
    match item_id {
        Some(id) if VAULT_ITEM_ID.is_match(id) => format!("/?openVault={id}"),
        _ => "/?openVault=all".to_owned(),
    }
}

/// Who a session is, as a notice names it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DescribedChat {
    pub project: String,
    pub provider_id: Option<String>,
    pub title: String,
}

fn clean_name(text: &str, fallback: &str) -> String {
    let collapsed = text.split(js_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    let cleaned = redact_for_telegram(&collapsed);
    let chosen = if cleaned.is_empty() { fallback } else { cleaned.as_str() };
    escape_html(&truncate_text(chosen, NAME_MAX))
}

/// "Chat “Fix jobs” in api": who is asking, escaped.
fn which_chat(chat: &DescribedChat) -> String {
    let title = format!("“{}”", clean_name(&chat.title, "Untitled chat"));
    if chat.project.is_empty() {
        format!("Chat {title}")
    } else {
        format!("Chat {title} in <b>{}</b>", clean_name(&chat.project, ""))
    }
}

fn where_conn(connection_name: &str, database: Option<&str>) -> String {
    let conn = format!("<b>{}</b>", clean_name(connection_name, "a connection"));
    match database.filter(|d| !d.is_empty()) {
        Some(db) => format!("{conn} (database {})", clean_name(db, "")),
        None => conn,
    }
}

fn minutes_left(expires_at: i64, now: i64) -> i64 {
    (((expires_at - now) as f64 / 60_000.0) + 0.5).floor().max(1.0) as i64
}

/// "A chat in <b>api</b>": which project asks. The chat's title and the SQL stay in PPM.
fn which_project(chat: &DescribedChat) -> String {
    if chat.project.is_empty() {
        "A chat".to_owned()
    } else {
        format!("A chat in <b>{}</b>", clean_name(&chat.project, ""))
    }
}

pub fn approval_notice_html(chat: &DescribedChat, input: &Value, expires_at: i64, now: i64) -> String {
    let conn_name = input["connectionName"].as_str().unwrap_or("");
    let database = input["database"].as_str();
    let environment = match db_environment(input["group"].as_str(), conn_name) {
        Some(word) => format!("<b>{word}</b>"),
        None => "no environment label".to_owned(),
    };
    let mut lines = vec![
        "🔐 <b>A database change is waiting for your approval</b>".to_owned(),
        String::new(),
        format!("{} wants to change {} ({environment}).", which_project(chat), where_conn(conn_name, database)),
    ];
    if let Some(rows) = input["expectedRows"].as_u64() {
        lines.push(format!("It expects {rows} row{} to change.", if rows == 1 { "" } else { "s" }));
    }
    lines.push(String::new());
    lines.push(format!(
        "Nothing runs unless you approve within {} minutes. {ANSWER_IN_PPM}",
        minutes_left(expires_at, now)
    ));
    lines.join("\n")
}

pub fn reminder_notice_html(chat: &DescribedChat, input: &Value, expires_at: i64, now: i64) -> String {
    let conn_name = input["connectionName"].as_str().unwrap_or("");
    let database = input["database"].as_str();
    [
        "⏰ <b>Still waiting: a database change</b>".to_owned(),
        String::new(),
        format!(
            "{} still waits for your approval to change {}. PPM gives up in {} minutes and nothing runs. {ANSWER_IN_PPM}",
            which_chat(chat),
            where_conn(conn_name, database),
            minutes_left(expires_at, now)
        ),
    ]
    .join("\n")
}

pub fn login_notice_html(chat: &DescribedChat, connection_name: &str) -> String {
    [
        "🔑 <b>A database needs you to log in</b>".to_owned(),
        String::new(),
        format!(
            "{} tried to use {}, which asks for its password, and nobody has logged in to it since PPM started.",
            which_chat(chat),
            where_conn(connection_name, None)
        ),
        LOGIN_IN_PPM.to_owned(),
    ]
    .join("\n")
}

fn vault_tier_label(tier: &str) -> &str {
    match tier {
        "public" => "Public",
        "secure" => "Secure",
        "sealed" => "Sealed",
        other => other,
    }
}

/// A vault card waits in a chat: never includes values, AI purpose, proposed name, or file names.
pub fn vault_notice_html(chat: &DescribedChat, input: &Value) -> String {
    let who = which_chat(chat);
    let item = |n: &str| format!("<b>{}</b>", clean_name(n, "an item"));
    let kind = input["kind"].as_str().unwrap_or("");
    let what = match kind {
        "read-secure" => {
            let requested: Vec<&str> = input["requested"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let names: Vec<String> = input["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|i| i["id"].as_str().is_some_and(|id| requested.contains(&id)))
                .map(|i| item(i["name"].as_str().unwrap_or("")))
                .collect();
            let listed = if names.len() > 5 {
                format!("{} and {} more", names[..5].join(", "), names.len() - 5)
            } else {
                names.join(", ")
            };
            if names.len() == 1 {
                format!("{who} asks to read the <b>Secure</b> item {listed}.")
            } else {
                format!("{who} asks to read {} <b>Secure</b> items: {listed}.", names.len())
            }
        }
        "read-sealed" => {
            let name = input["item"]["name"].as_str().unwrap_or("");
            format!("{who} asks to open the <b>Sealed</b> item {}.", item(name))
        }
        _ => {
            let tier = vault_tier_label(input["suggestedTier"].as_str().unwrap_or("secure"));
            format!(
                "{who} proposes saving a new item to the vault (suggested tier: <b>{}</b>). You see and settle the name, tier and value in PPM.",
                escape_html(tier)
            )
        }
    };
    let title = if kind == "propose" { "Save to the vault?" } else { "Vault unlock requested" };
    [format!("🔒 <b>{title}</b>"), String::new(), what, String::new(), VAULT_ANSWER_IN_PPM.to_owned()].join("\n")
}

/// The item Settings → Vault lands on for a card: the one it names, when it names one.
pub fn vault_notice_item(input: &Value) -> Option<String> {
    match input["kind"].as_str() {
        Some("read-sealed") => input["item"]["id"].as_str().map(str::to_owned),
        Some("read-secure") => input["requested"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(str::to_owned),
        _ => None,
    }
}

/// A second link on a notice: a place in PPM (Settings → Vault, Waiting on you), with the label of its button.
struct ExtraLink {
    path: String,
    label: &'static str,
    /// It is where the notice is answered, so it stands in for the link to the chat.
    instead_of_chat: bool,
}

pub struct DbNoticesDeps {
    pub queue: SendQueue,
    pub chat_link: Arc<dyn Fn(&str, Option<&str>, &str) -> BoxFut<Option<String>> + Send + Sync>,
    pub path_link: Arc<dyn Fn(&str) -> BoxFut<Option<String>> + Send + Sync>,
    pub connected_chats: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    pub can_send: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub describe: Arc<dyn Fn(&str) -> DescribedChat + Send + Sync>,
    pub canonical: Arc<dyn Fn(&str) -> String + Send + Sync>,
    pub clock: Arc<dyn Clock>,
    pub quiet_end: Arc<dyn Fn() -> Option<i64> + Send + Sync>,
    pub still_waiting: Arc<dyn Fn(&str, &str) -> bool + Send + Sync>,
    pub silent: Arc<dyn Fn() -> bool + Send + Sync>,
    pub reminders: Option<Arc<CardReminders>>,
    pub desk: Option<Arc<CardsDesk>>,
}

#[derive(Clone)]
struct HeldApproval {
    session_id: String,
    request_id: String,
    input: Value,
    expires_at: i64,
}

#[derive(Default)]
struct QuietState {
    held: Vec<HeldApproval>,
    next_timer_id: u64,
    timer: Option<(u64, Option<Cancel>)>,
}

pub struct DbNotices {
    deps: DbNoticesDeps,
    quiet: Mutex<QuietState>,
}

impl DbNotices {
    pub fn new(deps: DbNoticesDeps) -> Arc<Self> {
        Arc::new(Self { deps, quiet: Mutex::default() })
    }

    pub fn stop(&self) {
        let cancel = {
            let mut q = self.quiet.lock().unwrap();
            q.held.clear();
            q.timer.take().and_then(|(_, c)| c)
        };
        if let Some(cancel) = cancel {
            cancel();
        }
    }

    #[cfg(test)]
    pub fn held_count(&self) -> usize {
        self.quiet.lock().unwrap().held.len()
    }

    pub fn handle_db(self: &Arc<Self>, event: DbAttentionEvent) {
        match event {
            DbAttentionEvent::ApprovalShown { session_id, request_id, input, expires_at } => {
                let item = HeldApproval { session_id, request_id, input, expires_at };
                if self.offer_quiet(item.clone()) {
                    return;
                }
                self.send_approval(item);
            }
            DbAttentionEvent::ApprovalReminder { session_id, request_id, input, expires_at } => {
                if (self.deps.quiet_end)().is_some() {
                    log_info!("telegram", "db approval {request_id}: reminder not sent in quiet hours");
                    return;
                }
                let now = self.deps.clock.now();
                self.spawn_deliver(
                    session_id,
                    "db approval reminder",
                    Arc::new(move |chat| reminder_notice_html(chat, &input, expires_at, now)),
                    None,
                    None,
                );
            }
            DbAttentionEvent::LoginNeeded { session_id, connection_id, connection_name } => {
                if (self.deps.quiet_end)().is_some() {
                    log_info!("telegram", "db login for connection {connection_id}: notice not sent in quiet hours");
                    return;
                }
                self.spawn_deliver(
                    session_id,
                    "db login",
                    Arc::new(move |chat| login_notice_html(chat, &connection_name)),
                    None,
                    None,
                );
            }
        }
    }

    pub fn handle_vault(self: &Arc<Self>, event: VaultCardShown) {
        if (self.deps.quiet_end)().is_some() {
            log_info!("telegram", "vault card: notice not sent in quiet hours");
            return;
        }
        let item_id = vault_notice_item(&event.input);
        let input = event.input;
        self.spawn_deliver(
            event.session_id,
            "vault card",
            Arc::new(move |chat| vault_notice_html(chat, &input)),
            None,
            Some(ExtraLink { path: vault_settings_path(item_id.as_deref()), label: OPEN_VAULT, instead_of_chat: false }),
        );
    }

    fn arm_quiet_timer(self: &Arc<Self>, end: i64, replace: bool) {
        let (my_id, prev) = {
            let mut q = self.quiet.lock().unwrap();
            if !replace && q.timer.is_some() {
                return;
            }
            let prev = q.timer.take().and_then(|(_, c)| c);
            q.next_timer_id = q.next_timer_id.wrapping_add(1);
            let my_id = q.next_timer_id;
            q.timer = Some((my_id, None));
            (my_id, prev)
        };
        if let Some(cancel) = prev {
            cancel();
        }
        let delay = (end - self.deps.clock.now()).max(MIN_TIMER_MS);
        let me = self.clone();
        let cancel = self.deps.clock.set_timer(
            Box::new(move || {
                let active = {
                    let mut q = me.quiet.lock().unwrap();
                    if q.timer.as_ref().is_some_and(|(id, _)| *id == my_id) {
                        q.timer = None;
                        true
                    } else {
                        false
                    }
                };
                if active {
                    me.flush_quiet();
                }
            }),
            delay,
        );
        let stale = {
            let mut q = self.quiet.lock().unwrap();
            if let Some((_, slot)) = q.timer.as_mut().filter(|(id, _)| *id == my_id) {
                *slot = Some(cancel);
                None
            } else {
                Some(cancel)
            }
        };
        if let Some(cancel) = stale {
            cancel();
        }
    }

    fn offer_quiet(self: &Arc<Self>, item: HeldApproval) -> bool {
        let Some(end) = (self.deps.quiet_end)() else {
            return false;
        };
        {
            let mut q = self.quiet.lock().unwrap();
            q.held.retain(|h| h.request_id != item.request_id);
            q.held.push(item);
            while q.held.len() > MAX_HELD {
                q.held.remove(0);
            }
        }
        self.arm_quiet_timer(end, false);
        true
    }

    pub fn flush_quiet(self: &Arc<Self>) {
        if let Some(end) = (self.deps.quiet_end)() {
            let has_held = !self.quiet.lock().unwrap().held.is_empty();
            if has_held {
                self.arm_quiet_timer(end, true);
            }
            return;
        }
        let items: Vec<HeldApproval> = {
            let mut q = self.quiet.lock().unwrap();
            q.held.drain(..).collect()
        };
        let mut sent = 0usize;
        for item in items {
            if !(self.deps.still_waiting)(&item.session_id, &item.request_id) {
                continue;
            }
            sent += 1;
            self.send_approval(item);
        }
        if sent > 0 {
            log_info!("telegram", "quiet hours over: {sent} held database approval notice(s) still waiting, sent");
        }
    }

    fn send_approval(self: &Arc<Self>, p: HeldApproval) {
        let now = self.deps.clock.now();
        let req_id = p.request_id.clone();
        let sess_id = p.session_id.clone();
        let input = p.input;
        let expires_at = p.expires_at;
        self.spawn_deliver(
            p.session_id,
            "db approval",
            Arc::new(move |chat| approval_notice_html(chat, &input, expires_at, now)),
            Some((sess_id, req_id)),
            Some(ExtraLink { path: WAITING_PATH.to_owned(), label: OPEN_WAITING, instead_of_chat: true }),
        );
    }

    fn spawn_deliver(
        self: &Arc<Self>,
        asked: String,
        label: &'static str,
        render: Arc<dyn Fn(&DescribedChat) -> String + Send + Sync>,
        approval_meta: Option<(String, String)>,
        extra: Option<ExtraLink>,
    ) {
        let chats: Vec<String> = (self.deps.connected_chats)()
            .into_iter()
            .filter(|c| (self.deps.can_send)(c))
            .collect();
        if chats.is_empty() {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            me.deliver(chats, asked, label, render, approval_meta, extra).await;
        });
    }

    async fn deliver(
        &self,
        chats: Vec<String>,
        asked: String,
        label: &str,
        render: Arc<dyn Fn(&DescribedChat) -> String + Send + Sync>,
        approval_meta: Option<(String, String)>,
        extra: Option<ExtraLink>,
    ) {
        let session_id = (self.deps.canonical)(&asked);
        let chat = (self.deps.describe)(&session_id);
        let mut html = render(&chat);
        let chat_url = (self.deps.chat_link)(&chat.project, chat.provider_id.as_deref(), &session_id).await;
        let mut placed = Vec::new();
        let extra_url = match &extra {
            Some(link) => (self.deps.path_link)(&link.path).await.filter(|u| !u.is_empty()),
            None => None,
        };
        // A link to where the notice is answered replaces the chat's own link; without it the chat's stays.
        let replaces_chat = extra.as_ref().is_some_and(|l| l.instead_of_chat) && extra_url.is_some();
        if let Some(ref url) = chat_url.as_deref().filter(|u| !u.is_empty() && !replaces_chat) {
            placed.push(place_link(url, OPEN_IN_PPM));
        }
        if let (Some(link), Some(url)) = (&extra, &extra_url) {
            placed.push(place_link(url, link.label));
        }
        let mut buttons: Vec<(String, String)> = Vec::new();
        for link in placed {
            if let Some(inline) = link.inline {
                html.push_str(&format!("\n\n{inline}"));
            }
            if let Some(btn) = link.button {
                buttons.push(btn);
            }
        }
        let rows: Vec<Value> = buttons
            .iter()
            .map(|(text, url)| json!([{"text": text, "url": url}]))
            .collect();
        let fallback_html = (!buttons.is_empty()).then(|| {
            let mut fb = html.clone();
            for (text, url) in &buttons {
                fb.push_str(&format!("\n\n{}: {}", escape_html(text), escape_html(url)));
            }
            fb
        });
        let markup = (!rows.is_empty()).then(|| json!({"inline_keyboard": rows}));
        let since = self.deps.clock.now();
        for chat_id in chats {
            let mut opts = SendTaskOptions::new(label);
            opts.silent = Some(self.deps.silent.clone());
            if let Some((ref appr_sess, ref req_id)) = approval_meta {
                let reminders = self.deps.reminders.clone();
                let desk = self.deps.desk.clone();
                let still_fn = self.deps.still_waiting.clone();
                let (appr_sess, req_id, chat_id_s) = (appr_sess.clone(), req_id.clone(), chat_id.clone());
                let (chat_info, url_s, html_v, rows_v) = (chat.clone(), chat_url.clone(), html.clone(), rows.clone());
                opts.on_sent = Some(Arc::new(move |message_id, was_silent| {
                    let title = format!("Database change from “{}”", chat_info.title);
                    let project = (!chat_info.project.is_empty()).then(|| chat_info.project.clone());
                    if was_silent {
                        if let Some(ref rem) = reminders {
                            let (still_fn, s, r) = (still_fn.clone(), appr_sess.clone(), req_id.clone());
                            rem.schedule(ReminderRequest {
                                chat_id: chat_id_s.clone(),
                                message_id,
                                still_waiting: Arc::new(move || still_fn(&s, &r)),
                                label: "db approval".into(),
                                project: project.clone(),
                                title: Some(title.clone()),
                                url: url_s.clone(),
                            });
                        }
                    }
                    if let Some(ref desk) = desk {
                        let (still_fn, s, r) = (still_fn.clone(), appr_sess.clone(), req_id.clone());
                        let (hv, rv) = (html_v.clone(), rows_v.clone());
                        // Sent again at the bottom of the chat: its reminder replies to the new message.
                        let (rem_m, chat_m) = (reminders.clone(), chat_id_s.clone());
                        let moved: Arc<dyn Fn(i64, i64) + Send + Sync> = Arc::new(move |old_id, new_id| {
                            if let Some(rem) = &rem_m {
                                rem.moved(&chat_m, old_id, new_id);
                            }
                        });
                        desk.put(
                            &chat_id_s,
                            DeskEntry {
                                key: format!("db:{req_id}"),
                                icon: "🗄".into(),
                                project,
                                title,
                                since,
                                urgent: false,
                                report: false,
                                message_id: Some(message_id),
                                still_waiting: Arc::new(move || still_fn(&s, &r)),
                                view: Arc::new(move || Some((hv.clone(), rv.clone()))),
                                groups: vec![],
                                answers: vec![],
                                moved: Some(moved),
                                retired: None,
                            },
                        );
                    }
                }));
            }
            self.deps.queue.enqueue(
                &chat_id,
                send_message_task(
                    &self.deps.queue,
                    &chat_id,
                    Message { html: html.clone(), markup: markup.clone(), fallback_html: fallback_html.clone(), reply_to: None },
                    opts,
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::{
        card_reminders::{CardReminderSettings, CardRemindersDeps, REMINDER_HTML},
        client::fake::*,
        send_queue::Options,
    };
    use std::{
        sync::atomic::{AtomicBool, AtomicI64, Ordering},
        time::Duration,
    };

    struct TestClock {
        inner: Arc<TestClockInner>,
    }
    struct TestClockInner {
        now: AtomicI64,
        timers: Mutex<Vec<(usize, i64, bool, Option<Box<dyn FnOnce() + Send>>)>>,
        next_id: Mutex<usize>,
    }
    impl TestClock {
        fn new(start: i64) -> Arc<Self> {
            Arc::new(Self {
                inner: Arc::new(TestClockInner { now: AtomicI64::new(start), timers: Mutex::default(), next_id: Mutex::new(1) }),
            })
        }
        fn advance(&self, ms: i64) {
            let target = self.inner.now.load(Ordering::SeqCst) + ms;
            self.inner.now.store(target, Ordering::SeqCst);
            loop {
                let next = {
                    let mut list = self.inner.timers.lock().unwrap();
                    let idx = list
                        .iter()
                        .enumerate()
                        .filter(|(_, (_, at, cancelled, cb))| !*cancelled && cb.is_some() && *at <= target)
                        .min_by_key(|(_, (_, at, _, _))| *at)
                        .map(|(i, _)| i);
                    idx.and_then(|i| list.remove(i).3)
                };
                match next {
                    Some(cb) => cb(),
                    None => break,
                }
            }
        }
    }
    impl Clock for TestClock {
        fn now(&self) -> i64 {
            self.inner.now.load(Ordering::SeqCst)
        }
        fn set_timer(&self, cb: Box<dyn FnOnce() + Send>, delay_ms: i64) -> Cancel {
            let mut nid = self.inner.next_id.lock().unwrap();
            let id = *nid;
            *nid += 1;
            let at = self.now() + delay_ms.max(0);
            self.inner.timers.lock().unwrap().push((id, at, false, Some(cb)));
            let inner = self.inner.clone();
            Box::new(move || {
                for t in inner.timers.lock().unwrap().iter_mut() {
                    if t.0 == id {
                        t.2 = true;
                        t.3 = None;
                    }
                }
            })
        }
    }

    #[test]
    fn formats_db_and_vault_notices_and_withholds_passwords() {
        let chat = DescribedChat { project: "api".into(), provider_id: Some("claude".into()), title: "Fix jobs".into() };
        let html = approval_notice_html(
            &chat,
            &json!({"connectionName":"prod_main","group":"Prod","database":"billing","sql":"UPDATE clients SET iban='GB00ACME' WHERE name='Acme Ltd'","reason":"Fix Acme Ltd's bank details","expectedRows":1}),
            1_000_000 + 30 * 60_000,
            1_000_000,
        );
        assert!(html.contains("A chat in <b>api</b> wants to change <b>prod_main</b> (database billing) (<b>PROD</b>)."), "{html}");
        assert!(html.contains("It expects 1 row to change."));
        assert!(html.contains("within 30 minutes"));
        assert!(html.contains(ANSWER_IN_PPM));
        // Nothing of what it asks: no SQL, no reason, no chat title (a client's data can sit in any of them).
        for secret in ["UPDATE", "clients", "GB00ACME", "Acme", "bank details", "Fix jobs", "<pre>", "Why:"] {
            assert!(!html.contains(secret), "{secret} must stay in PPM: {html}");
        }

        let unlabelled = approval_notice_html(&chat, &json!({"connectionName":"main","sql":"DELETE FROM t","expectedRows":3}), 1_000_000 + 60_000, 1_000_000);
        assert!(unlabelled.contains("(no environment label)"), "{unlabelled}");
        assert!(unlabelled.contains("It expects 3 rows to change."));
        assert!(!approval_notice_html(&chat, &json!({"connectionName":"main"}), 1_000_000 + 60_000, 1_000_000).contains("expects"));
        assert!(approval_notice_html(&DescribedChat::default(), &json!({"connectionName":"main"}), 1_000_000 + 60_000, 1_000_000).contains("A chat wants to change"));

        let login = login_notice_html(&chat, "prod");
        assert!(login.contains("A database needs you to log in"));
        assert!(login.contains(LOGIN_IN_PPM));

        let id1 = "11111111-1111-4111-8111-111111111111";
        let sec = vault_notice_html(
            &chat,
            &json!({"kind":"read-secure","items":[{"id":id1,"name":"API Key"}],"requested":[id1],"purpose":"SECRET_PURPOSE"}),
        );
        assert!(sec.contains("asks to read the <b>Secure</b> item <b>API Key</b>."));
        assert!(!sec.contains("SECRET_PURPOSE"));
        assert_eq!(vault_notice_item(&json!({"kind":"read-secure","requested":[id1]})).as_deref(), Some(id1));
        assert_eq!(vault_settings_path(Some(id1)), format!("/?openVault={id1}"));
        assert_eq!(vault_settings_path(Some("not-a-uuid")), "/?openVault=all");

        let prop = vault_notice_html(
            &chat,
            &json!({"kind":"propose","name":"AI Proposed Name","suggestedTier":"sealed"}),
        );
        assert!(prop.contains("Save to the vault?"));
        assert!(prop.contains("suggested tier: <b>Sealed</b>"));
        assert!(!prop.contains("AI Proposed Name"));
    }

    #[test]
    fn the_environment_is_read_from_the_folder_and_the_name_the_way_the_card_reads_it() {
        assert_eq!(db_environment(Some("Prod"), "payroll"), Some("PROD"));
        assert_eq!(db_environment(None, "staging_payroll"), Some("STAGING"));
        assert_eq!(db_environment(Some("Demo"), "umbrella"), Some("DEMO"));
        assert_eq!(db_environment(Some("Nxsys"), "dev_payroll"), Some("DEV"));
        assert_eq!(db_environment(None, "preprod"), Some("STAGING"));
        assert_eq!(db_environment(Some("Test"), "prd_main"), Some("PROD"));
        assert_eq!(db_environment(Some("Demo"), "prod_payroll"), Some("PROD"), "the more dangerous wins");
        assert_eq!(db_environment(None, "demographics"), None);
        assert_eq!(db_environment(None, "product catalog"), None);
        assert_eq!(db_environment(None, "main"), None);
    }

    #[tokio::test]
    async fn quiet_hold_silent_reminder_and_vault_open_button() {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(unthrottled(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let clock = TestClock::new(10_000);
        let quiet: Arc<Mutex<Option<i64>>> = Arc::new(Mutex::new(Some(100_000)));
        let waiting = Arc::new(AtomicBool::new(true));
        let silent = Arc::new(AtomicBool::new(true));
        let (q1, q2, w1, s1) = (quiet.clone(), quiet.clone(), waiting.clone(), silent.clone());
        let reminders = CardReminders::new(CardRemindersDeps {
            queue: queue.clone(),
            clock: clock.clone(),
            quiet_end: Arc::new(move || *q1.lock().unwrap()),
            delay_ms: Some(5_000),
            settings: Arc::new(CardReminderSettings::default),
            desk_message: None,
        });
        let notices = DbNotices::new(DbNoticesDeps {
            queue: queue.clone(),
            chat_link: Arc::new(|p, _, sid| {
                let u = format!("https://ppm.example.com/project/{p}?openChat={sid}");
                Box::pin(async move { Some(u) })
            }),
            path_link: Arc::new(|path| {
                let u = format!("https://ppm.example.com{path}");
                Box::pin(async move { Some(u) })
            }),
            connected_chats: Arc::new(|| vec!["7".into()]),
            can_send: Arc::new(|_| true),
            describe: Arc::new(|_| DescribedChat { project: "api".into(), provider_id: Some("claude".into()), title: "Fix".into() }),
            canonical: Arc::new(|s| s.to_owned()),
            clock: clock.clone(),
            quiet_end: Arc::new(move || *q2.lock().unwrap()),
            still_waiting: Arc::new(move |_, _| w1.load(Ordering::SeqCst)),
            silent: Arc::new(move || s1.load(Ordering::SeqCst)),
            reminders: Some(reminders.clone()),
            desk: None,
        });

        // In quiet hours: approval is held; login and vault are dropped.
        notices.handle_db(DbAttentionEvent::ApprovalShown {
            session_id: "s1".into(),
            request_id: "r1".into(),
            input: json!({"connectionName":"prod","sql":"UPDATE t SET a=1","reason":"fix"}),
            expires_at: 1_900_000,
        });
        notices.handle_db(DbAttentionEvent::LoginNeeded {
            session_id: "s1".into(),
            connection_id: 1,
            connection_name: "prod".into(),
        });
        notices.handle_vault(VaultCardShown {
            session_id: "s1".into(),
            input: json!({"kind":"propose","suggestedTier":"secure"}),
        });
        tokio::task::yield_now().await;
        queue.when_idle().await;
        assert_eq!(notices.held_count(), 1);
        assert!(fake.sent("sendMessage").is_empty());

        // Quiet hours end -> held approval sends silently (with HTTPS button) and schedules a reminder.
        *quiet.lock().unwrap() = None;
        clock.advance(90_000);
        tokio::time::sleep(Duration::from_millis(20)).await;
        queue.when_idle().await;
        let calls = fake.sent("sendMessage");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["disable_notification"], true);
        // One link, to Waiting on you, where the change is answered; no SQL and no reason in the text.
        let kb = calls[0]["reply_markup"]["inline_keyboard"].as_array().unwrap();
        assert_eq!(kb.len(), 1);
        assert_eq!(kb[0][0]["text"], OPEN_WAITING);
        assert_eq!(kb[0][0]["url"], "https://ppm.example.com/waiting");
        let text = calls[0]["text"].as_str().unwrap();
        assert!(!text.contains("UPDATE") && !text.contains("fix"), "{text}");

        // Reminder fires 5s later while still waiting.
        clock.advance(5_000);
        queue.when_idle().await;
        let calls = fake.sent("sendMessage");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1]["text"], REMINDER_HTML);
        assert_eq!(calls[1]["reply_parameters"]["message_id"], 101);

        // Vault card outside quiet hours includes Open in PPM + Open Vault URL buttons.
        silent.store(false, Ordering::SeqCst);
        let item_id = "22222222-2222-4222-8222-222222222222";
        notices.handle_vault(VaultCardShown {
            session_id: "s1".into(),
            input: json!({"kind":"read-sealed","item":{"id":item_id,"name":"Passport"}}),
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        queue.when_idle().await;
        let calls = fake.sent("sendMessage");
        assert_eq!(calls.len(), 3);
        let kb = calls[2]["reply_markup"]["inline_keyboard"].as_array().unwrap();
        assert_eq!(kb.len(), 2);
        assert_eq!(kb[0][0]["text"], OPEN_IN_PPM);
        assert_eq!(kb[1][0]["text"], OPEN_VAULT);
        assert_eq!(kb[1][0]["url"], format!("https://ppm.example.com/?openVault={item_id}"));
    }
}
