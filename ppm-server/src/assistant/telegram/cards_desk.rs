//! The pinned card desk (`assistant-telegram-cards-desk.ts`, `-draw.ts`, `-reply.ts`, `-store.ts`,
//! `assistant-telegram-desk-held-replies.ts`): one message per Telegram chat that lists every card
//! still waiting on the user and shows one of them whole, with its own buttons, so cards stop
//! scrolling out of sight.
use super::{
    buttons::Codes,
    card_format::js_space,
    card_move::{
        move_card_to_bottom, MovableCard, MoveHooks, MoveResult, MovedHook, RetiredHook, CARD_DONE_TOAST, CARD_MOVED_TOAST,
        CARD_MOVE_FAILED_TOAST, CARD_MOVING_TOAST,
    },
    client::{strip_html, Client, SendOptions},
    inbound::Action,
    ports::BoxFut,
    redact::redact_for_telegram,
    send_queue::{button_url_invalid, outcome_of, send_message_task, Message, Outcome, SendQueue, SendTaskOptions, Task},
};
use crate::{
    assistant::digest::{Cancel, Clock},
    notifications::{self, escape_html, format::truncate_text},
    vault::scrubber::TurnSecretScrubber,
    Server,
};
use futures_util::future::{FutureExt, Shared};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
};

pub const CARD_DESK_ROW: &str = "assistant_telegram_card_desk";
pub const DESK_TICK_MS: i64 = 5 * 60_000;
const DESK_REMINT_MS: i64 = 12 * 60 * 60_000;
const PRESS_SEEN_MS: i64 = 15_000;
const SNAPSHOTS_PER_DESK: usize = 40;
const DESKS_REMEMBERED: usize = 200;
const SNAPSHOT_MAX_AGE_MS: i64 = 24 * 60 * 60_000;
/// How long a press waits for its move before the popup says it is on its way (a rate limit). Short: the chat's next
/// messages are handled only after the press.
const MOVE_TOAST_WAIT_MS: i64 = 3_000;
/// A second press of the same card this soon after a move is the same tap twice: it moves nothing.
const MOVE_LOCK_AFTER_MS: i64 = 10_000;
/// Old card messages remembered after a move, per process (oldest dropped first).
const MOVES_REMEMBERED: usize = 1000;
pub const DESK_REPLY_LOOKBACK_MS: i64 = 3 * 60_000;

pub const DESK_LIST_MAX: usize = 10;
pub const DESK_TABS_MAX: usize = 8;
pub const DESK_VISIBLE_MAX: usize = 4096;
const TITLE_MAX: usize = 60;
const PROJECT_MAX: usize = 24;

pub const EMPTY_DESK_HTML: &str = "✅ <b>Nothing is waiting for you.</b>\n<i>Cards that need you are listed here as they come.</i>";
pub const MOVED_DESK_HTML: &str = "🔔 <i>This list moved down ↓</i>";
pub const OFF_DESK_HTML: &str = "🔔 <i>The pinned card list is off. Turn it on in PPM: Settings → PPM Assistant → Telegram.</i>";
pub const TOO_LONG_ON_DESK: &str = "This card is too long to show here — answer it on its own message.";
pub const UNSHOWABLE_ON_DESK: &str = "This card cannot be shown here — answer it on its own message.";

pub const WHICH_CARD_HEAD: &str = "❓ <b>Which card is this an answer to?</b>";
pub const WHICH_CARD_WHY: &str = "PPM could not tell for sure which card you were answering, so it kept your words. Pick the card and they go there.";
pub const TO_ASSISTANT_LABEL: &str = "💬 Send to the Assistant instead";
pub const DONT_SEND_LABEL: &str = "✖ Don't send";
const HELD_PER_CHAT: usize = 20;
const OPTIONS_MAX: usize = 8;
const LABEL_MAX: usize = 60;
const WORDS_MAX: usize = 160;

/// A button of the pinned card desk (`DeskPress`).
#[derive(Clone, Debug, PartialEq)]
pub struct DeskPress {
    /// `show`, `prev`, `next`, `jump`, `assign`, `to_assistant`, or `discard`.
    pub op: String,
    pub key: Option<String>,
    pub held: Option<String>,
}

/// How the desk paces its own edits; tests set every value to 0.
#[derive(Clone, Copy, Debug)]
pub struct DeskTiming {
    pub debounce_ms: i64,
    pub max_wait_ms: i64,
    pub remove_delay_ms: i64,
    pub min_gap_ms: i64,
}

pub const DESK_TIMING: DeskTiming = DeskTiming {
    debounce_ms: 3_000,
    max_wait_ms: 5_000,
    remove_delay_ms: 300,
    min_gap_ms: 1_000,
};

// ---- store ----------------------------------------------------------------------------------------------------------

pub fn card_desk_enabled(s: &Server) -> bool {
    crate::storage::open_known(&s.home, Some(s.db_id))
        .ok()
        .and_then(|db| notifications::read(&db, "clawbot"))
        .is_some_and(|v| v["card_desk"] == true)
}

pub trait DeskStore: Send + Sync {
    fn get(&self, chat_id: &str) -> Option<i64>;
    fn set(&self, chat_id: &str, message_id: Option<i64>);
    fn chats(&self) -> Vec<String>;
}

#[derive(Default)]
pub struct MemoryDeskStore(Mutex<HashMap<String, i64>>);

impl DeskStore for MemoryDeskStore {
    fn get(&self, chat_id: &str) -> Option<i64> {
        self.0.lock().unwrap().get(chat_id).copied()
    }
    fn set(&self, chat_id: &str, message_id: Option<i64>) {
        let mut map = self.0.lock().unwrap();
        match message_id {
            Some(id) => {
                map.insert(chat_id.to_owned(), id);
            }
            None => {
                map.remove(chat_id);
            }
        }
    }
    fn chats(&self) -> Vec<String> {
        self.0.lock().unwrap().keys().cloned().collect()
    }
}

pub struct ConfigDeskStore {
    s: Server,
    bot_id: String,
}

impl ConfigDeskStore {
    pub fn new(s: Server, bot_id: String) -> Self {
        Self { s, bot_id }
    }
    fn read_row(&self) -> HashMap<String, i64> {
        let mut chats = HashMap::new();
        let Ok(db) = crate::storage::open_known(&self.s.home, Some(self.s.db_id)) else {
            return chats;
        };
        let Some(parsed) = notifications::read(&db, CARD_DESK_ROW) else {
            return chats;
        };
        let bot_ok = parsed.get("botId").and_then(Value::as_str).is_none_or(|b| b == self.bot_id);
        if !bot_ok {
            return chats;
        }
        if let Some(obj) = parsed.get("chats").and_then(Value::as_object) {
            for (chat_id, id) in obj {
                let valid_chat = chat_id
                    .strip_prefix('-')
                    .unwrap_or(chat_id)
                    .bytes()
                    .all(|b| b.is_ascii_digit())
                    && !chat_id.is_empty()
                    && chat_id != "-";
                if let Some(n) = id.as_i64().filter(|n| *n > 0) {
                    if valid_chat {
                        chats.insert(chat_id.clone(), n);
                    }
                }
            }
        }
        chats
    }
}

impl DeskStore for ConfigDeskStore {
    fn get(&self, chat_id: &str) -> Option<i64> {
        self.read_row().get(chat_id).copied()
    }
    fn set(&self, chat_id: &str, message_id: Option<i64>) {
        let mut chats = self.read_row();
        if chats.get(chat_id).copied() == message_id {
            return;
        }
        match message_id {
            Some(id) => {
                chats.insert(chat_id.to_owned(), id);
            }
            None => {
                chats.remove(chat_id);
            }
        }
        let Ok(db) = crate::storage::open_known(&self.s.home, Some(self.s.db_id)) else {
            return;
        };
        let row = json!({ "botId": self.bot_id, "chats": chats });
        if let Err(e) = notifications::write(&db, CARD_DESK_ROW, &row) {
            log_warn!("telegram", "Could not save {CARD_DESK_ROW}: {e}");
        }
    }
    fn chats(&self) -> Vec<String> {
        self.read_row().into_keys().collect()
    }
}

// ---- draw -----------------------------------------------------------------------------------------------------------

#[derive(Clone)]
pub struct DeskEntry {
    pub key: String,
    pub icon: String,
    pub project: Option<String>,
    pub title: String,
    pub since: i64,
    pub urgent: bool,
    /// The card's own message in this chat; None when it has none yet. "Bring the card down here" sends the card again
    /// at the bottom of the chat and then sets this to the new message.
    pub message_id: Option<i64>,
    /// The card was sent again as `new` (moved to the bottom): the source names `new` wherever it named `old` (its
    /// record, its refs, its reminder). Called before the old message is deleted.
    pub moved: Option<MovedHook>,
    /// The old message after a move: deleted (true), or left saying the card moved down (false).
    pub retired: Option<RetiredHook>,
    pub still_waiting: Arc<dyn Fn() -> bool + Send + Sync>,
    pub view: Arc<dyn Fn() -> Option<(String, Vec<Value>)> + Send + Sync>,
    pub groups: Vec<String>,
    pub answers: Vec<String>,
}

/// The same card put on the desk (not a later put under the same key): entries are cloned, their closures shared.
fn same_entry(a: &DeskEntry, b: &DeskEntry) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(&a.still_waiting), Arc::as_ptr(&b.still_waiting))
}

