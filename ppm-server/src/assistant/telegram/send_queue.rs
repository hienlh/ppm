//! Everything the bridge sends goes through here: one lane per Telegram chat, run in order, lanes independent of
//! each other (`assistant-telegram-send-queue.ts`).
//!
//! - Who may receive it is checked before every call, not when the message was queued: a chat revoked mid-turn gets
//!   nothing more and its lane is emptied.
//! - A rate limit is waited out in the lane that hit it; the other chats carry on.
//! - A final message is retried until 15 minutes after it was queued and only then logged as lost; a draft (an edit
//!   of a streaming answer) gives up after two minutes.
//! - A task queued under the key of one still waiting replaces it (a burst of streamed text becomes one edit).
//! - A send that may have arrived is not repeated blindly: at most one more try after 30 s, or none for a message
//!   whose duplicate is worse than its loss. A card can arrive twice, never more.
use super::client::{Client, Failure, Reply, SendOptions};
use super::ports::BoxFut;
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;

pub const FINAL_DEADLINE: Duration = Duration::from_secs(15 * 60);
pub const DRAFT_DEADLINE: Duration = Duration::from_secs(2 * 60);
pub const EDIT_INTERVAL: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
pub const MAYBE_SENT_RESEND: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done,
    Retry { after: Duration, why: String },
    Failed(String),
}

pub(crate) type Run = Arc<dyn Fn(Arc<Client>) -> BoxFut<Outcome> + Send + Sync>;
type Dropped = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct Task {
    pub key: Option<String>,
    pub final_: bool,
    /// For the log; never message text.
    pub label: String,
    pub run: Run,
    pub on_dropped: Option<Dropped>,
}

/// What one Bot API answer means for the task that made the call.
pub fn outcome_of(res: &Result<(), Failure>, attempts: u32) -> Outcome {
    let Err(f) = res else { return Outcome::Done };
    match f.error_code {
        Some(429) => Outcome::Retry { after: Duration::from_secs(f.retry_after.unwrap_or(1).max(1)), why: "rate-limited".into() },
        None => retry_backoff(attempts, f),
        Some(c) if c >= 500 => retry_backoff(attempts, f),
        Some(c) => Outcome::Failed(format!("{c} {}", f.description)),
    }
}

fn retry_backoff(attempts: u32, f: &Failure) -> Outcome {
    let secs = 1u64 << attempts.saturating_sub(1).min(6);
    Outcome::Retry { after: Duration::from_secs(secs).min(MAX_BACKOFF), why: f.description.clone() }
}

struct Entry {
    task: Task,
    enqueued: Instant,
    attempts: u32,
    running: bool,
}

struct Lane {
    id: u64,
    entries: VecDeque<Entry>,
}

pub struct Options {
    pub can_send: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// The wait actually taken for one asked for; a test shrinks it.
    pub scale: fn(Duration) -> Duration,
}

struct Inner {
    client: Arc<Client>,
    options: Options,
    lanes: Mutex<HashMap<String, Lane>>,
    sent_at: Mutex<HashMap<String, Instant>>,
    next_id: AtomicU64,
    idle: Notify,
    stopped: Mutex<bool>,
}

#[derive(Clone)]
pub struct SendQueue(Arc<Inner>);

impl SendQueue {
    pub fn new(client: Arc<Client>, options: Options) -> Self {
        Self(Arc::new(Inner {
            client,
            options,
            lanes: Mutex::default(),
            sent_at: Mutex::default(),
            next_id: AtomicU64::new(1),
            idle: Notify::new(),
            stopped: Mutex::new(false),
        }))
    }

    pub fn enqueue(&self, chat_id: &str, task: Task) {
        if *self.0.stopped.lock().unwrap() {
            return;
        }
        let spawn_id = {
            let mut lanes = self.0.lanes.lock().unwrap();
            let fresh = !lanes.contains_key(chat_id);
            let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
            let lane = lanes.entry(chat_id.to_owned()).or_insert_with(|| Lane { id, entries: VecDeque::new() });
            let waiting = task.key.as_ref().and_then(|k| lane.entries.iter_mut().find(|e| !e.running && e.task.key.as_ref() == Some(k)));
            match waiting {
                Some(e) => {
                    let final_ = task.final_ || e.task.final_;
                    e.task = Task { final_, ..task };
                }
                None => lane.entries.push_back(Entry { task, enqueued: Instant::now(), attempts: 0, running: false }),
            }
            fresh.then_some(lane.id)
        };
        if let Some(id) = spawn_id {
            let inner = self.0.clone();
            let chat = chat_id.to_owned();
            tokio::spawn(async move { inner.drain(chat, id).await });
        }
    }

