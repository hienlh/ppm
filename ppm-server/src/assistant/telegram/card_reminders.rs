//! The reminder for a card sent to Telegram without a sound (the user was at PPM) that nobody has
//! answered since (`assistant-telegram-card-reminders.ts`).
//!
//! - **Once per card, ever.** A card message is reminded about at most once, `delay` after it was
//!   sent (`clawbot.card_reminder_minutes`, 5 by default, or `PPM_TELEGRAM_QUIET_MS` in tests/demos).
//! - **One message for cards due together.** When the first card of a chat comes due, every other
//!   card of that chat due within [`GATHER_MS`] (at most half its own delay) goes in the same
//!   message. A single card replies to the card itself.
//! - **Quiet hours** hold the reminder until they end, then send one message for whatever still
//!   waits.
//! - **With the pinned card desk on**, the reminder is one short line with a sound, sent as a
//!   reply to the desk.
//! - **Never sent twice by a slow Telegram.** Sent with `resend_once: false` (`ifMaybeSent: "drop"`).
use super::{
    card_format::js_space,
    followup_format::is_public_https_url,
    redact::redact_for_telegram,
    send_queue::{send_message_task, Message, SendQueue, SendTaskOptions},
    settings,
};
use crate::{
    assistant::digest::{Cancel, Clock},
    notifications::{escape_html, format::truncate_text},
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, LazyLock, Mutex},
};

/// A card coming due this long after the first one of its chat goes in the same message, but never
/// more than half its own delay early.
pub const GATHER_MS: i64 = 3 * 60_000;
/// Lines listed in one reminder; the rest are counted.
pub const REMINDER_LIST_MAX: usize = 10;
const TITLE_MAX: usize = 80;
const DEFAULT_MINUTES: i64 = 5;
const SEEN_MAX: usize = 2000;

pub const REMINDER_HTML: &str = "⏰ <b>Still waiting for you</b>: nobody has answered the card above yet.";