pub fn sort_entries(entries: &[DeskEntry]) -> Vec<DeskEntry> {
    let mut out = entries.to_vec();
    out.sort_by(|a, b| {
        b.urgent
            .cmp(&a.urgent)
            .then_with(|| a.since.cmp(&b.since))
            .then_with(|| a.key.cmp(&b.key))
    });
    out
}

pub fn age_text(ms: i64) -> String {
    let m = (ms.max(0)) / 60_000;
    if m < 1 {
        return "now".into();
    }
    if m < 60 {
        return format!("{m}m");
    }
    let h = m / 60;
    if h < 48 {
        format!("{h}h")
    } else {
        format!("{}d", h / 24)
    }
}

fn clean(s: &str, max: usize, scrubber: Option<&TurnSecretScrubber>) -> String {
    let flat = s.split(js_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    let scrubbed = match scrubber {
        Some(sc) if sc.any() => sc.scrub(&flat, None),
        _ => flat,
    };
    escape_html(&truncate_text(&redact_for_telegram(&scrubbed), max))
}

pub fn entry_line(e: &DeskEntry, n: usize, current: bool, now: i64, scrubber: Option<&TurnSecretScrubber>) -> String {
    let project = match e.project.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!("<b>{}</b> · ", clean(p, PROJECT_MAX, scrubber)),
        None => String::new(),
    };
    let title = clean(&e.title, TITLE_MAX, scrubber);
    let title = if title.is_empty() { "A card".to_owned() } else { title };
    let num = if current { format!("▸ <b>{n}.</b>") } else { format!("{n}.") };
    format!("{num} {} {project}{title} <i>{}</i>", e.icon, age_text(now - e.since))
}

fn visible_len(html: &str) -> usize {
    strip_html(html).encode_utf16().count()
}

pub struct DrawnDesk {
    pub html: String,
    pub rows: Vec<Value>,
    pub current: Option<DeskEntry>,
}

pub fn draw_desk(
    entries: &[DeskEntry],
    current_key: Option<&str>,
    fallback_index: usize,
    now: i64,
    scrubber: Option<&TurnSecretScrubber>,
    mut key_fn: impl FnMut(&str, DeskPress) -> Value,
) -> DrawnDesk {
    if entries.is_empty() {
        return DrawnDesk {
            html: EMPTY_DESK_HTML.into(),
            rows: vec![],
            current: None,
        };
    }
    let index = current_key
        .and_then(|k| entries.iter().position(|e| e.key == k))
        .unwrap_or_else(|| fallback_index.min(entries.len() - 1));
    let current = &entries[index];
    let card = (current.view)();
    let total = entries.len();

    let mut lines: Vec<String> = entries
        .iter()
        .take(DESK_LIST_MAX)
        .enumerate()
        .map(|(i, e)| entry_line(e, i + 1, i == index, now, scrubber))
        .collect();
    if total > DESK_LIST_MAX {
        lines.push(format!("<i>…and {} more</i>", total - DESK_LIST_MAX));
    }
    if index >= DESK_LIST_MAX {
        lines.push(entry_line(current, index + 1, true, now, scrubber));
    }
    let mut full_parts = vec![format!("🔔 <b>Waiting for you ({total})</b>")];
    full_parts.extend(lines);
    let full_head = full_parts.join("\n");
    let compact = format!("🔔 <b>Waiting for you · {} of {total}</b>", index + 1);
    let rule = "\n───\n";

    let nav = nav_rows(entries, index, &mut key_fn);
    let jump = jump_row(current, &mut key_fn);

    let Some((card_html, card_rows)) = card else {
        let head = if visible_len(&full_head) + 80 > DESK_VISIBLE_MAX { &compact } else { &full_head };
        let html = format!("{head}{rule}{}", escape_html(UNSHOWABLE_ON_DESK));
        let mut rows = nav;
        rows.extend(jump);
        return DrawnDesk {
            html,
            rows,
            current: Some(current.clone()),
        };
    };

    let mut html = format!("{full_head}{rule}{card_html}");
    let mut answer_rows = card_rows;
    if visible_len(&html) > DESK_VISIBLE_MAX {
        html = format!("{compact}{rule}{card_html}");
    }
    if visible_len(&html) > DESK_VISIBLE_MAX {
        html = format!("{compact}{rule}{}", escape_html(TOO_LONG_ON_DESK));
        answer_rows = vec![];
    }
    let mut rows = answer_rows;
    rows.extend(nav);
    rows.extend(jump);
    DrawnDesk {
        html,
        rows,
        current: Some(current.clone()),
    }
}

fn nav_rows(entries: &[DeskEntry], index: usize, key_fn: &mut impl FnMut(&str, DeskPress) -> Value) -> Vec<Value> {
    let total = entries.len();
    if total < 2 {
        return vec![];
    }
    if total <= DESK_TABS_MAX {
        let tabs: Vec<Value> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let label = if i == index { format!("• {} •", i + 1) } else { format!("{}", i + 1) };
                key_fn(&label, DeskPress { op: "show".into(), key: Some(e.key.clone()), held: None })
            })
            .collect();
        if total <= 4 {
            vec![Value::Array(tabs)]
        } else {
            let split = total.div_ceil(2);
            vec![Value::Array(tabs[..split].to_vec()), Value::Array(tabs[split..].to_vec())]
        }
    } else {
        vec![Value::Array(vec![
            key_fn("‹", DeskPress { op: "prev".into(), key: None, held: None }),
            key_fn(
                &format!("{} / {total}", index + 1),
                DeskPress { op: "show".into(), key: Some(entries[index].key.clone()), held: None },
            ),
            key_fn("›", DeskPress { op: "next".into(), key: None, held: None }),
        ])]
    }
}

/// "Bring the card down here" moves the card to the bottom of the chat (`card_move.rs`).
fn jump_row(current: &DeskEntry, key_fn: &mut impl FnMut(&str, DeskPress) -> Value) -> Vec<Value> {
    match current.message_id {
        Some(_) => vec![Value::Array(vec![key_fn(
            "⬇️ Bring the card down here",
            DeskPress { op: "jump".into(), key: Some(current.key.clone()), held: None },
        )])],
        None => vec![],
    }
}

// ---- reply matching -------------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct DeskSnapshot {
    pub message_id: i64,
    pub from: i64,
    pub shown: Option<String>,
    pub by_press: bool,
    pub lines: Vec<(String, String)>,
    pub shown_text: String,
}