    /// A `sendMessage` to this chat succeeded; read by the notification suppressor.
    pub fn note_sent(&self, chat_id: &str) {
        self.0.sent_at.lock().unwrap().insert(chat_id.to_owned(), Instant::now());
    }
    pub fn last_sent_at(&self, chat_id: &str) -> Option<Instant> {
        self.0.sent_at.lock().unwrap().get(chat_id).copied()
    }

    /// Drops everything waiting for the chat; a call already in flight is not answered further.
    pub fn forget(&self, chat_id: &str, why: &str) {
        self.0.forget(chat_id, why);
    }

    pub fn stop(&self) {
        *self.0.stopped.lock().unwrap() = true;
        let chats: Vec<String> = self.0.lanes.lock().unwrap().keys().cloned().collect();
        for chat in chats {
            self.0.forget(&chat, "bridge stopped");
        }
    }

    /// Resolves once no lane has work left (tests, and a clean stop).
    #[cfg(test)]
    pub async fn when_idle(&self) {
        loop {
            let waiting = self.0.idle.notified();
            tokio::pin!(waiting);
            waiting.as_mut().enable();
            if self.0.lanes.lock().unwrap().is_empty() {
                return;
            }
            waiting.await;
        }
    }
}

impl Inner {
    fn forget(&self, chat_id: &str, why: &str) {
        self.sent_at.lock().unwrap().remove(chat_id);
        let dropped: Vec<Dropped> = {
            let mut lanes = self.lanes.lock().unwrap();
            match lanes.remove(chat_id) {
                Some(lane) => lane.entries.iter().filter(|e| !e.running).filter_map(|e| e.task.on_dropped.clone()).collect(),
                None => return,
            }
        };
        for d in dropped {
            d(why);
        }
        self.idle.notify_waiters();
    }

    async fn drain(self: Arc<Self>, chat: String, id: u64) {
        loop {
            enum Step {
                Gone,
                Forbidden(usize),
                Run(Task, u32),
            }
            let step = {
                let mut lanes = self.lanes.lock().unwrap();
                match lanes.get_mut(&chat) {
                    Some(lane) if lane.id == id => {
                        if lane.entries.is_empty() {
                            lanes.remove(&chat);
                            drop(lanes);
                            self.idle.notify_waiters();
                            return;
                        }
                        if !(self.options.can_send)(&chat) {
                            Step::Forbidden(lane.entries.len())
                        } else {
                            let e = &mut lane.entries[0];
                            e.running = true;
                            e.attempts += 1;
                            Step::Run(e.task.clone(), e.attempts)
                        }
                    }
                    _ => Step::Gone,
                }
            };
            let (task, attempts) = match step {
                Step::Gone => return,
                Step::Forbidden(n) => {
                    log_info!("telegram", "chat {chat} is not connected any more: {n} message(s) dropped");
                    self.forget(&chat, "chat is not connected");
                    return;
                }
                Step::Run(t, a) => (t, a),
            };
            let outcome = (task.run)(self.client.clone()).await;
            let (action, dropped) = {
                let mut lanes = self.lanes.lock().unwrap();
                let Some(lane) = lanes.get_mut(&chat).filter(|l| l.id == id) else { return };
                let entry = &mut lane.entries[0];
                entry.running = false;
                let _ = attempts;
                match outcome {
                    Outcome::Retry { after, why } => {
                        let deadline = if entry.task.final_ { FINAL_DEADLINE } else { DRAFT_DEADLINE };
                        if entry.enqueued.elapsed() + after <= deadline {
                            (Some(after), None)
                        } else {
                            let why = format!("gave up after {}s ({why})", entry.enqueued.elapsed().as_secs());
                            let e = lane.entries.pop_front().unwrap();
                            (None, Some((e, why)))
                        }
                    }
                    Outcome::Done => {
                        lane.entries.pop_front();
                        (None, None)
                    }
                    Outcome::Failed(why) => {
                        let e = lane.entries.pop_front().unwrap();
                        (None, Some((e, why)))
                    }
                }
            };
            if let Some(after) = action {
                tokio::time::sleep((self.options.scale)(after)).await;
                continue;
            }
            if let Some((entry, why)) = dropped {
                if entry.task.final_ {
                    log_warn!("telegram", "{} to chat {chat} not delivered: {why}", entry.task.label);
                }
                if let Some(d) = &entry.task.on_dropped {
                    d(&why);
                }
            }
        }
    }
}

