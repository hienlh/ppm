//! The pinned card desk (`assistant-telegram-cards-desk.ts`, `-draw.ts`, `-reply.ts`, `-store.ts`,
//! `assistant-telegram-desk-held-replies.ts`): one message per Telegram chat that lists every card
//! still waiting on the user and shows one of them whole, with its own buttons, so cards stop
//! scrolling out of sight.
use super::{
    buttons::Codes,
    card_format::js_space,
    card_move::{move_card_to_bottom, move_result, CardMoveHooks, CardMoveResult, MovableCard, MoveWatch, CARD_DONE_TOAST, CARD_MOVING_TOAST},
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
/// How long a press waits for its move before the popup says it is on its way (a rate limit). Short:
/// the chat's next messages are handled only after the press.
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
    /// A done or failed report rather than a decision: listed after the decisions and counted apart.
    pub report: bool,
    pub message_id: Option<i64>,
    pub still_waiting: Arc<dyn Fn() -> bool + Send + Sync>,
    pub view: Arc<dyn Fn() -> Option<(String, Vec<Value>)> + Send + Sync>,
    pub groups: Vec<String>,
    pub answers: Vec<String>,
    /// The card was sent again as `new` (moved to the bottom): the source names `new` wherever it named
    /// `old` (its record, its refs, its reminder). Called before the old message is deleted.
    pub moved: Option<Arc<dyn Fn(i64, i64) + Send + Sync>>,
    /// The old message after a move: deleted (true), or left saying the card moved down (false).
    pub retired: Option<Arc<dyn Fn(i64, bool) + Send + Sync>>,
}