#[derive(Clone, Debug)]
pub struct DeskReplyInput {
    pub sent_at: i64,
    pub text: String,
    pub quote: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeskReplyDecision {
    To { key: String, why: &'static str },
    Ask { ask: Vec<String>, ended: Vec<String> },
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeskReplyRoute {
    To { to: i64, key: String, why: &'static str },
    Ask { ask: Vec<(String, String)>, ended: Vec<String> },
}

fn norm(s: &str) -> String {
    s.split(js_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ").to_lowercase()
}

fn unique(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

pub fn seen_versions(history: &[DeskSnapshot], sent_at: i64) -> Vec<DeskSnapshot> {
    let until = (sent_at / 1000) * 1000 + 999;
    let mut upto: Vec<DeskSnapshot> = history.iter().filter(|s| s.from <= until).cloned().collect();
    upto.sort_by_key(|s| s.from);
    let start = sent_at - DESK_REPLY_LOOKBACK_MS;
    let mut seen: Vec<DeskSnapshot> = upto
        .iter()
        .enumerate()
        .filter(|(i, _)| upto.get(i + 1).map_or(i64::MAX, |n| n.from) > start)
        .map(|(_, s)| s.clone())
        .collect();
    if let Some(pressed) = seen.iter().rposition(|s| s.by_press) {
        if pressed > 0 {
            seen = seen.split_off(pressed);
        }
    }
    seen
}

pub fn resolve_desk_reply(history: &[DeskSnapshot], waiting: &[(String, Vec<String>)], input: &DeskReplyInput) -> DeskReplyDecision {
    let seen = seen_versions(history, input.sent_at);
    let waiting_keys: HashSet<&str> = waiting.iter().map(|(k, _)| k.as_str()).collect();
    let shown_keys = unique(seen.iter().filter_map(|s| s.shown.clone()));
    let listed_keys = unique(seen.iter().flat_map(|s| s.lines.iter().map(|(k, _)| k.clone())));
    let seen_keys = unique(shown_keys.iter().cloned().chain(listed_keys.iter().cloned()));

    let quote = input.quote.as_deref().map(norm).unwrap_or_default();
    if !quote.is_empty() {
        let quoted = unique(seen.iter().flat_map(|s| {
            let from_lines: Vec<String> = s
                .lines
                .iter()
                .filter(|(_, text)| norm(text).contains(&quote))
                .map(|(k, _)| k.clone())
                .collect();
            if !from_lines.is_empty() {
                from_lines
            } else if let Some(shown) = s.shown.as_ref().filter(|_| norm(&s.shown_text).contains(&quote)) {
                vec![shown.clone()]
            } else {
                vec![]
            }
        }));
        if quoted.len() == 1 && waiting_keys.contains(quoted[0].as_str()) {
            return DeskReplyDecision::To { key: quoted[0].clone(), why: "quote" };
        }
    }
    if shown_keys.len() == 1
        && seen.iter().all(|s| s.shown.as_deref() == Some(shown_keys[0].as_str()))
        && waiting_keys.contains(shown_keys[0].as_str())
    {
        return DeskReplyDecision::To { key: shown_keys[0].clone(), why: "one card shown" };
    }
    if waiting_keys.len() == 1 && shown_keys.iter().all(|k| waiting_keys.contains(k.as_str())) {
        let only = waiting[0].0.clone();
        if seen_keys.contains(&only) {
            return DeskReplyDecision::To { key: only, why: "one card left" };
        }
    }
    let words = norm(&input.text);
    if !words.is_empty() {
        let matching: Vec<&String> = waiting
            .iter()
            .filter(|(k, answers)| seen_keys.contains(k) && answers.iter().any(|a| norm(a) == words))
            .map(|(k, _)| k)
            .collect();
        if matching.len() == 1 {
            return DeskReplyDecision::To { key: matching[0].clone(), why: "one card's choice" };
        }
    }
    let order = unique(
        shown_keys
            .iter()
            .cloned()
            .chain(listed_keys.into_iter())
            .chain(waiting.iter().map(|(k, _)| k.clone())),
    )
    .into_iter()
    .filter(|k| waiting_keys.contains(k.as_str()))
    .collect();
    let ended = shown_keys.into_iter().filter(|k| !waiting_keys.contains(k.as_str())).collect();
    DeskReplyDecision::Ask { ask: order, ended }
}

// ---- held replies ---------------------------------------------------------------------------------------------------

struct Held {
    chat_id: String,
    message: Value,
    update_id: i64,
    options: Vec<(String, String)>,
    question_id: Option<i64>,
    group: String,
}

pub struct DeskHeldReplies {
    codes: Arc<Codes<Action>>,
    queue: SendQueue,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    card_message: Arc<dyn Fn(&str, &str) -> Option<i64> + Send + Sync>,
    held: Arc<Mutex<Vec<(String, Held)>>>,
}

pub struct TakenReply {
    pub toast: String,
    pub message: Option<Value>,
    pub update_id: Option<i64>,
}

fn words_of(m: &Value) -> String {
    let text = m["text"]
        .as_str()
        .or(m["caption"].as_str())
        .unwrap_or("")
        .split(js_space)
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if !text.is_empty() {
        return text;
    }
    if m["voice"].is_object() || m["audio"].is_object() {
        return "a voice message".into();
    }
    if m["photo"].as_array().is_some_and(|a| !a.is_empty()) {
        return "a photo".into();
    }
    "your message".into()
}

impl DeskHeldReplies {
    pub fn new(
        codes: Arc<Codes<Action>>,
        queue: SendQueue,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        card_message: Arc<dyn Fn(&str, &str) -> Option<i64> + Send + Sync>,
    ) -> Self {
        Self { codes, queue, now, card_message, held: Arc::default() }
    }

    pub fn ask(&self, chat_id: &str, message: Value, update_id: i64, options: Vec<(String, String)>, ended: Vec<String>) {
        let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
        let group = format!("held:{chat_id}:{id}");
        let shown: Vec<(String, String)> = options
            .into_iter()
            .take(OPTIONS_MAX)
            .map(|(k, l)| (k, truncate_text(&redact_for_telegram(&l), LABEL_MAX)))
            .collect();
        {
            let mut all = self.held.lock().unwrap();
            let mine: Vec<String> = all.iter().filter(|(_, h)| h.chat_id == chat_id).map(|(k, _)| k.clone()).collect();
            if mine.len() >= HELD_PER_CHAT {
                if let Some(oldest) = mine.first() {
                    if let Some(pos) = all.iter().position(|(k, _)| k == oldest) {
                        let (_, removed) = all.remove(pos);
                        self.codes.drop_group(&removed.group);
                    }
                }
            }
            all.push((
                id.clone(),
                Held {
                    chat_id: chat_id.to_owned(),
                    message: message.clone(),
                    update_id,
                    options: shown.clone(),
                    question_id: None,
                    group: group.clone(),
                },
            ));
        }
        let mint = |text: &str, op: &str, key: Option<String>| {
            json!({
                "text": text,
                "callback_data": self.codes.mint(chat_id, &group, Action::Desk(DeskPress {
                    op: op.into(),
                    key,
                    held: Some(id.clone()),
                }))
            })
        };
        let mut rows: Vec<Value> = shown
            .iter()
            .enumerate()
            .map(|(i, (k, label))| json!([mint(&format!("{}. {label}", i + 1), "assign", Some(k.clone()))]))
            .collect();
        rows.push(json!([mint(TO_ASSISTANT_LABEL, "to_assistant", None)]));
        rows.push(json!([mint(DONT_SEND_LABEL, "discard", None)]));

        let mut lines = vec![
            WHICH_CARD_HEAD.to_owned(),
            WHICH_CARD_WHY.to_owned(),
            format!("<i>“{}”</i>", escape_html(&truncate_text(&redact_for_telegram(&words_of(&message)), WORDS_MAX))),
        ];
        if !ended.is_empty() {
            let joined = ended
                .iter()
                .map(|e| truncate_text(&redact_for_telegram(e), LABEL_MAX))
                .collect::<Vec<_>>()
                .join("; ");
            lines.push(format!("<i>Answered meanwhile: {}</i>", escape_html(&joined)));
        }
        if shown.is_empty() {
            lines.push("<i>No card is waiting any more.</i>".into());
        }
        let mut opts = SendTaskOptions::new("which card");
        let (held_sent, id_sent) = (self.held.clone(), id.clone());
        opts.on_sent = Some(Arc::new(move |msg_id, _| {
            if let Some((_, h)) = held_sent.lock().unwrap().iter_mut().find(|(k, _)| k == &id_sent) {
                h.question_id = Some(msg_id);
            }
        }));
        let (held_drop, codes_drop, id_drop) = (self.held.clone(), self.codes.clone(), id);
        opts.on_dropped = Some(Arc::new(move |_| {
            let mut all = held_drop.lock().unwrap();
            if let Some(pos) = all.iter().position(|(k, _)| k == &id_drop) {
                let (_, removed) = all.remove(pos);
                codes_drop.drop_group(&removed.group);
            }
        }));
        self.queue.enqueue(
            chat_id,
            send_message_task(
                &self.queue,
                chat_id,
                Message {
                    html: lines.join("\n"),
                    markup: Some(json!({"inline_keyboard": rows})),
                    fallback_html: None,
                    reply_to: message["message_id"].as_i64(),
                },
                opts,
            ),
        );
    }

    pub fn take(&self, chat_id: &str, press: &DeskPress, group: &str) -> TakenReply {
        let id = press.held.as_deref().unwrap_or("");
        let (found_chat, found_group, options) = {
            let all = self.held.lock().unwrap();
            let Some((_, h)) = all.iter().find(|(k, _)| k == id) else {
                return TakenReply { toast: "This button is no longer valid.".into(), message: None, update_id: None };
            };
            (h.chat_id.clone(), h.group.clone(), h.options.clone())
        };
        if found_chat != chat_id || found_group != group {
            return TakenReply { toast: "This button is no longer valid.".into(), message: None, update_id: None };
        }
        if press.op == "discard" {
            self.close(id, "<i>Not sent.</i>");
            return TakenReply { toast: "Not sent.".into(), message: None, update_id: None };
        }
        if press.op == "to_assistant" {
            let Some(h) = self.close(id, "↪ <i>Sent to the Assistant.</i>") else {
                return TakenReply { toast: "This button is no longer valid.".into(), message: None, update_id: None };
            };
            let msg = self.resend(&h, None);
            return TakenReply { toast: "Sent to the Assistant.".into(), message: Some(msg), update_id: Some(h.update_id) };
        }
        let option = options.iter().find(|(k, _)| Some(k.as_str()) == press.key.as_deref());
        let target = option.and_then(|(k, _)| (self.card_message)(chat_id, k));
        let (Some((_, label)), Some(target_id)) = (option, target) else {
            return TakenReply { toast: "That card is no longer waiting — pick another.".into(), message: None, update_id: None };
        };
        let Some(h) = self.close(id, &format!("↪ <i>Sent as an answer to: {}</i>", escape_html(label))) else {
            return TakenReply { toast: "This button is no longer valid.".into(), message: None, update_id: None };
        };
        let msg = self.resend(&h, Some(target_id));
        TakenReply { toast: "Sent.".into(), message: Some(msg), update_id: Some(h.update_id) }
    }

    pub fn forget_chat(&self, chat_id: &str) {
        let mut all = self.held.lock().unwrap();
        let mut kept = Vec::with_capacity(all.len());
        for (k, h) in all.drain(..) {
            if h.chat_id == chat_id {
                self.codes.drop_group(&h.group);
            } else {
                kept.push((k, h));
            }
        }
        *all = kept;
    }

    fn resend(&self, h: &Held, target: Option<i64>) -> Value {
        let mut msg = h.message.clone();
        if let Some(obj) = msg.as_object_mut() {
            obj.remove("quote");
            obj.insert("date".into(), json!((self.now)() / 1000));
            match target {
                Some(id) => {
                    if let Some(rep) = obj.get_mut("reply_to_message").and_then(Value::as_object_mut) {
                        rep.insert("message_id".into(), json!(id));
                    } else {
                        obj.insert("reply_to_message".into(), json!({"message_id": id}));
                    }
                }
                None => {
                    obj.remove("reply_to_message");
                }
            }
        }
        msg
    }

    fn close(&self, id: &str, line: &str) -> Option<Held> {
        let removed = {
            let mut all = self.held.lock().unwrap();
            let pos = all.iter().position(|(k, _)| k == id)?;
            all.remove(pos).1
        };
        self.codes.drop_group(&removed.group);
        if let Some(message_id) = removed.question_id {
            let html = format!(
                "{WHICH_CARD_HEAD}\n<i>“{}”</i>\n{line}",
                escape_html(&truncate_text(&redact_for_telegram(&words_of(&removed.message)), WORDS_MAX))
            );
            let chat = removed.chat_id.clone();
            let attempts = Arc::new(Mutex::new(0u32));
            self.queue.enqueue(
                &removed.chat_id,
                Task {
                    key: None,
                    final_: true,
                    label: "which card answered".into(),
                    run: Arc::new(move |client: Arc<Client>| {
                        let (chat, html, attempts) = (chat.clone(), html.clone(), attempts.clone());
                        Box::pin(async move {
                            let n = {
                                let mut a = attempts.lock().unwrap();
                                *a += 1;
                                *a
                            };
                            match client.edit_message_text(&chat, message_id, &html, None, true).await {
                                Ok(Some(())) => Outcome::Done,
                                Ok(None) => Outcome::Retry { after: std::time::Duration::from_secs(1), why: "edit spacing".into() },
                                Err(f) => outcome_of(&Err(f), n),
                            }
                        })
                    }),
                    on_dropped: None,
                },
            );
        }
        Some(removed)
    }
}

// ---- desk manager ---------------------------------------------------------------------------------------------------

pub struct CardsDeskDeps {
    pub queue: SendQueue,
    pub codes: Arc<Codes<Action>>,
    pub store: Arc<dyn DeskStore>,
    pub enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    pub clock: Arc<dyn Clock>,
    pub restore: Option<Arc<dyn Fn(String) -> BoxFut<()> + Send + Sync>>,
    pub timing: DeskTiming,
    pub scrubber: Option<TurnSecretScrubber>,
}

struct ChatDesk {
    id: u64,
    current: Option<String>,
    shown: Option<String>,
    press_pending: i64,
    drawn_at: i64,
    index: usize,
    group: Option<String>,
    seq: u64,
    drawn: Option<String>,
    pending_since: i64,
    timer: Option<Cancel>,
    due_at: i64,
    removal: bool,
}

#[derive(Default)]
struct State {
    entries: HashMap<String, HashMap<String, DeskEntry>>,
    desks: HashMap<String, ChatDesk>,
    next_desk_id: u64,
    tick: Option<Cancel>,
    stopped: bool,
    history: Vec<(String, Vec<DeskSnapshot>)>,
    restored: HashSet<String>,
    known: Vec<String>,
    /// Moves under way, by `chat:card key`: a second press waits for the first instead of moving again.
    moving: HashMap<String, (u64, Shared<BoxFut<MoveResult>>)>,
    move_seq: u64,
    /// Where a card's old message went, `chat:old` → new: a reply to the old message (sent while the card moved, or to
    /// an old one Telegram would not delete) is a reply to the card.
    moved_to: HashMap<String, i64>,
    moved_order: VecDeque<String>,
}

impl State {
    fn desk_mut(&mut self, chat_id: &str) -> &mut ChatDesk {
        if !self.desks.contains_key(chat_id) {
            self.next_desk_id += 1;
            let id = self.next_desk_id;
            self.desks.insert(
                chat_id.to_owned(),
                ChatDesk {
                    id,
                    current: None,
                    shown: None,
                    press_pending: 0,
                    drawn_at: 0,
                    index: 0,
                    group: None,
                    seq: 0,
                    drawn: None,
                    pending_since: 0,
                    timer: None,
                    due_at: 0,
                    removal: false,
                },
            );
        }
        self.desks.get_mut(chat_id).unwrap()
    }

    fn remember(&mut self, chat_id: &str, snap: DeskSnapshot) {
        let key = format!("{chat_id}:{}", snap.message_id);
        let mut kept = if let Some(pos) = self.history.iter().position(|(k, _)| k == &key) {
            self.history.remove(pos).1
        } else {
            Vec::new()
        };
        kept.retain(|s| snap.from - s.from <= SNAPSHOT_MAX_AGE_MS);
        kept.push(snap);
        if kept.len() > SNAPSHOTS_PER_DESK {
            let cut = kept.len() - SNAPSHOTS_PER_DESK;
            kept.drain(..cut);
        }
        self.history.push((key, kept));
        while self.history.len() > DESKS_REMEMBERED {
            self.history.remove(0);
        }
    }

    fn history_for(&self, chat_id: &str, message_id: i64) -> Option<Vec<DeskSnapshot>> {
        let key = format!("{chat_id}:{message_id}");
        self.history.iter().find(|(k, _)| k == &key).map(|(_, v)| v.clone())
    }
}

pub struct CardsDesk {
    deps: CardsDeskDeps,
    state: Mutex<State>,
}

fn edit_not_found(desc: &str) -> bool {
    desc.to_ascii_lowercase().contains("message to edit not found")
}

fn edit_refused(desc: &str) -> bool {
    desc.to_ascii_lowercase().contains("message can't be edited")
}

fn without_links(rows: &[Value]) -> Value {
    let cleaned: Vec<Value> = rows
        .iter()
        .filter_map(|r| {
            let filtered: Vec<Value> = r
                .as_array()?
                .iter()
                .filter(|b| b.get("url").is_none_or(Value::is_null))
                .cloned()
                .collect();
            (!filtered.is_empty()).then_some(Value::Array(filtered))
        })
        .collect();
    json!({"inline_keyboard": cleaned})
}

impl CardsDesk {
    pub fn new(deps: CardsDeskDeps) -> Arc<Self> {
        Arc::new(Self { deps, state: Mutex::default() })
    }

    fn enabled(&self) -> bool {
        (self.deps.enabled)()
    }

    pub async fn start(self: &Arc<Self>, chats: Vec<String>) {
        self.state.lock().unwrap().known = chats.clone();
        self.restore_all().await;
        if self.state.lock().unwrap().stopped {
            return;
        }
        let mut all: HashSet<String> = self.deps.store.chats().into_iter().collect();
        all.extend(chats);
        for chat_id in all {
            self.changed(&chat_id, true, false);
        }
        self.arm_tick();
    }

    async fn restore_all(self: &Arc<Self>) {
        if !self.enabled() {
            return;
        }
        let Some(restore) = self.deps.restore.clone() else {
            return;
        };
        let to_restore: Vec<String> = {
            let mut st = self.state.lock().unwrap();
            let mut set: Vec<String> = self.deps.store.chats();
            for c in &st.known {
                if !set.contains(c) {
                    set.push(c.clone());
                }
            }
            set.into_iter().filter(|c| st.restored.insert(c.clone())).collect()
        };
        for chat_id in to_restore {
            restore(chat_id).await;
            if self.state.lock().unwrap().stopped {
                return;
            }
        }
    }

    pub fn stop(&self) {
        let mut st = self.state.lock().unwrap();
        st.stopped = true;
        if let Some(cancel) = st.tick.take() {
            cancel();
        }
        for d in st.desks.values_mut() {
            if let Some(cancel) = d.timer.take() {
                cancel();
            }
        }
    }

    pub fn put(self: &Arc<Self>, chat_id: &str, entry: DeskEntry) {
        {
            let mut st = self.state.lock().unwrap();
            st.entries.entry(chat_id.to_owned()).or_default().insert(entry.key.clone(), entry);
        }
        self.changed(chat_id, false, false);
    }

    pub fn remove(self: &Arc<Self>, chat_id: &str, key: &str) {
        let removed = {
            let mut st = self.state.lock().unwrap();
            st.entries.get_mut(chat_id).and_then(|m| m.remove(key)).is_some()
        };
        if removed {
            self.changed(chat_id, false, true);
        }
    }

    pub fn remove_everywhere(self: &Arc<Self>, key: &str) {
        let chats: Vec<String> = self.state.lock().unwrap().entries.keys().cloned().collect();
        for chat_id in chats {
            self.remove(&chat_id, key);
        }
    }

    pub fn has(&self, chat_id: &str, key: &str) -> bool {
        self.state.lock().unwrap().entries.get(chat_id).is_some_and(|m| m.contains_key(key))
    }

    pub fn message_of(&self, chat_id: &str) -> Option<i64> {
        self.enabled().then(|| self.deps.store.get(chat_id)).flatten()
    }

    pub fn reply_for(&self, chat_id: &str, message_id: i64, input: &DeskReplyInput) -> Option<DeskReplyRoute> {
        let history = self.state.lock().unwrap().history_for(chat_id, message_id);
        if history.is_none() && self.message_of(chat_id) != Some(message_id) {
            return None;
        }
        let history = history.unwrap_or_default();
        let waiting = self.waiting(chat_id);
        let wait_input: Vec<(String, Vec<String>)> = waiting.iter().map(|e| (e.key.clone(), e.answers.clone())).collect();
        let decision = resolve_desk_reply(&history, &wait_input, input);
        if let DeskReplyDecision::To { ref key, why } = decision {
            if let Some(target) = self.card_message(chat_id, key) {
                return Some(DeskReplyRoute::To { to: target, key: key.clone(), why });
            }
        }
        let (ask_keys, ended_keys) = match decision {
            DeskReplyDecision::Ask { ask, ended } => (ask, ended),
            DeskReplyDecision::To { .. } => (waiting.iter().map(|e| e.key.clone()).collect(), vec![]),
        };
        let mut lines: HashMap<String, String> = HashMap::new();
        for s in &history {
            for (k, t) in &s.lines {
                lines.insert(k.clone(), t.clone());
            }
        }
        let ask = ask_keys
            .into_iter()
            .map(|k| {
                let label = self.label(chat_id, &k).or_else(|| lines.get(&k).cloned()).unwrap_or_else(|| "A card".into());
                (k, label)
            })
            .collect();
        let ended = ended_keys.into_iter().filter_map(|k| lines.get(&k).cloned()).collect();
        Some(DeskReplyRoute::Ask { ask, ended })
    }

    pub fn card_message(&self, chat_id: &str, key: &str) -> Option<i64> {
        self.waiting(chat_id).into_iter().find(|e| e.key == key).and_then(|e| e.message_id)
    }

    fn label(&self, chat_id: &str, key: &str) -> Option<String> {
        let st = self.state.lock().unwrap();
        let e = st.entries.get(chat_id)?.get(key)?;
        let mut parts = vec![e.icon.clone()];
        if let Some(p) = e.project.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            parts.push(format!("{p} ·"));
        }
        let title = e.title.split(js_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        if !title.is_empty() {
            parts.push(title);
        }
        Some(parts.join(" "))
    }

    pub fn pressed_on(&self, chat_id: &str, message_id: Option<i64>) -> bool {
        if message_id.is_none() || message_id != self.message_of(chat_id) {
            return false;
        }
        let now = self.deps.clock.now();
        self.state.lock().unwrap().desk_mut(chat_id).press_pending = now;
        true
    }

    pub fn redraw(self: &Arc<Self>, chat_id: &str) {
        if let Some(d) = self.state.lock().unwrap().desks.get_mut(chat_id) {
            d.drawn = None;
        }
        self.changed(chat_id, true, false);
    }

    pub fn forget_chat(&self, chat_id: &str) {
        let mut st = self.state.lock().unwrap();
        if let Some(mut d) = st.desks.remove(chat_id) {
            if let Some(cancel) = d.timer.take() {
                cancel();
            }
            if let Some(g) = d.group.take() {
                self.deps.codes.drop_group(&g);
            }
        }
        let prefix = format!("{chat_id}:");
        st.history.retain(|(k, _)| !k.starts_with(&prefix));
        st.moved_to.retain(|k, _| !k.starts_with(&prefix));
        st.moved_order.retain(|k| !k.starts_with(&prefix));
        st.entries.remove(chat_id);
        st.restored.remove(chat_id);
        drop(st);
        self.deps.store.set(chat_id, None);
    }

    pub fn waiting(&self, chat_id: &str) -> Vec<DeskEntry> {
        let snapshot: Vec<(String, DeskEntry)> = {
            let st = self.state.lock().unwrap();
            match st.entries.get(chat_id) {
                Some(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                None => return vec![],
            }
        };
        let mut dead = Vec::new();
        let mut live = Vec::new();
        for (k, e) in snapshot {
            if (e.still_waiting)() {
                live.push(e);
            } else {
                dead.push(k);
            }
        }
        if !dead.is_empty() {
            let mut st = self.state.lock().unwrap();
            if let Some(m) = st.entries.get_mut(chat_id) {
                for k in dead {
                    m.remove(&k);
                }
            }
        }
        sort_entries(&live)
    }

    pub fn changed(self: &Arc<Self>, chat_id: &str, immediate: bool, removal: bool) {
        let now = self.deps.clock.now();
        let draw_now = {
            let mut st = self.state.lock().unwrap();
            if st.stopped {
                return;
            }
            let d = st.desk_mut(chat_id);
            let pressed = d.press_pending > 0 && now - d.press_pending <= PRESS_SEEN_MS;
            if immediate || pressed {
                clear_pending(d);
                true
            } else {
                if d.pending_since == 0 {
                    d.pending_since = now;
                }
                if removal {
                    d.removal = true;
                }
                let t = self.deps.timing;
                let gap = d.drawn_at + t.min_gap_ms;
                let mut at = if d.removal {
                    (now + t.remove_delay_ms).max(gap)
                } else {
                    (now + t.debounce_ms).max(gap).min(d.pending_since + t.max_wait_ms)
                };
                if d.removal && d.timer.is_some() {
                    at = at.min(d.due_at);
                }
                if let Some(cancel) = d.timer.take() {
                    cancel();
                }
                if at <= now {
                    clear_pending(d);
                    true
                } else {
                    d.due_at = at;
                    let me = self.clone();
                    let chat_s = chat_id.to_owned();
                    d.timer = Some(self.deps.clock.set_timer(
                        Box::new(move || {
                            let stopped = {
                                let mut st = me.state.lock().unwrap();
                                if let Some(d) = st.desks.get_mut(&chat_s) {
                                    clear_pending(d);
                                }
                                st.stopped
                            };
                            if !stopped {
                                me.enqueue_draw(&chat_s);
                            }
                        }),
                        at - now,
                    ));
                    false
                }
            }
        };
        if draw_now {
            self.enqueue_draw(chat_id);
        }
    }

    fn enqueue_draw(self: &Arc<Self>, chat_id: &str) {
        let me = self.clone();
        let chat = chat_id.to_owned();
        let attempts = Arc::new(Mutex::new(0u32));
        self.deps.queue.enqueue(
            chat_id,
            Task {
                key: Some(format!("card-desk:{chat_id}")),
                final_: true,
                label: "card desk".into(),
                run: Arc::new(move |client: Arc<Client>| {
                    let (me, chat, attempts) = (me.clone(), chat.clone(), attempts.clone());
                    Box::pin(async move {
                        let n = {
                            let mut a = attempts.lock().unwrap();
                            *a += 1;
                            *a
                        };
                        me.draw(client, &chat, n).await
                    })
                }),
                on_dropped: None,
            },
        );
    }

    pub async fn press(self: &Arc<Self>, chat_id: &str, press: &DeskPress, group: &str) -> String {
        let now = self.deps.clock.now();
        let current_key = {
            let mut st = self.state.lock().unwrap();
            let Some(d) = st.desks.get_mut(chat_id) else {
                return "This list has changed — use the newest one.".into();
            };
            if d.group.as_deref() != Some(group) {
                return "This list has changed — use the newest one.".into();
            }
            d.press_pending = now;
            d.current.clone()
        };
        let list = self.waiting(chat_id);
        let at = current_key.as_deref().and_then(|k| list.iter().position(|e| e.key == k));
        if press.op == "jump" {
            let Some(e) = list.iter().find(|x| Some(x.key.as_str()) == press.key.as_deref()).filter(|e| e.message_id.is_some()) else {
                return CARD_DONE_TOAST.into();
            };
            return self.move_down(chat_id, e.clone()).await;
        }
        if list.is_empty() {
            return "Nothing is waiting.".into();
        }
        let next = match press.op.as_str() {
            "show" => match press.key.as_deref().and_then(|k| list.iter().position(|e| e.key == k)) {
                Some(i) => i,
                None => return "This card is no longer waiting.".into(),
            },
            "next" => (at.unwrap_or(0) + 1) % list.len(),
            _ => (at.unwrap_or(0) + list.len() - 1) % list.len(),
        };
        {
            let mut st = self.state.lock().unwrap();
            let d = st.desk_mut(chat_id);
            d.current = Some(list[next].key.clone());
            d.index = next;
        }
        self.changed(chat_id, true, false);
        format!("{} of {}", next + 1, list.len())
    }

    /// "Bring the card down here": the card is sent again at the bottom of the chat, where the user is, and its old
    /// message goes (`card_move.rs`). One move per card at a time.
    async fn move_down(self: &Arc<Self>, chat_id: &str, e: DeskEntry) -> String {
        let lock = format!("{chat_id}:{}", e.key);
        let existing = self.state.lock().unwrap().moving.get(&lock).map(|(_, m)| m.clone());
        let mv = match existing {
            Some(m) => m,
            None => {
                // Answered already: said at once, without waiting behind the chat's other sends.
                if !self.still_listed(chat_id, &e) {
                    return CARD_DONE_TOAST.into();
                }
                let weak = Arc::downgrade(self);
                let (w1, w2, chat1, chat2) = (weak.clone(), weak.clone(), chat_id.to_owned(), chat_id.to_owned());
                let (e1, e2, e3) = (e.clone(), e.clone(), e.clone());
                let card = MovableCard {
                    key: e.key.clone(),
                    message_id: e.message_id.unwrap_or_default(),
                    still_waiting: Arc::new(move || w1.upgrade().is_some_and(|d| d.still_listed(&chat1, &e1))),
                    view: e.view.clone(),
                };
                let hooks = MoveHooks {
                    moved: Arc::new(move |old, new| {
                        // The card's own records first: if they cannot follow, the desk keeps naming the old message too.
                        if let Some(f) = &e2.moved {
                            f(old, new)?;
                        }
                        if let Some(d) = w2.upgrade() {
                            d.note_moved(&chat2, &e2, old, new);
                        }
                        Ok(())
                    }),
                    retired: Arc::new(move |old, deleted| {
                        if let Some(f) = &e3.retired {
                            f(old, deleted);
                        }
                    }),
                };
                let mv = move_card_to_bottom(&self.deps.queue, chat_id, card, hooks).shared();
                let id = {
                    let mut st = self.state.lock().unwrap();
                    st.move_seq += 1;
                    let id = st.move_seq;
                    st.moving.insert(lock.clone(), (id, mv.clone()));
                    id
                };
                // Presses are handled one after another, so a double tap's second press arrives once the first move is
                // done: the lock outlives it a little, and that press gets the same answer. A failed move frees the
                // card at once, so the next press tries again.
                let (watched, clock) = (mv.clone(), self.deps.clock.clone());
                tokio::spawn(async move {
                    let release = move || {
                        if let Some(d) = weak.upgrade() {
                            let mut st = d.state.lock().unwrap();
                            if st.moving.get(&lock).is_some_and(|(held, _)| *held == id) {
                                st.moving.remove(&lock);
                            }
                        }
                    };
                    if watched.await == MoveResult::Moved {
                        let _ = clock.set_timer(Box::new(release), MOVE_LOCK_AFTER_MS);
                    } else {
                        release();
                    }
                });
                mv
            }
        };
        let (tx, late) = tokio::sync::oneshot::channel::<()>();
        let cancel = self.deps.clock.set_timer(
            Box::new(move || {
                let _ = tx.send(());
            }),
            MOVE_TOAST_WAIT_MS,
        );
        let result = tokio::select! {
            r = mv => Some(r),
            Ok(()) = late => None,
        };
        cancel();
        match result {
            None => CARD_MOVING_TOAST,
            Some(MoveResult::Moved) => CARD_MOVED_TOAST,
            Some(MoveResult::Ended) => CARD_DONE_TOAST,
            Some(MoveResult::Failed) => CARD_MOVE_FAILED_TOAST,
        }
        .into()
    }

    /// The move's re-keying on the desk's side: the old message leads to the new one, and the entry names it.
    fn note_moved(&self, chat_id: &str, e: &DeskEntry, old: i64, new: i64) {
        let mut st = self.state.lock().unwrap();
        let key = format!("{chat_id}:{old}");
        if st.moved_to.insert(key.clone(), new).is_none() {
            st.moved_order.push_back(key);
        }
        while st.moved_to.len() > MOVES_REMEMBERED {
            let Some(oldest) = st.moved_order.pop_front() else { break };
            st.moved_to.remove(&oldest);
        }
        if let Some(listed) = st.entries.get_mut(chat_id).and_then(|m| m.get_mut(&e.key)).filter(|x| same_entry(x, e)) {
            listed.message_id = Some(new);
        }
    }

    /// Whether this entry is still the card the desk lists under its key, and still waiting.
    fn still_listed(&self, chat_id: &str, e: &DeskEntry) -> bool {
        let listed = self.state.lock().unwrap().entries.get(chat_id).and_then(|m| m.get(&e.key)).is_some_and(|x| same_entry(x, e));
        listed && (e.still_waiting)()
    }

    /// Where a card's old message went after a move (followed through several moves); None if it never moved.
    pub fn moved_message(&self, chat_id: &str, message_id: i64) -> Option<i64> {
        let st = self.state.lock().unwrap();
        let mut id = message_id;
        for _ in 0..50 {
            match st.moved_to.get(&format!("{chat_id}:{id}")) {
                Some(next) => id = *next,
                None => break,
            }
        }
        (id != message_id).then_some(id)
    }

    pub fn resend(self: &Arc<Self>, chat_id: &str) -> Option<String> {
        if !self.enabled() {
            return Some(OFF_DESK_HTML.into());
        }
        if self.waiting(chat_id).is_empty() {
            return Some("✅ Nothing is waiting for you.".into());
        }
        if let Some(old) = self.deps.store.get(chat_id) {
            self.deps.store.set(chat_id, None);
            self.retire(chat_id, old, MOVED_DESK_HTML);
        }
        self.state.lock().unwrap().desk_mut(chat_id).drawn = None;
        self.changed(chat_id, true, false);
        None
    }

    fn arm_tick(self: &Arc<Self>) {
        let mut st = self.state.lock().unwrap();
        if st.stopped {
            return;
        }
        let me = self.clone();
        st.tick = Some(self.deps.clock.set_timer(
            Box::new(move || {
                me.state.lock().unwrap().tick = None;
                me.on_tick(false);
                me.arm_tick();
            }),
            DESK_TICK_MS,
        ));
    }

    pub async fn refresh(self: &Arc<Self>) {
        if self.state.lock().unwrap().stopped {
            return;
        }
        self.restore_all().await;
        if !self.state.lock().unwrap().stopped {
            self.on_tick(false);
        }
    }

    fn on_tick(self: &Arc<Self>, immediate: bool) {
        let on = self.enabled();
        let mut chats: HashSet<String> = self.state.lock().unwrap().entries.keys().cloned().collect();
        chats.extend(self.deps.store.chats());
        for chat_id in chats {
            if !on {
                let _ = self.waiting(&chat_id);
                if let Some(id) = self.deps.store.get(&chat_id) {
                    self.deps.store.set(&chat_id, None);
                    self.state.lock().unwrap().desk_mut(&chat_id).drawn = None;
                    self.retire(&chat_id, id, OFF_DESK_HTML);
                }
                continue;
            }
            for e in self.waiting(&chat_id) {
                for g in &e.groups {
                    self.deps.codes.renew_group(g);
                }
            }
            let now = self.deps.clock.now();
            if let Some(d) = self.state.lock().unwrap().desks.get_mut(&chat_id) {
                if now - d.drawn_at > DESK_REMINT_MS {
                    d.drawn = None;
                }
            }
            self.changed(&chat_id, immediate, false);
        }
    }

    fn retire(&self, chat_id: &str, message_id: i64, html: &'static str) {
        let chat = chat_id.to_owned();
        let attempts = Arc::new(Mutex::new(0u32));
        self.deps.queue.enqueue(
            chat_id,
            Task {
                key: None,
                final_: true,
                label: "card desk retired".into(),
                run: Arc::new(move |client: Arc<Client>| {
                    let (chat, attempts) = (chat.clone(), attempts.clone());
                    Box::pin(async move {
                        let _ = client.unpin_chat_message(&chat, message_id).await;
                        let n = {
                            let mut a = attempts.lock().unwrap();
                            *a += 1;
                            *a
                        };
                        match client.edit_message_text(&chat, message_id, html, None, true).await {
                            Ok(Some(())) => Outcome::Done,
                            Ok(None) => Outcome::Retry { after: std::time::Duration::from_secs(1), why: "edit spacing".into() },
                            Err(f) if edit_not_found(&f.description) || edit_refused(&f.description) => Outcome::Done,
                            Err(f) => outcome_of(&Err(f), n),
                        }
                    })
                }),
                on_dropped: None,
            },
        );
    }

    fn gone(&self, chat_id: &str, desk_id: u64) -> bool {
        let st = self.state.lock().unwrap();
        st.stopped || st.desks.get(chat_id).is_none_or(|d| d.id != desk_id)
    }

    fn settle(&self, chat_id: &str, message_id: i64, group: String, prev_group: Option<String>, sig: String, drawn: &DrawnDesk, list: &[DeskEntry]) {
        if let Some(prev) = prev_group.filter(|p| p != &group) {
            self.deps.codes.drop_group(&prev);
        }
        let now = self.deps.clock.now();
        let key = drawn.current.as_ref().map(|e| e.key.clone());
        let scrubber = self.deps.scrubber.as_ref();
        let lines: Vec<(String, String)> = list
            .iter()
            .enumerate()
            .map(|(i, e)| (e.key.clone(), strip_html(&entry_line(e, i + 1, false, now, scrubber))))
            .collect();
        let shown_text = strip_html(&drawn.html);
        let mut st = self.state.lock().unwrap();
        let d = st.desk_mut(chat_id);
        d.group = Some(group);
        d.drawn = Some(sig);
        d.drawn_at = now;
        let moved = d.shown != key;
        let by_press = moved && d.press_pending > 0 && now - d.press_pending <= PRESS_SEEN_MS;
        if moved {
            d.press_pending = 0;
        }
        d.shown = key.clone();
        st.remember(
            chat_id,
            DeskSnapshot { message_id, from: now, shown: key, by_press, lines, shown_text },
        );
    }

    async fn draw(&self, client: Arc<Client>, chat_id: &str, attempts: u32) -> Outcome {
        if self.state.lock().unwrap().stopped || !self.enabled() {
            return Outcome::Done;
        }
        let list = self.waiting(chat_id);
        let mut message_id = self.deps.store.get(chat_id);
        if list.is_empty() && message_id.is_none() {
            return Outcome::Done;
        }
        let (desk_id, prev_group, group, current_key, fallback_index, last_drawn) = {
            let mut st = self.state.lock().unwrap();
            let d = st.desk_mut(chat_id);
            d.seq += 1;
            (
                d.id,
                d.group.clone(),
                format!("desk:{chat_id}:{}", d.seq),
                d.current.clone(),
                d.index,
                d.drawn.clone(),
            )
        };
        let mut meaning: HashMap<String, Value> = HashMap::new();
        let drawn = draw_desk(
            &list,
            current_key.as_deref(),
            fallback_index,
            self.deps.clock.now(),
            self.deps.scrubber.as_ref(),
            |text, press| {
                let code = self.deps.codes.mint(chat_id, &group, Action::Desk(press.clone()));
                meaning.insert(code.clone(), json!([text, press.op, press.key]));
                json!({"text": text, "callback_data": code})
            },
        );
        {
            let mut st = self.state.lock().unwrap();
            if let Some(d) = st.desks.get_mut(chat_id) {
                d.current = drawn.current.as_ref().map(|e| e.key.clone());
                d.index = drawn
                    .current
                    .as_ref()
                    .and_then(|c| list.iter().position(|e| e.key == c.key))
                    .unwrap_or(0);
            }
        }
        let sig_rows: Vec<Value> = drawn
            .rows
            .iter()
            .map(|r| {
                Value::Array(
                    r.as_array()
                        .into_iter()
                        .flatten()
                        .map(|b| {
                            b["callback_data"]
                                .as_str()
                                .and_then(|c| meaning.get(c))
                                .cloned()
                                .unwrap_or_else(|| b.clone())
                        })
                        .collect(),
                )
            })
            .collect();
        let sig = json!([drawn.html, sig_rows]).to_string();
        if message_id.is_some() && last_drawn.as_deref() == Some(&sig) {
            self.deps.codes.drop_group(&group);
            return Outcome::Done;
        }
        let markup = json!({"inline_keyboard": drawn.rows});

        if let Some(mid) = message_id {
            let mut res = client.edit_message_text(chat_id, mid, &drawn.html, Some(&markup), true).await;
            if let Err(ref f) = res {
                if f.error_code == Some(400) && button_url_invalid(&f.description) {
                    res = client
                        .edit_message_text(chat_id, mid, &drawn.html, Some(&without_links(&drawn.rows)), true)
                        .await;
                }
            }
            if self.gone(chat_id, desk_id) {
                self.deps.codes.drop_group(&group);
                return Outcome::Done;
            }
            match res {
                Ok(Some(())) => {
                    self.settle(chat_id, mid, group, prev_group, sig, &drawn, &list);
                    return Outcome::Done;
                }
                Ok(None) => {
                    self.deps.codes.drop_group(&group);
                    return Outcome::Retry { after: std::time::Duration::from_secs(1), why: "edit spacing".into() };
                }
                Err(ref f) if edit_not_found(&f.description) || edit_refused(&f.description) => {
                    log_info!("telegram", "card desk for chat {chat_id}: message {mid} cannot be edited; sending a new one");
                    if edit_refused(&f.description) {
                        let _ = client.unpin_chat_message(chat_id, mid).await;
                    }
                    self.deps.store.set(chat_id, None);
                    message_id = None;
                }
                Err(f) => {
                    self.deps.codes.drop_group(&group);
                    return outcome_of(&Err(f), attempts);
                }
            }
        }
        let _ = message_id;
        if list.is_empty() {
            self.deps.codes.drop_group(&group);
            return Outcome::Done;
        }
        let mut send_opts = SendOptions { reply_markup: Some(markup), reply_to: None, silent: true };
        let mut sent = client.send_message(chat_id, &drawn.html, &send_opts).await;
        if let Err(ref f) = sent {
            if f.error_code == Some(400) && button_url_invalid(&f.description) {
                send_opts.reply_markup = Some(without_links(&drawn.rows));
                sent = client.send_message(chat_id, &drawn.html, &send_opts).await;
            }
        }
        if self.gone(chat_id, desk_id) {
            self.deps.codes.drop_group(&group);
            return Outcome::Done;
        }
        let sent_msg = match sent {
            Ok(v) => v,
            Err(f) => {
                self.deps.codes.drop_group(&group);
                if f.maybe_sent {
                    return Outcome::Failed(format!("Telegram did not answer ({}); not sent again", f.description));
                }
                return outcome_of(&Err(f), attempts);
            }
        };
        let Some(sent_id) = sent_msg["message_id"].as_i64() else {
            self.deps.codes.drop_group(&group);
            return Outcome::Done;
        };
        self.deps.store.set(chat_id, Some(sent_id));
        self.settle(chat_id, sent_id, group, prev_group, sig, &drawn, &list);
        if let Err(f) = client.pin_chat_message(chat_id, sent_id).await {
            log_warn!("telegram", "card desk for chat {chat_id}: could not pin it: {}", f.description);
        }
        Outcome::Done
    }
}

fn clear_pending(d: &mut ChatDesk) {
    if let Some(cancel) = d.timer.take() {
        cancel();
    }
    d.pending_since = 0;
    d.removal = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::{
        client::fake::{client, Fake},
        send_queue::Options,
    };
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
    use std::time::Duration;

    struct FakeClock(AtomicI64);
    impl Clock for FakeClock {
        fn now(&self) -> i64 {
            self.0.load(Ordering::Relaxed)
        }
        fn set_timer(&self, _f: Box<dyn FnOnce() + Send>, _ms: i64) -> Cancel {
            Box::new(|| {})
        }
    }

    fn entry(key: &str, icon: &str, project: Option<&str>, title: &str, since: i64, urgent: bool, msg: Option<i64>) -> DeskEntry {
        let html = format!("<b>{title}</b>");
        DeskEntry {
            key: key.into(),
            icon: icon.into(),
            project: project.map(str::to_owned),
            title: title.into(),
            since,
            urgent,
            message_id: msg,
            moved: None,
            retired: None,
            still_waiting: Arc::new(|| true),
            view: Arc::new(move || Some((html.clone(), vec![]))),
            groups: vec![],
            answers: vec![],
        }
    }

    #[tokio::test]
    async fn desk_pins_edits_navigates_and_retires_when_turned_off() {
        let fake = Fake::new();
        let c = Arc::new(client(&fake));
        let queue = SendQueue::new(c, Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let codes = Arc::new(Codes::system_clock());
        let enabled = Arc::new(AtomicBool::new(true));
        let en = enabled.clone();
        let store = Arc::new(MemoryDeskStore::default());
        let desk = CardsDesk::new(CardsDeskDeps {
            queue: queue.clone(),
            codes: codes.clone(),
            store: store.clone(),
            enabled: Arc::new(move || en.load(Ordering::Relaxed)),
            clock: Arc::new(FakeClock(AtomicI64::new(1_000_000))),
            restore: None,
            timing: DeskTiming { debounce_ms: 0, max_wait_ms: 0, remove_delay_ms: 0, min_gap_ms: 0 },
            scrubber: None,
        });
        desk.put("5", entry("mcard:1", "🔔", Some("ppm"), "Ship it?", 900_000, false, Some(77)));
        desk.put("5", entry("mcard:2", "⚠️", Some("ppm"), "Disk full", 950_000, true, Some(78)));
        queue.when_idle().await;
        assert_eq!(fake.sent("sendMessage").len(), 1);
        assert_eq!(fake.sent("pinChatMessage").len(), 1);
        let first = fake.sent("sendMessage").pop().unwrap();
        let text = first["text"].as_str().unwrap();
        assert!(text.contains("Waiting for you (2)"), "{text}");
        // Urgent sorts first.
        assert!(text.find("Disk full").unwrap() < text.find("Ship it?").unwrap(), "{text}");

        // Press tab 2 -> switches shown card.
        let rows = first["reply_markup"]["inline_keyboard"].as_array().unwrap();
        let tab2 = rows[0][1]["callback_data"].as_str().unwrap();
        let super::super::buttons::Take::Ok { action: Action::Desk(press), group } = codes.peek(Some(tab2), "5") else {
            panic!("missing desk code");
        };
        assert_eq!(desk.press("5", &press, &group).await, "2 of 2");
        queue.when_idle().await;
        assert!(!fake.sent("editMessageText").is_empty());

        // Turn desk off -> refresh unpins and retires with OFF_DESK_HTML.
        enabled.store(false, Ordering::Relaxed);
        desk.refresh().await;
        queue.when_idle().await;
        assert_eq!(fake.sent("unpinChatMessage").len(), 1);
        assert_eq!(fake.sent("editMessageText").last().unwrap()["text"], OFF_DESK_HTML);
        assert!(store.get("5").is_none());
    }

    struct MoveRig {
        desk: Arc<CardsDesk>,
        fake: Arc<Fake>,
        queue: SendQueue,
        codes: Arc<Codes<Action>>,
        store: Arc<MemoryDeskStore>,
    }

    const BRING_DOWN: &str = "⬇️ Bring the card down here";

    fn move_rig() -> MoveRig {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(client(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let codes = Arc::new(Codes::system_clock());
        let store = Arc::new(MemoryDeskStore::default());
        let desk = CardsDesk::new(CardsDeskDeps {
            queue: queue.clone(),
            codes: codes.clone(),
            store: store.clone(),
            enabled: Arc::new(|| true),
            // Its timers never fire: a press waits for its move, and a moved card's lock is never released.
            clock: Arc::new(FakeClock(AtomicI64::new(1_000_000))),
            restore: None,
            timing: DeskTiming { debounce_ms: 0, max_wait_ms: 0, remove_delay_ms: 0, min_gap_ms: 0 },
            scrubber: None,
        });
        MoveRig { desk, fake, queue, codes, store }
    }

    impl MoveRig {
        /// The desk's buttons as last drawn.
        fn desk_rows(&self) -> Vec<Value> {
            let id = self.store.get("5").expect("a desk");
            let edits = self.fake.sent("editMessageText").into_iter().filter(|b| b["message_id"] == id);
            let sent = self.fake.sent("sendMessage").into_iter().filter(|b| b["text"].as_str().is_some_and(|t| t.contains("Waiting for you")));
            let last = sent.chain(edits).last().unwrap();
            last["reply_markup"]["inline_keyboard"].as_array().cloned().unwrap_or_default()
        }

        /// Presses one of the desk's own buttons the way the inbound router does.
        async fn press(&self, label: &str) -> String {
            let rows = self.desk_rows();
            let data = rows.iter().flat_map(|r| r.as_array().cloned().unwrap_or_default()).find(|b| b["text"] == label).unwrap()["callback_data"].as_str().unwrap().to_owned();
            let super::super::buttons::Take::Ok { action: Action::Desk(press), group } = self.codes.peek(Some(&data), "5") else {
                return "This button is no longer valid.".into();
            };
            self.desk.press("5", &press, &group).await
        }
    }

    type Events = Arc<Mutex<Vec<String>>>;

    fn movable(events: &Events, msg: i64, waiting: Arc<AtomicBool>, fail: bool) -> DeskEntry {
        let (a, b) = (events.clone(), events.clone());
        DeskEntry {
            moved: Some(Arc::new(move |o, n| {
                a.lock().unwrap().push(format!("moved {o}->{n}"));
                if fail { Err("records".into()) } else { Ok(()) }
            })),
            retired: Some(Arc::new(move |o, d| b.lock().unwrap().push(format!("retired {o} deleted={d}")))),
            still_waiting: Arc::new(move || waiting.load(Ordering::SeqCst)),
            view: Arc::new(|| Some(("🔐 Allow deploy 1?".into(), vec![json!([{"text":"Allow","callback_data":"allow-1"}])]))),
            ..entry("card:req-1", "🔐", Some("nxsys"), "Deploy 1", 900_000, false, Some(msg))
        }
    }

    #[tokio::test]
    async fn bring_down_sends_the_card_again_with_its_buttons_rekeys_and_then_deletes_the_old_message() {
        let r = move_rig();
        let events: Events = Arc::default();
        r.desk.put("5", movable(&events, 77, Arc::new(AtomicBool::new(true)), false));
        r.queue.when_idle().await;
        let desk_id = r.store.get("5").unwrap();
        assert_eq!(r.desk_rows().last().unwrap()[0]["text"], BRING_DOWN);
        assert_eq!(r.press(BRING_DOWN).await, CARD_MOVED_TOAST);
        r.queue.when_idle().await;
        let copy = r.fake.sent("sendMessage").pop().unwrap();
        assert_eq!(copy["text"], "🔐 Allow deploy 1?");
        assert_eq!(copy["disable_notification"], true);
        assert_eq!(copy["reply_markup"]["inline_keyboard"][0][0]["callback_data"], "allow-1", "the card's own codes");
        let new = desk_id + 1;
        assert_eq!(*events.lock().unwrap(), vec![format!("moved 77->{new}"), "retired 77 deleted=true".into()]);
        assert_eq!(r.fake.sent("deleteMessage")[0]["message_id"], 77);
        assert_eq!(r.desk.card_message("5", "card:req-1"), Some(new));
        // A reply to the old message is a reply to the card where it is now.
        assert_eq!(r.desk.moved_message("5", 77), Some(new));
        assert_eq!(r.desk.moved_message("5", new), None);
        r.desk.forget_chat("5");
        assert_eq!(r.desk.moved_message("5", 77), None);
    }

    #[tokio::test]
    async fn a_refused_copy_leaves_the_card_where_it_was_and_the_next_press_tries_again() {
        let r = move_rig();
        let events: Events = Arc::default();
        r.desk.put("5", movable(&events, 77, Arc::new(AtomicBool::new(true)), false));
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage").len();
        r.fake.script("sendMessage", super::super::client::fake::refused(400, "Bad Request: chat is unavailable"));
        assert_eq!(r.press(BRING_DOWN).await, CARD_MOVE_FAILED_TOAST);
        r.queue.when_idle().await;
        assert!(events.lock().unwrap().is_empty());
        assert!(r.fake.sent("deleteMessage").is_empty());
        assert_eq!(r.desk.card_message("5", "card:req-1"), Some(77));
        assert_eq!(r.desk.moved_message("5", 77), None);
        // Not locked by the failure.
        assert_eq!(r.press(BRING_DOWN).await, CARD_MOVED_TOAST);
        r.queue.when_idle().await;
        assert_eq!(r.fake.sent("sendMessage").len(), sends + 2);
        assert_eq!(events.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn an_old_message_telegram_will_not_delete_says_the_card_moved_down_with_no_buttons() {
        let r = move_rig();
        let events: Events = Arc::default();
        r.desk.put("5", movable(&events, 77, Arc::new(AtomicBool::new(true)), false));
        r.queue.when_idle().await;
        r.fake.script("deleteMessage", super::super::client::fake::refused(400, "Bad Request: message can't be deleted for everyone"));
        assert_eq!(r.press(BRING_DOWN).await, CARD_MOVED_TOAST);
        r.queue.when_idle().await;
        let edit = r.fake.sent("editMessageText").into_iter().find(|b| b["message_id"] == 77).unwrap();
        assert_eq!(edit["text"], super::super::card_move::CARD_MOVED_DOWN_HTML);
        assert!(edit.get("reply_markup").is_none());
        assert_eq!(events.lock().unwrap().last().unwrap(), "retired 77 deleted=false");
        let now = r.desk.card_message("5", "card:req-1").unwrap();
        assert_ne!(now, 77);
        assert_eq!(r.desk.moved_message("5", 77), Some(now));
    }

    #[tokio::test]
    async fn a_double_tap_moves_the_card_once_and_records_that_cannot_follow_keep_the_old_message() {
        let r = move_rig();
        let events: Events = Arc::default();
        r.desk.put("5", movable(&events, 77, Arc::new(AtomicBool::new(true)), true));
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage").len();
        let (a, b) = tokio::join!(r.press(BRING_DOWN), r.press(BRING_DOWN));
        assert_eq!((a.as_str(), b.as_str()), (CARD_MOVED_TOAST, CARD_MOVED_TOAST));
        assert_eq!(r.press(BRING_DOWN).await, CARD_MOVED_TOAST);
        r.queue.when_idle().await;
        assert_eq!(r.fake.sent("sendMessage").len(), sends + 1);
        // The card's records refused the new message: the old one is kept, and the desk still names it.
        assert_eq!(events.lock().unwrap().len(), 1);
        assert!(r.fake.sent("deleteMessage").is_empty());
        assert_eq!(r.desk.card_message("5", "card:req-1"), Some(77));
    }

    #[tokio::test]
    async fn an_answered_card_is_not_moved() {
        let r = move_rig();
        let events: Events = Arc::default();
        let waiting = Arc::new(AtomicBool::new(true));
        r.desk.put("5", movable(&events, 77, waiting.clone(), false));
        r.desk.put("5", entry("card:req-2", "🔐", None, "Deploy 2", 950_000, false, Some(78)));
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage").len();
        waiting.store(false, Ordering::SeqCst);
        assert_eq!(r.press(BRING_DOWN).await, CARD_DONE_TOAST);
        r.queue.when_idle().await;
        assert_eq!(r.fake.sent("sendMessage").len(), sends);
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn desk_reply_resolution_matches_quote_single_shown_choice_and_ambiguous() {
        let snap1 = DeskSnapshot {
            message_id: 10,
            from: 100_000,
            shown: Some("mcard:a".into()),
            by_press: false,
            lines: vec![
                ("mcard:a".into(), "1. 🔔 ppm · Alpha now".into()),
                ("mcard:b".into(), "2. ❓ ppm · Beta now".into()),
            ],
            shown_text: "Alpha body".into(),
        };
        let waiting = vec![
            ("mcard:a".into(), vec!["Yes".into(), "No".into()]),
            ("mcard:b".into(), vec!["PostgreSQL".into(), "SQLite".into()]),
        ];
        // Single shown whole time -> routes to mcard:a.
        assert_eq!(
            resolve_desk_reply(&[snap1.clone()], &waiting, &DeskReplyInput { sent_at: 105_000, text: "go".into(), quote: None }),
            DeskReplyDecision::To { key: "mcard:a".into(), why: "one card shown" }
        );
        // Quote naming Beta -> routes to mcard:b.
        assert_eq!(
            resolve_desk_reply(&[snap1.clone()], &waiting, &DeskReplyInput { sent_at: 105_000, text: "go".into(), quote: Some("Beta".into()) }),
            DeskReplyDecision::To { key: "mcard:b".into(), why: "quote" }
        );
        // Two snapshots with different shown cards -> ambiguous unless exact choice matches one card.
        let snap2 = DeskSnapshot { shown: Some("mcard:b".into()), from: 102_000, ..snap1.clone() };
        assert_eq!(
            resolve_desk_reply(&[snap1.clone(), snap2.clone()], &waiting, &DeskReplyInput { sent_at: 105_000, text: "SQLite".into(), quote: None }),
            DeskReplyDecision::To { key: "mcard:b".into(), why: "one card's choice" }
        );
        assert!(matches!(
            resolve_desk_reply(&[snap1, snap2], &waiting, &DeskReplyInput { sent_at: 105_000, text: "maybe".into(), quote: None }),
            DeskReplyDecision::Ask { ask, .. } if ask.len() == 2
        ));
    }
}