/// A button Telegram refused for its URL: the message is sent again without URL buttons.
pub fn button_url_invalid(description: &str) -> bool {
    let d = description.to_ascii_lowercase();
    d.contains("button_url_invalid") || d.contains("wrong http url") || d.contains("unsupported url protocol")
}

pub struct Message {
    pub html: String,
    pub markup: Option<Value>,
    /// Replaces the text when Telegram refuses a URL button, so the link still reaches the chat.
    pub fallback_html: Option<String>,
    pub reply_to: Option<i64>,
}

pub struct SendTaskOptions {
    pub label: String,
    pub final_: bool,
    pub key: Option<String>,
    /// Asked when the message is actually sent, not when it was queued.
    pub silent: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// `true` (default): one more try after 30 s of a send that may have arrived; `false`: none.
    pub resend_once: bool,
    pub on_sent: Option<Arc<dyn Fn(i64, bool) + Send + Sync>>,
    pub on_dropped: Option<Dropped>,
}

impl SendTaskOptions {
    pub fn new(label: &str) -> Self {
        Self { label: label.into(), final_: true, key: None, silent: None, resend_once: true, on_sent: None, on_dropped: None }
    }
}

/// A task that sends one new message.
pub fn send_message_task(queue: &SendQueue, chat_id: &str, message: Message, opts: SendTaskOptions) -> Task {
    let message = Arc::new(message);
    send_built_message_task(
        queue,
        chat_id,
        Arc::new(move || {
            let m = message.clone();
            Box::pin(async move { m })
        }),
        opts,
    )
}

/// A task that builds its message asynchronously once (e.g. after priming path links) and sends it.
pub fn send_built_message_task(
    queue: &SendQueue,
    chat_id: &str,
    build: Arc<dyn Fn() -> super::ports::BoxFut<Arc<Message>> + Send + Sync>,
    opts: SendTaskOptions,
) -> Task {
    struct State {
        attempts: u32,
        silent: Option<bool>,
        maybe_delivered: bool,
        built: Option<Arc<Message>>,
    }
    let state = Arc::new(Mutex::new(State { attempts: 0, silent: None, maybe_delivered: false, built: None }));
    let queue = queue.clone();
    let chat = chat_id.to_owned();
    let label = opts.label.clone();
    let (silent_fn, resend_once, on_sent) = (opts.silent.clone(), opts.resend_once, opts.on_sent.clone());
    let run: Run = Arc::new(move |client: Arc<Client>| {
        let (state, build, queue, chat, label, silent_fn, on_sent) =
            (state.clone(), build.clone(), queue.clone(), chat.clone(), label.clone(), silent_fn.clone(), on_sent.clone());
        Box::pin(async move {
            let existing = state.lock().unwrap().built.clone();
            let message = match existing {
                Some(m) => m,
                None => {
                    let built = build().await;
                    state.lock().unwrap().built = Some(built.clone());
                    built
                }
            };
            let (attempts, silent) = {
                let mut st = state.lock().unwrap();
                st.attempts += 1;
                if st.silent.is_none() {
                    st.silent = Some(silent_fn.as_ref().is_some_and(|f| f()));
                }
                (st.attempts, st.silent.unwrap())
            };
            let base = SendOptions { reply_markup: message.markup.clone(), reply_to: message.reply_to, silent };
            let mut res: Reply = client.send_message(&chat, &message.html, &base).await;
            if let (Err(f), Some(markup)) = (&res, &message.markup) {
                if f.error_code == Some(400) && button_url_invalid(&f.description) {
                    let rows: Vec<Value> = markup["inline_keyboard"]
                        .as_array()
                        .map(|rows| {
                            rows.iter()
                                .map(|r| Value::Array(r.as_array().map(|b| b.iter().filter(|x| x.get("url").is_none()).cloned().collect()).unwrap_or_default()))
                                .filter(|r| r.as_array().is_some_and(|a| !a.is_empty()))
                                .collect()
                        })
                        .unwrap_or_default();
                    log_info!("telegram", "{label}: Telegram refused a link button; sending it with the link in the text");
                    let again = SendOptions {
                        reply_markup: (!rows.is_empty()).then(|| serde_json::json!({"inline_keyboard": rows})),
                        ..base.clone()
                    };
                    res = client.send_message(&chat, message.fallback_html.as_deref().unwrap_or(&message.html), &again).await;
                }
            }
            match &res {
                Ok(sent) => {
                    queue.note_sent(&chat);
                    if let (Some(cb), Some(id)) = (&on_sent, sent["message_id"].as_i64()) {
                        cb(id, silent);
                    }
                    return Outcome::Done;
                }
                Err(f) if f.maybe_sent => {
                    let again = {
                        let mut st = state.lock().unwrap();
                        let was = st.maybe_delivered;
                        st.maybe_delivered = true;
                        was
                    };
                    if again || !resend_once {
                        return Outcome::Failed(format!("Telegram did not answer ({}); it may have arrived, so it is not sent again", f.description));
                    }
                    log_info!("telegram", "{label}: Telegram did not answer ({}); sending it once more in {}s, it may arrive twice", f.description, MAYBE_SENT_RESEND.as_secs());
                    return Outcome::Retry { after: MAYBE_SENT_RESEND, why: f.description.clone() };
                }
                _ => {}
            }
            outcome_of(&res.map(|_| ()), attempts)
        })
    });
    Task { key: opts.key, final_: opts.final_, label: opts.label, run, on_dropped: opts.on_dropped }
}