static DEMO_QUIET_MS: LazyLock<Option<i64>> = LazyLock::new(|| {
    std::env::var("PPM_TELEGRAM_QUIET_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| n as i64)
});

/// `PPM_TELEGRAM_QUIET_MS` when set: the quiet window and the reminder delay both.
pub fn demo_quiet_ms() -> Option<i64> {
    *DEMO_QUIET_MS
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardReminderSettings {
    pub enabled: bool,
    pub minutes: i64,
}

impl Default for CardReminderSettings {
    fn default() -> Self {
        Self { enabled: true, minutes: DEFAULT_MINUTES }
    }
}

/// The settings as stored: on, after 5 minutes, unless set otherwise.
pub fn card_reminder_settings(db: &rusqlite::Connection) -> CardReminderSettings {
    let c = settings::config(db);
    CardReminderSettings {
        enabled: c["card_reminders"] != false,
        minutes: c["card_reminder_minutes"].as_i64().unwrap_or(DEFAULT_MINUTES),
    }
}

pub struct CardRemindersDeps {
    pub queue: SendQueue,
    pub clock: Arc<dyn Clock>,
    /// When the quiet window now running ends; `None` outside quiet hours.
    pub quiet_end: Arc<dyn Fn() -> Option<i64> + Send + Sync>,
    /// Fixed delay (tests); otherwise `PPM_TELEGRAM_QUIET_MS`, otherwise the setting.
    pub delay_ms: Option<i64>,
    pub settings: Arc<dyn Fn() -> CardReminderSettings + Send + Sync>,
    /// The chat's pinned card desk message id, when it has one: the reminder then replies to it.
    pub desk_message: Option<Arc<dyn Fn(&str) -> Option<i64> + Send + Sync>>,
}

pub struct ReminderRequest {
    pub chat_id: String,
    /// The card's message: a single reminder replies to it.
    pub message_id: i64,
    /// Whether the card still waits for an answer when the reminder is due.
    pub still_waiting: Arc<dyn Fn() -> bool + Send + Sync>,
    /// What the card is, for the log.
    pub label: String,
    /// The card's project, shown before its title in a list.
    pub project: Option<String>,
    /// A short title for the list; plain text, escaped here.
    pub title: Option<String>,
    /// Where the card is in PPM; a list line links to it when Telegram can open it.
    pub url: Option<String>,
}

struct Due {
    req: ReminderRequest,
    due_at: i64,
    delay: i64,
    seq: u64,
}

struct TimerSlot {
    id: u64,
    at: i64,
    cancel: Option<Cancel>,
}

#[derive(Default)]
struct State {
    due: HashMap<String, HashMap<String, Due>>,
    timers: HashMap<String, TimerSlot>,
    next_timer_id: u64,
    next_seq: u64,
    seen: HashSet<String>,
    seen_order: VecDeque<String>,
}

pub struct CardReminders {
    deps: CardRemindersDeps,
    state: Mutex<State>,
}

impl CardReminders {
    pub fn new(deps: CardRemindersDeps) -> Arc<Self> {
        Arc::new(Self { deps, state: Mutex::default() })
    }

    pub fn schedule(self: &Arc<Self>, req: ReminderRequest) {
        let cfg = (self.deps.settings)();
        if !cfg.enabled {
            return;
        }
        let key = format!("{}:{}", req.chat_id, req.message_id);
        let delay = self.deps.delay_ms.or_else(demo_quiet_ms).unwrap_or(cfg.minutes * 60_000);
        let due_at = self.deps.clock.now() + delay;
        let chat_id = req.chat_id.clone();
        {
            let mut st = self.state.lock().unwrap();
            if st.seen.contains(&key) {
                return;
            }
            st.seen.insert(key.clone());
            st.seen_order.push_back(key.clone());
            while st.seen.len() > SEEN_MAX {
                if let Some(old) = st.seen_order.pop_front() {
                    st.seen.remove(&old);
                } else {
                    break;
                }
            }
            st.next_seq = st.next_seq.wrapping_add(1);
            let seq = st.next_seq;
            st.due.entry(chat_id.clone()).or_default().insert(key, Due { req, due_at, delay, seq });
        }
        self.arm(&chat_id, due_at);
    }

    /// The card was sent again as `new_id` (the pinned desk moved it to the bottom of the chat): its
    /// reminder, if one is still due, replies to the new message, and the new message is never
    /// reminded twice.
    pub fn moved(&self, chat_id: &str, old_id: i64, new_id: i64) {
        let (old_key, new_key) = (format!("{chat_id}:{old_id}"), format!("{chat_id}:{new_id}"));
        let mut st = self.state.lock().unwrap();
        if st.seen.insert(new_key.clone()) {
            st.seen_order.push_back(new_key.clone());
        }
        let Some(chat) = st.due.get_mut(chat_id) else { return };
        let Some(mut due) = chat.remove(&old_key) else { return };
        due.req.message_id = new_id;
        chat.insert(new_key, due);
    }

    /// Drops every pending reminder (the bridge stopped).
    pub fn clear(&self) {
        let cancels: Vec<Cancel> = {
            let mut st = self.state.lock().unwrap();
            st.due.clear();
            st.timers.drain().filter_map(|(_, slot)| slot.cancel).collect()
        };
        for cancel in cancels {
            cancel();
        }
    }

    /// Cards waiting for their reminder, for tests.
    #[cfg(test)]
    pub fn pending(&self) -> usize {
        self.state.lock().unwrap().due.values().map(HashMap::len).sum()
    }

    /// Makes sure the chat's timer goes off no later than `at`.
    fn arm(self: &Arc<Self>, chat_id: &str, at: i64) {
        let (my_id, prev) = {
            let mut st = self.state.lock().unwrap();
            if st.timers.get(chat_id).is_some_and(|current| current.at <= at) {
                return;
            }
            let prev = st.timers.remove(chat_id).and_then(|s| s.cancel);
            st.next_timer_id = st.next_timer_id.wrapping_add(1);
            let my_id = st.next_timer_id;
            st.timers.insert(chat_id.to_owned(), TimerSlot { id: my_id, at, cancel: None });
            (my_id, prev)
        };
        if let Some(cancel) = prev {
            cancel();
        }
        let delay = (at - self.deps.clock.now()).max(0);
        let me = self.clone();
        let chat = chat_id.to_owned();
        let cancel = self.deps.clock.set_timer(
            Box::new(move || {
                let active = {
                    let mut st = me.state.lock().unwrap();
                    if st.timers.get(&chat).is_some_and(|s| s.id == my_id) {
                        st.timers.remove(&chat);
                        true
                    } else {
                        false
                    }
                };
                if active {
                    me.flush(&chat);
                }
            }),
            delay,
        );
        let stale = {
            let mut st = self.state.lock().unwrap();
            if let Some(slot) = st.timers.get_mut(chat_id).filter(|s| s.id == my_id) {
                slot.cancel = Some(cancel);
                None
            } else {
                Some(cancel)
            }
        };
        if let Some(cancel) = stale {
            cancel();
        }
    }

    fn flush(self: &Arc<Self>, chat_id: &str) {
        let count = {
            let mut st = self.state.lock().unwrap();
            match st.due.get(chat_id) {
                Some(chat) if !chat.is_empty() => chat.len(),
                _ => {
                    st.due.remove(chat_id);
                    return;
                }
            }
        };
        if !(self.deps.settings)().enabled {
            log_info!("telegram", "Telegram chat {chat_id}: card reminders are off, {count} pending dropped");
            self.state.lock().unwrap().due.remove(chat_id);
            return;
        }
        let now = self.deps.clock.now();
        if let Some(quiet) = (self.deps.quiet_end)() {
            log_info!("telegram", "Telegram chat {chat_id}: {count} card reminder(s) held until quiet hours end");
            // Never sooner than a minute: a window that says it ends now must not spin the timer.
            self.arm(chat_id, quiet.max(now + 60_000));
            return;
        }
        let (ready, next_due) = {
            let mut st = self.state.lock().unwrap();
            let Some(chat) = st.due.get_mut(chat_id) else { return };
            let keys: Vec<String> = chat
                .iter()
                .filter(|(_, d)| d.due_at - now <= GATHER_MS.min(d.delay / 2))
                .map(|(k, _)| k.clone())
                .collect();
            let mut ready = Vec::with_capacity(keys.len());
            for k in keys {
                if let Some(d) = chat.remove(&k) {
                    ready.push(d);
                }
            }
            let next_due = chat.values().map(|d| d.due_at).min();
            if chat.is_empty() {
                st.due.remove(chat_id);
            }
            (ready, next_due)
        };
        let mut waiting: Vec<Due> = ready.into_iter().filter(|d| (d.req.still_waiting)()).collect();
        waiting.sort_by_key(|d| (d.due_at, d.seq));
        if !waiting.is_empty() {
            self.send(chat_id, waiting.into_iter().map(|d| d.req).collect());
        }
        if let Some(at) = next_due {
            self.arm(chat_id, at);
        }
    }

    fn send(&self, chat_id: &str, cards: Vec<ReminderRequest>) {
        // Remembered once sent, so a message the user writes under it without replying still names these cards.
        let about: Vec<(i64, Option<String>)> = cards.iter().map(|c| (c.message_id, c.title.clone())).collect();
        let chat_rec = chat_id.to_owned();
        let on_sent: Arc<dyn Fn(i64, bool) + Send + Sync> =
            Arc::new(move |message_id, _| super::recent_sent::record_reminder(&chat_rec, message_id, about.clone()));
        let desk = self.deps.desk_message.as_ref().and_then(|f| f(chat_id));
        if let Some(desk_id) = desk {
            let mut opts = SendTaskOptions::new(&format!("reminder for {} card(s)", cards.len()));
            opts.resend_once = false;
            opts.on_sent = Some(on_sent);
            self.deps.queue.enqueue(
                chat_id,
                send_message_task(
                    &self.deps.queue,
                    chat_id,
                    Message { html: desk_reminder_html(&cards), markup: None, fallback_html: None, reply_to: Some(desk_id) },
                    opts,
                ),
            );
            return;
        }
        let single = cards.len() == 1;
        let (html, reply_to, label) = if single {
            (REMINDER_HTML.to_owned(), Some(cards[0].message_id), format!("{} reminder", cards[0].label))
        } else {
            (reminder_list_html(&cards), None, format!("reminder for {} cards", cards.len()))
        };
        // A reminder that may have arrived is not sent again: a duplicate costs more than a lost nudge.
        let mut opts = SendTaskOptions::new(&label);
        opts.resend_once = false;
        opts.on_sent = Some(on_sent);
        self.deps.queue.enqueue(
            chat_id,
            send_message_task(&self.deps.queue, chat_id, Message { html, markup: None, fallback_html: None, reply_to }, opts),
        );
    }
}

/// The reminder under the pinned card desk: one line, naming the card when there is one.
pub fn desk_reminder_html(cards: &[ReminderRequest]) -> String {
    if cards.len() == 1 {
        format!("⏰ <b>Still waiting for you</b>: {} — it is on the pinned list.", reminder_title(&cards[0]))
    } else {
        format!("⏰ <b>Still waiting for you: {} cards</b> — they are on the pinned list.", cards.len())
    }
}

/// One message for several cards still waiting: a line each, linked into PPM where Telegram can open it.
pub fn reminder_list_html(cards: &[ReminderRequest]) -> String {
    let mut lines = vec![
        format!("⏰ <b>Still waiting for you: {} cards</b>", cards.len()),
        "Nobody has answered these yet:".to_owned(),
    ];
    for c in cards.iter().take(REMINDER_LIST_MAX) {
        lines.push(format!("• {}", reminder_line(c)));
    }
    if cards.len() > REMINDER_LIST_MAX {
        lines.push(format!("…and {} more in PPM", cards.len() - REMINDER_LIST_MAX));
    }
    lines.join("\n")
}

fn clean_line(s: &str) -> String {
    let collapsed = s.split(js_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    truncate_text(&redact_for_telegram(&collapsed), TITLE_MAX)
}

/// "project · title", escaped.
fn reminder_title(card: &ReminderRequest) -> String {
    let cleaned = clean_line(card.title.as_deref().unwrap_or(""));
    let title = if cleaned.is_empty() { "A card".to_owned() } else { cleaned };
    let project = card.project.as_deref().map(clean_line).unwrap_or_default();
    escape_html(&if project.is_empty() { title } else { format!("{project} · {title}") })
}

fn reminder_line(card: &ReminderRequest) -> String {
    let text = reminder_title(card);
    match card.url.as_deref() {
        Some(url) if is_public_https_url(url) => format!("<a href=\"{}\">{text}</a>", escape_html(url)),
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::{client::fake::*, send_queue::Options};
    use std::{
        sync::atomic::{AtomicBool, AtomicI64, Ordering},
        time::Duration,
    };

    struct SafeClock {
        inner: Arc<SafeClockInner>,
    }
    struct SafeClockInner {
        now: AtomicI64,
        timers: Mutex<Vec<(usize, i64, bool, Option<Box<dyn FnOnce() + Send>>)>>,
        next_id: Mutex<usize>,
    }
    impl SafeClock {
        fn new(start: i64) -> Arc<Self> {
            Arc::new(Self {
                inner: Arc::new(SafeClockInner {
                    now: AtomicI64::new(start),
                    timers: Mutex::default(),
                    next_id: Mutex::new(1),
                }),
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
    impl Clock for SafeClock {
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
                let mut list = inner.timers.lock().unwrap();
                for t in list.iter_mut() {
                    if t.0 == id {
                        t.2 = true;
                        t.3 = None;
                    }
                }
            })
        }
    }

    fn req(chat_id: &str, message_id: i64, waiting: Arc<AtomicBool>, project: Option<&str>, title: Option<&str>, url: Option<&str>) -> ReminderRequest {
        ReminderRequest {
            chat_id: chat_id.into(),
            message_id,
            still_waiting: Arc::new(move || waiting.load(Ordering::SeqCst)),
            label: "needs_decision card".into(),
            project: project.map(str::to_owned),
            title: title.map(str::to_owned),
            url: url.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn single_card_reminds_once_and_gathers_nearby_cards_into_a_list() {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(unthrottled(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let clock = SafeClock::new(1_000_000);
        let rem = CardReminders::new(CardRemindersDeps {
            queue: queue.clone(),
            clock: clock.clone(),
            quiet_end: Arc::new(|| None),
            delay_ms: Some(5 * 60_000),
            settings: Arc::new(CardReminderSettings::default),
            desk_message: None,
        });

        let w1 = Arc::new(AtomicBool::new(true));
        rem.schedule(req("7", 101, w1.clone(), Some("demo"), Some("Ship release?"), None));
        // Duplicate schedule for same chat+message is ignored.
        rem.schedule(req("7", 101, w1.clone(), Some("demo"), Some("Ship release?"), None));
        assert_eq!(rem.pending(), 1);

        clock.advance(5 * 60_000);
        queue.when_idle().await;
        let sent = fake.sent("sendMessage");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["text"], REMINDER_HTML);
        assert_eq!(sent[0]["reply_parameters"]["message_id"], 101);
        assert!(sent[0].get("disable_notification").is_none());

        // Two cards due within GATHER_MS (and <= delay/2 = 2.5 min) gather into one list; a third
        // sent 4 min later (due in 4 min > 2.5 min) waits for its own turn.
        let w2 = Arc::new(AtomicBool::new(true));
        let w3 = Arc::new(AtomicBool::new(true));
        let w4 = Arc::new(AtomicBool::new(true));
        rem.schedule(req("7", 201, w2, Some("api"), Some("Approve migration"), Some("https://ppm.example.com/a")));
        clock.advance(60_000);
        rem.schedule(req("7", 202, w3, Some("web"), Some("Deploy <prod>"), Some("http://localhost:8080/b")));
        clock.advance(3 * 60_000);
        rem.schedule(req("7", 203, w4, Some("ops"), Some("Late card"), None));
        clock.advance(60_000); // 5 min since 201: 201 due now, 202 due in 1 min (<= 2.5 min), 203 due in 4 min (> 2.5 min).
        queue.when_idle().await;

        let calls = fake.sent("sendMessage");
        assert_eq!(calls.len(), 2);
        let list = calls[1]["text"].as_str().unwrap();
        assert!(list.contains("Still waiting for you: 2 cards"));
        assert!(list.contains("<a href=\"https://ppm.example.com/a\">api · Approve migration</a>"));
        assert!(list.contains("• web · Deploy &lt;prod&gt;"));
        assert!(!list.contains("localhost:8080"));
        assert!(calls[1].get("reply_parameters").is_none());
        assert_eq!(rem.pending(), 1);

        clock.advance(4 * 60_000);
        queue.when_idle().await;
        let calls = fake.sent("sendMessage");
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2]["reply_parameters"]["message_id"], 203);
    }

    #[tokio::test]
    async fn quiet_hours_hold_desk_replies_and_disabled_setting_drops() {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(unthrottled(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let clock = SafeClock::new(10_000);
        let quiet: Arc<Mutex<Option<i64>>> = Arc::new(Mutex::new(Some(400_000)));
        let enabled = Arc::new(AtomicBool::new(true));
        let desk_id: Arc<Mutex<Option<i64>>> = Arc::new(Mutex::new(Some(555)));
        let (q_ref, e_ref, d_ref) = (quiet.clone(), enabled.clone(), desk_id.clone());
        let rem = CardReminders::new(CardRemindersDeps {
            queue: queue.clone(),
            clock: clock.clone(),
            quiet_end: Arc::new(move || *q_ref.lock().unwrap()),
            delay_ms: Some(60_000),
            settings: Arc::new(move || CardReminderSettings { enabled: e_ref.load(Ordering::SeqCst), minutes: 1 }),
            desk_message: Some(Arc::new(move |_| *d_ref.lock().unwrap())),
        });

        let w1 = Arc::new(AtomicBool::new(true));
        let w2 = Arc::new(AtomicBool::new(true));
        rem.schedule(req("7", 301, w1, Some("demo"), Some("First card"), None));
        rem.schedule(req("7", 302, w2.clone(), Some("demo"), Some("Answered card"), None));
        clock.advance(60_000);
        queue.when_idle().await;
        assert!(fake.sent("sendMessage").is_empty(), "held in quiet hours");

        // Second card answered during quiet hours; quiet hours end at 400_000.
        w2.store(false, Ordering::SeqCst);
        *quiet.lock().unwrap() = None;
        clock.advance(340_000);
        queue.when_idle().await;
        let calls = fake.sent("sendMessage");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["reply_parameters"]["message_id"], 555);
        assert!(calls[0]["text"].as_str().unwrap().contains("demo · First card — it is on the pinned list."));

        // Turning off drops pending reminder when due.
        let w3 = Arc::new(AtomicBool::new(true));
        rem.schedule(req("7", 303, w3, None, Some("Dropped"), None));
        enabled.store(false, Ordering::SeqCst);
        clock.advance(60_000);
        queue.when_idle().await;
        assert_eq!(fake.sent("sendMessage").len(), 1);
        assert_eq!(rem.pending(), 0);
    }

    #[test]
    fn list_caps_at_ten_and_counts_rest() {
        let w = Arc::new(AtomicBool::new(true));
        let cards: Vec<_> = (1..=12)
            .map(|i| req("7", i, w.clone(), None, Some(&format!("Card {i}")), None))
            .collect();
        let html = reminder_list_html(&cards);
        assert!(html.contains("Still waiting for you: 12 cards"));
        assert!(html.contains("• Card 10"));
        assert!(!html.contains("• Card 11"));
        assert!(html.contains("…and 2 more in PPM"));
    }

    #[tokio::test]
    async fn same_clock_cards_keep_insertion_order_and_cap_at_ten() {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(unthrottled(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let clock = SafeClock::new(1_000_000);
        let rem = CardReminders::new(CardRemindersDeps {
            queue: queue.clone(),
            clock: clock.clone(),
            quiet_end: Arc::new(|| None),
            delay_ms: Some(5 * 60_000),
            settings: Arc::new(CardReminderSettings::default),
            desk_message: None,
        });
        let waiting = Arc::new(AtomicBool::new(true));
        // Schedule 12 cards at the exact same millisecond (no clock advance between calls):
        // insertion order must be preserved and control which 10 titles appear in the capped list.
        for i in 1..=12 {
            rem.schedule(req("7", 1000 + i, waiting.clone(), Some("demo"), Some(&format!("Same-tick {i:02}")), None));
        }
        clock.advance(5 * 60_000);
        queue.when_idle().await;
        let calls = fake.sent("sendMessage");
        assert_eq!(calls.len(), 1);
        let expected_lines: Vec<String> = [
            "⏰ <b>Still waiting for you: 12 cards</b>".to_owned(),
            "Nobody has answered these yet:".to_owned(),
        ]
        .into_iter()
        .chain((1..=10).map(|i| format!("• demo · Same-tick {i:02}")))
        .chain(["…and 2 more in PPM".to_owned()])
        .collect();
        assert_eq!(calls[0]["text"], expected_lines.join("\n"));
    }
}