pub fn sort_entries(entries: &[DeskEntry]) -> Vec<DeskEntry> {
    let mut out = entries.to_vec();
    out.sort_by(|a, b| {
        b.urgent
            .cmp(&a.urgent)
            .then_with(|| a.report.cmp(&b.report))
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
    let reports = entries.iter().filter(|e| e.report).count();
    let head = match crate::assistant::cards::waiting_split_text(total - reports, reports) {
        Some(split) => format!("🔔 <b>Waiting for you · {split}</b>"),
        None => format!("🔔 <b>Waiting for you ({total})</b>"),
    };
    let mut full_parts = vec![head];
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
    moving: HashMap<String, MoveWatch>,
    /// Where a card's old message went, `chat:old` → new: a reply to the old message (sent while the card
    /// moved, or to an old one Telegram would not delete) is a reply to the card. Oldest first.
    moved_to: VecDeque<(String, i64)>,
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

    /// "Bring the card down here": the card is sent again at the bottom of the chat, where the user is,
    /// and its old message goes (`card_move.rs`). One move per card at a time.
    async fn move_down(self: &Arc<Self>, chat_id: &str, e: DeskEntry) -> String {
        let lock = format!("{chat_id}:{}", e.key);
        let held = self.state.lock().unwrap().moving.get(&lock).cloned();
        let rx = match held {
            Some(rx) => rx,
            None => {
                // Answered already: said at once, without waiting behind the chat's other sends.
                if !self.still_listed(chat_id, &e) {
                    return CARD_DONE_TOAST.into();
                }
                let rx = self.start_move(chat_id, &e);
                self.state.lock().unwrap().moving.insert(lock.clone(), rx.clone());
                // Presses are handled one after another, so a double tap's second press arrives once the
                // first move is done: the lock outlives it a little, and that press gets the same answer.
                // A failed move frees the card at once, so the next press tries again.
                let (me, held) = (self.clone(), rx.clone());
                tokio::spawn(async move {
                    let result = move_result(held.clone()).await;
                    let me_r = me.clone();
                    let release = move || {
                        let mut st = me_r.state.lock().unwrap();
                        if st.moving.get(&lock).is_some_and(|r| r.same_channel(&held)) {
                            st.moving.remove(&lock);
                        }
                    };
                    if result == CardMoveResult::Moved {
                        let _ = me.deps.clock.set_timer(Box::new(release), MOVE_LOCK_AFTER_MS);
                    } else {
                        release();
                    }
                });
                rx
            }
        };
        let (late_tx, late_rx) = tokio::sync::oneshot::channel::<()>();
        let cancel = self.deps.clock.set_timer(
            Box::new(move || {
                let _ = late_tx.send(());
            }),
            MOVE_TOAST_WAIT_MS,
        );
        // Only the timer firing means late: a timer dropped unfired closes the channel, which is no answer.
        let toast = tokio::select! {
            r = move_result(rx) => r.toast(),
            Ok(()) = late_rx => CARD_MOVING_TOAST,
        };
        cancel();
        toast.into()
    }

    fn start_move(self: &Arc<Self>, chat_id: &str, e: &DeskEntry) -> MoveWatch {
        let (me, chat, entry) = (self.clone(), chat_id.to_owned(), e.clone());
        let still_waiting: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || me.still_listed(&chat, &entry));
        let (me, chat, entry) = (self.clone(), chat_id.to_owned(), e.clone());
        let moved: Arc<dyn Fn(i64, i64) + Send + Sync> = Arc::new(move |old_id, new_id| {
            // The card's own records first, then the desk follows the new message.
            if let Some(f) = &entry.moved {
                f(old_id, new_id);
            }
            let mut st = me.state.lock().unwrap();
            st.moved_to.push_back((format!("{chat}:{old_id}"), new_id));
            while st.moved_to.len() > MOVES_REMEMBERED {
                st.moved_to.pop_front();
            }
            if let Some(listed) = st.entries.get_mut(&chat).and_then(|m| m.get_mut(&entry.key)) {
                if Arc::ptr_eq(&listed.still_waiting, &entry.still_waiting) {
                    listed.message_id = Some(new_id);
                }
            }
        });
        let on_retired = e.retired.clone();
        let retired: Arc<dyn Fn(i64, bool) + Send + Sync> = Arc::new(move |old_id, deleted| {
            if let Some(f) = &on_retired {
                f(old_id, deleted);
            }
        });
        move_card_to_bottom(
            &self.deps.queue,
            chat_id,
            MovableCard { key: e.key.clone(), message_id: e.message_id.unwrap_or_default(), still_waiting, view: e.view.clone() },
            CardMoveHooks { moved, retired },
        )
    }

    /// Whether this entry is still the card the desk lists under its key, and still waiting.
    fn still_listed(&self, chat_id: &str, e: &DeskEntry) -> bool {
        let same = self
            .state
            .lock()
            .unwrap()
            .entries
            .get(chat_id)
            .and_then(|m| m.get(&e.key))
            .is_some_and(|listed| Arc::ptr_eq(&listed.still_waiting, &e.still_waiting));
        same && (e.still_waiting)()
    }

    /// Where a card's old message went after a move (followed through several moves); None if it never moved.
    pub fn moved_message(&self, chat_id: &str, message_id: i64) -> Option<i64> {
        let st = self.state.lock().unwrap();
        let mut id = message_id;
        for _ in 0..50 {
            let key = format!("{chat_id}:{id}");
            match st.moved_to.iter().rev().find(|(k, _)| *k == key) {
                Some((_, next)) => id = *next,
                None => break,
            }
        }
        (id != message_id).then_some(id)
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
        st.moved_to.retain(|(k, _)| !k.starts_with(&prefix));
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
            let found = list.iter().find(|x| Some(x.key.as_str()) == press.key.as_deref()).filter(|e| e.message_id.is_some());
            let Some(e) = found.cloned() else {
                return CARD_DONE_TOAST.into();
            };
            return self.move_down(chat_id, e).await;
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
        card_move::{CARD_MOVED_TOAST, CARD_MOVE_FAILED_TOAST},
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

    #[test]
    fn reports_come_after_the_decisions_and_the_head_says_how_they_split() {
        let report = |key: &str, title: &str, since: i64| DeskEntry { report: true, ..entry(key, "✅", Some("ppm"), title, since, false, Some(1)) };
        let list = sort_entries(&[
            report("mcard:r1", "Docs updated", 100),
            entry("mcard:d1", "🔔", Some("ppm"), "Ship it?", 500, false, Some(2)),
            report("mcard:r2", "Tests fixed", 50),
            entry("mcard:u1", "⚠️", Some("ppm"), "Disk full", 900, true, Some(3)),
        ]);
        let keys: Vec<&str> = list.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["mcard:u1", "mcard:d1", "mcard:r2", "mcard:r1"]);
        let drawn = draw_desk(&list, None, 0, 1_000, None, |_, _| json!(null));
        assert!(drawn.html.starts_with("🔔 <b>Waiting for you · 2 to decide · 2 reports</b>"), "{}", drawn.html);
        let only_reports = sort_entries(&[report("mcard:r1", "Docs updated", 100)]);
        assert!(draw_desk(&only_reports, None, 0, 1_000, None, |_, _| json!(null)).html.starts_with("🔔 <b>Waiting for you · 1 report</b>"));
        let decisions = sort_entries(&[entry("mcard:d1", "🔔", Some("ppm"), "Ship it?", 500, false, Some(2))]);
        assert!(draw_desk(&decisions, None, 0, 1_000, None, |_, _| json!(null)).html.starts_with("🔔 <b>Waiting for you (1)</b>"));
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
            report: false,
            message_id: msg,
            still_waiting: Arc::new(|| true),
            view: Arc::new(move || Some((html.clone(), vec![]))),
            groups: vec![],
            answers: vec![],
            moved: None,
            retired: None,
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

    fn move_rig(fake: &Arc<Fake>) -> (Arc<CardsDesk>, SendQueue, Arc<Codes<Action>>) {
        let queue = SendQueue::new(Arc::new(client(fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let codes = Arc::new(Codes::system_clock());
        let desk = CardsDesk::new(CardsDeskDeps {
            queue: queue.clone(),
            codes: codes.clone(),
            store: Arc::new(MemoryDeskStore::default()),
            enabled: Arc::new(|| true),
            clock: Arc::new(FakeClock(AtomicI64::new(1_000_000))),
            restore: None,
            timing: DeskTiming { debounce_ms: 0, max_wait_ms: 0, remove_delay_ms: 0, min_gap_ms: 0 },
            scrubber: None,
        });
        (desk, queue, codes)
    }

    /// The desk's own "Bring the card down here" press for the card it shows.
    fn jump_press(fake: &Fake, codes: &Codes<Action>) -> (DeskPress, String) {
        let desk_msg = fake.sent("sendMessage").into_iter().find(|m| m["text"].as_str().unwrap_or("").contains("Waiting for you")).unwrap();
        let rows = desk_msg["reply_markup"]["inline_keyboard"].as_array().unwrap();
        let jump = rows.iter().flat_map(|r| r.as_array().unwrap()).find(|b| b["text"] == "⬇️ Bring the card down here").expect("jump button");
        let super::super::buttons::Take::Ok { action: Action::Desk(press), group } = codes.peek(jump["callback_data"].as_str(), "5") else {
            panic!("missing desk code");
        };
        (press, group)
    }

    #[tokio::test]
    async fn bring_the_card_down_sends_it_again_rekeys_its_source_and_routes_old_replies() {
        let fake = Fake::new();
        let (desk, queue, codes) = move_rig(&fake);
        let moved = Arc::new(Mutex::new(vec![]));
        let retired = Arc::new(Mutex::new(vec![]));
        let (m, r) = (moved.clone(), retired.clone());
        let mut e = entry("mcard:1", "🔔", Some("ppm"), "Ship it?", 900_000, false, Some(77));
        e.view = Arc::new(|| Some(("<b>Ship it?</b>".into(), vec![json!([{"text": "OK", "callback_data": "c-ok"}])])));
        e.moved = Some(Arc::new(move |a, b| m.lock().unwrap().push((a, b))));
        e.retired = Some(Arc::new(move |a, d| r.lock().unwrap().push((a, d))));
        desk.put("5", e);
        queue.when_idle().await;
        let (press, group) = jump_press(&fake, &codes);

        assert_eq!(desk.press("5", &press, &group).await, CARD_MOVED_TOAST);
        queue.when_idle().await;
        let copy = fake.sent("sendMessage").last().unwrap().clone();
        assert_eq!(copy["text"], "<b>Ship it?</b>");
        assert_eq!(copy["reply_markup"]["inline_keyboard"][0][0]["callback_data"], "c-ok", "the card's own live code");
        let new_id = moved.lock().unwrap()[0].1;
        assert_eq!(*moved.lock().unwrap(), vec![(77, new_id)]);
        assert_eq!(*retired.lock().unwrap(), vec![(77, true)]);
        assert_eq!(fake.sent("deleteMessage")[0]["message_id"], 77);
        assert_eq!(desk.card_message("5", "mcard:1"), Some(new_id), "the desk follows the new message");
        assert_eq!(desk.moved_message("5", 77), Some(new_id), "a reply to the old message reaches the card");
        assert_eq!(desk.moved_message("5", new_id), None);

        // A second press right after is the same tap twice: it moves nothing more.
        let sends = fake.sent("sendMessage").len();
        assert_eq!(desk.press("5", &press, &group).await, CARD_MOVED_TOAST);
        queue.when_idle().await;
        assert_eq!(fake.sent("sendMessage").len(), sends);
    }

    #[tokio::test]
    async fn bring_the_card_down_on_a_card_already_answered_moves_nothing() {
        let fake = Fake::new();
        let (desk, queue, codes) = move_rig(&fake);
        let waiting = Arc::new(AtomicBool::new(true));
        let w = waiting.clone();
        let mut e = entry("mcard:1", "🔔", None, "Ship it?", 900_000, false, Some(77));
        e.still_waiting = Arc::new(move || w.load(Ordering::Relaxed));
        desk.put("5", e);
        queue.when_idle().await;
        let (press, group) = jump_press(&fake, &codes);
        waiting.store(false, Ordering::Relaxed);
        let sends = fake.sent("sendMessage").len();
        assert_eq!(desk.press("5", &press, &group).await, CARD_DONE_TOAST);
        queue.when_idle().await;
        assert!(fake.sent("sendMessage").len() <= sends + 1, "at most the desk's own redraw");
        assert!(fake.sent("deleteMessage").is_empty());
    }

    #[tokio::test]
    async fn a_move_telegram_refuses_leaves_the_card_where_it_was_and_can_be_tried_again() {
        let fake = Fake::new();
        let (desk, queue, codes) = move_rig(&fake);
        desk.put("5", entry("mcard:1", "🔔", None, "Ship it?", 900_000, false, Some(77)));
        queue.when_idle().await;
        let (press, group) = jump_press(&fake, &codes);
        fake.script("sendMessage", Err(super::super::client::Failure { error_code: Some(400), description: "Bad Request: chat not found".into(), retry_after: None, maybe_sent: false }));
        assert_eq!(desk.press("5", &press, &group).await, CARD_MOVE_FAILED_TOAST);
        assert_eq!(desk.card_message("5", "mcard:1"), Some(77));
        assert_eq!(desk.moved_message("5", 77), None);
        // Freed at once: the next press moves it.
        tokio::task::yield_now().await;
        for _ in 0..50 {
            if !desk.state.lock().unwrap().moving.contains_key("5:mcard:1") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert_eq!(desk.press("5", &press, &group).await, CARD_MOVED_TOAST);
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