/// A task that edits a message in place (`None` markup leaves the buttons as they are).
pub fn edit_message_task(chat_id: &str, message_id: i64, html: String, markup: Option<Value>, opts: SendTaskOptions, last: bool) -> Task {
    let attempts = Arc::new(Mutex::new(0u32));
    let chat = chat_id.to_owned();
    let html = Arc::new(html);
    let markup = Arc::new(markup);
    let run: Run = Arc::new(move |client: Arc<Client>| {
        let (attempts, chat, html, markup) = (attempts.clone(), chat.clone(), html.clone(), markup.clone());
        Box::pin(async move {
            let n = {
                let mut a = attempts.lock().unwrap();
                *a += 1;
                *a
            };
            match client.edit_message_text(&chat, message_id, &html, markup.as_ref().as_ref(), last).await {
                Ok(Some(())) => Outcome::Done,
                Ok(None) => Outcome::Retry { after: EDIT_INTERVAL, why: "edit spacing".into() },
                Err(f) => outcome_of(&Err(f), n),
            }
        })
    });
    Task { key: opts.key, final_: opts.final_, label: opts.label, run, on_dropped: opts.on_dropped }
}

#[cfg(test)]
mod tests {
    use super::super::client::fake::*;
    use super::*;

    fn queue(fake: &Arc<Fake>, allowed: bool) -> SendQueue {
        SendQueue::new(Arc::new(client(fake)), Options { can_send: Arc::new(move |_| allowed), scale: |_| Duration::ZERO })
    }
    fn msg(text: &str) -> Message {
        Message { html: text.into(), markup: None, fallback_html: None, reply_to: None }
    }

    #[tokio::test]
    async fn a_lane_sends_in_order() {
        let fake = Fake::new();
        let q = queue(&fake, true);
        for t in ["a", "b", "c"] {
            q.enqueue("5", send_message_task(&q, "5", msg(t), SendTaskOptions::new("t")));
        }
        q.when_idle().await;
        assert_eq!(fake.texts(), ["a", "b", "c"]);
    }
    #[tokio::test]
    async fn a_chat_that_is_not_allowed_gets_nothing_and_its_drops_are_reported() {
        let fake = Fake::new();
        let q = queue(&fake, false);
        let dropped = Arc::new(Mutex::new(Vec::<String>::new()));
        let d = dropped.clone();
        let mut o = SendTaskOptions::new("t");
        o.on_dropped = Some(Arc::new(move |why| d.lock().unwrap().push(why.into())));
        q.enqueue("5", send_message_task(&q, "5", msg("a"), o));
        q.when_idle().await;
        assert!(fake.texts().is_empty());
        assert_eq!(*dropped.lock().unwrap(), ["chat is not connected"]);
    }
    #[tokio::test]
    async fn a_server_error_is_retried_and_a_client_error_is_not() {
        let fake = Fake::new();
        fake.script("sendMessage", refused(502, "Bad Gateway"));
        let q = queue(&fake, true);
        q.enqueue("5", send_message_task(&q, "5", msg("a"), SendTaskOptions::new("t")));
        q.when_idle().await;
        assert_eq!(fake.texts(), ["a", "a"]);
        let fake = Fake::new();
        fake.script("sendMessage", refused(403, "Forbidden: bot was blocked by the user"));
        let q = queue(&fake, true);
        q.enqueue("5", send_message_task(&q, "5", msg("a"), SendTaskOptions::new("t")));
        q.when_idle().await;
        assert_eq!(fake.texts().len(), 1);
    }
    #[tokio::test]
    async fn a_send_that_may_have_arrived_goes_again_once_and_never_twice() {
        let maybe = || Err(Failure { error_code: None, description: "timed out".into(), retry_after: None, maybe_sent: true });
        let fake = Fake::new();
        fake.script("sendMessage", maybe());
        fake.script("sendMessage", maybe());
        let q = queue(&fake, true);
        q.enqueue("5", send_message_task(&q, "5", msg("a"), SendTaskOptions::new("t")));
        q.when_idle().await;
        assert_eq!(fake.texts().len(), 2, "one more try, then it is left");
        let fake = Fake::new();
        fake.script("sendMessage", maybe());
        let q = queue(&fake, true);
        let mut o = SendTaskOptions::new("reminder");
        o.resend_once = false;
        q.enqueue("5", send_message_task(&q, "5", msg("a"), o));
        q.when_idle().await;
        assert_eq!(fake.texts().len(), 1, "a reminder is dropped rather than doubled");
    }
    #[tokio::test]
    async fn a_task_with_the_key_of_a_waiting_one_replaces_it() {
        let fake = Fake::new();
        let q = queue(&fake, true);
        let key = |t: &str| {
            let mut o = SendTaskOptions::new("t");
            o.key = Some("k".into());
            send_message_task(&q, "5", msg(t), o)
        };
        q.enqueue("5", send_message_task(&q, "5", msg("first"), SendTaskOptions::new("t")));
        q.enqueue("5", key("old"));
        q.enqueue("5", key("new"));
        q.when_idle().await;
        let texts = fake.texts();
        assert!(texts.contains(&"new".to_owned()) && !texts.contains(&"old".to_owned()), "{texts:?}");
    }
    #[tokio::test]
    async fn a_refused_url_button_is_sent_again_without_it() {
        let fake = Fake::new();
        fake.script("sendMessage", refused(400, "Bad Request: BUTTON_URL_INVALID"));
        let q = queue(&fake, true);
        let markup = serde_json::json!({"inline_keyboard":[[{"text":"Open","url":"http://x"},{"text":"OK","callback_data":"a"}]]});
        let m = Message { html: "t".into(), markup: Some(markup), fallback_html: Some("t http://x".into()), reply_to: None };
        q.enqueue("5", send_message_task(&q, "5", m, SendTaskOptions::new("t")));
        q.when_idle().await;
        let calls = fake.sent("sendMessage");
        assert_eq!(calls[1]["text"], "t http://x");
        assert_eq!(calls[1]["reply_markup"]["inline_keyboard"][0].as_array().unwrap().len(), 1);
    }
    #[test]
    fn outcomes_follow_the_error_code() {
        let f = |code: Option<i64>| Failure { error_code: code, description: "d".into(), retry_after: Some(3), maybe_sent: false };
        assert_eq!(outcome_of(&Err(f(Some(429))), 1), Outcome::Retry { after: Duration::from_secs(3), why: "rate-limited".into() });
        assert!(matches!(outcome_of(&Err(f(None)), 3), Outcome::Retry { after, .. } if after == Duration::from_secs(4)));
        assert!(matches!(outcome_of(&Err(f(Some(400))), 1), Outcome::Failed(_)));
        assert_eq!(outcome_of(&Ok(()), 1), Outcome::Done);
    }
}
