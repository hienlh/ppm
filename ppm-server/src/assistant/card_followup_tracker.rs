//! Which manager turn answers a reply the user gave on a card, and what it answered (TS `card-reply-followup-tracker.ts`).
//!
//! The user's words reach the manager chat under a `card-…` client id. The turn that read them is the one a provider names
//! with that id (`turn_started` in the chat's stream) — the next turn to end is not it when the words were queued behind a
//! running turn. A message no provider named is judged once, against the first turn end after it went in, and sent after a
//! short grace only if the reply's own turn was not named meanwhile, the chat is idle and its latest turn id is still the one
//! that ended. The answer is the turn's top-level text from the reply on, never tool output, thinking or a subagent's text,
//! kept as blocks split at each top-level tool call. Everything here only updates memory: `deliver` is handed the result
//! and must not block (it runs after the tracker's lock is released).
use super::{
    card_actions::CARD_REPLY_MAX_CHARS,
    telegram::{
        card_format::{js_space, prefix, units},
        ports::{Delivery, Outcome},
    },
};
use regex::Regex;
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use std::sync::{Arc, LazyLock, Mutex};

/// What the follow-up shows of an answer.
pub const CARD_FOLLOWUP_MAX_CHARS: usize = 1500;
/// Most of the user's own reply kept beside the manager's answer to it (the card in PPM, and the quote above the answer on
/// Telegram); the reply itself went to the manager chat whole (TS `CARD_FOLLOWUP_REPLY_MAX_CHARS`).
pub const CARD_FOLLOWUP_REPLY_MAX_CHARS: usize = 1000;
/// How long after a turn ends an unnamed reply is judged, so a queued turn can start first.
pub const FOLLOWUP_GRACE_MS: i64 = 3_000;
/// A reply whose turn never came is forgotten after this (a manager turn may run for hours).
pub const FOLLOWUP_MAX_AGE_MS: i64 = 12 * 60 * 60_000;
/// Text kept per reply.
pub const FOLLOWUP_BUFFER_MAX: usize = 6_000;
const MAX_PENDING: usize = 200;
/// Of the user's words, the most a reply keeps while it waits for its answer.
pub const FOLLOWUP_REPLY_KEEP: usize = CARD_REPLY_MAX_CHARS;
/// Shortest piece of an earlier block worth keeping once cut; below that it goes whole.
const MIN_CUT_BLOCK: i64 = 40;
const REPORT_KINDS: [&str; 5] = ["needs_decision", "urgent", "done", "failed", "digest"];

pub type Cancel = Box<dyn FnOnce() + Send>;

/// Where the user replied from, which is where the answer goes back.
#[derive(Clone, Debug, PartialEq)]
pub enum Origin {
    Ppm,
    Telegram { chat_id: String, reply_to: Option<i64>, message_id: Option<i64> },
}

impl Origin {
    pub fn channel(&self) -> &'static str {
        match self {
            Origin::Ppm => "ppm",
            Origin::Telegram { .. } => "telegram",
        }
    }

    #[cfg(test)]
    pub fn to_value(&self) -> Value {
        match self {
            Origin::Ppm => json!({"channel": "ppm"}),
            Origin::Telegram { chat_id, reply_to, message_id } => {
                let mut v = json!({"channel": "telegram", "chatId": chat_id});
                if let Some(r) = reply_to {
                    v["replyTo"] = json!(r);
                }
                if let Some(m) = message_id {
                    v["messageId"] = json!(m);
                }
                v
            }
        }
    }

    /// The `followUp` origin a card answer stores (`followup_origin`), or none for one that is not an origin.
    pub fn from_value(v: &Value) -> Option<Origin> {
        match v["channel"].as_str()? {
            "ppm" => Some(Origin::Ppm),
            "telegram" => Some(Origin::Telegram {
                chat_id: v["chatId"].as_str()?.to_owned(),
                reply_to: v["replyTo"].as_i64(),
                message_id: v["messageId"].as_i64(),
            }),
            _ => None,
        }
    }
}

/// A card made in a manager chat, as far as the follow-up needs to know it.
#[derive(Clone, Debug)]
pub struct CardCandidate {
    pub id: String,
    pub title: String,
    pub session_id: Option<String>,
    /// Left out by tests that only care about the turn; every real card has one.
    pub kind: Option<String>,
    /// The card says PPM detected the failure itself (`payload.detected`).
    pub detected: bool,
    /// PPM filed the card itself, as the answer owed to one reply (`payload.filedByPpm`): it belongs to that reply and to no
    /// other turn's.
    pub filed_by_ppm: bool,
}

impl CardCandidate {
    pub fn from_card(card: &Value) -> CardCandidate {
        CardCandidate {
            id: card["id"].as_str().unwrap_or_default().to_owned(),
            title: card["title"].as_str().unwrap_or_default().to_owned(),
            session_id: card["sessionId"].as_str().map(str::to_owned),
            kind: card["kind"].as_str().map(str::to_owned),
            detected: truthy(&card["payload"]["detected"]),
            filed_by_ppm: truthy(&card["payload"]["filedByPpm"]),
        }
    }
}

/// Whether a card can be the manager's answer: one it wrote itself with `report_to_assistant`. Not an approval or question
/// PPM mirrors from the chat, not a failure PPM detected on its own, and not the card PPM files for a reply the manager
/// left unanswered: that one answers its own reply, never another reply being followed at the same moment.
pub fn is_answer_card(card: &CardCandidate) -> bool {
    match &card.kind {
        None => true,
        Some(kind) => REPORT_KINDS.contains(&kind.as_str()) && !card.detected && !card.filed_by_ppm,
    }
}

/// JavaScript truthiness of a JSON value.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewCard {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FollowupResult {
    pub card_id: String,
    /// The id the reply was sent under: the round on the card this answer belongs to.
    pub client_message_id: Option<String>,
    pub origin: Origin,
    /// The manager chat, as the turn's events named it.
    pub session_id: String,
    /// The turn's answer, trimmed; never empty unless `stopped` or there are `new_cards`.
    pub text: String,
    /// The turn the words went into was stopped or failed before it finished.
    pub stopped: bool,
    pub error: Option<String>,
    /// More text came than was kept: the rest is only in the chat.
    pub overflow: bool,
    pub new_cards: Vec<NewCard>,
    /// When the user replied, on the tracker's clock.
    pub replied_at: i64,
    /// The user's words this answers, as they were sent (not yet scrubbed or cut).
    pub reply: Option<String>,
}

#[cfg(test)]
impl FollowupResult {
    pub fn to_value(&self) -> Value {
        let mut v = json!({
            "cardId": self.card_id, "origin": self.origin.to_value(), "sessionId": self.session_id,
            "newCards": self.new_cards.iter().map(|c| json!({"id": c.id, "title": c.title})).collect::<Vec<_>>(),
            "repliedAt": self.replied_at, "text": self.text, "overflow": self.overflow,
        });
        if let Some(id) = &self.client_message_id {
            v["clientMessageId"] = json!(id);
        }
        if self.stopped {
            v["stopped"] = json!(true);
        }
        if let Some(e) = &self.error {
            v["error"] = json!(e);
        }
        if let Some(r) = &self.reply {
            v["reply"] = json!(r);
        }
        v
    }
}

/// A reply given up on: another turn ran first and its own never came.
#[derive(Clone, Debug, PartialEq)]
pub struct Unanswered {
    pub card_id: String,
    pub origin: Origin,
    pub session_id: String,
    pub replied_at: i64,
}

#[cfg(test)]
impl Unanswered {
    pub fn to_value(&self) -> Value {
        json!({"cardId": self.card_id, "origin": self.origin.to_value(), "sessionId": self.session_id, "repliedAt": self.replied_at})
    }
}

/// Why no answer is delivered for a reply, for now or for good (TS `FollowupDropReason`): the send failed (`Abandoned`), its
/// turn wrote nothing (`NoAnswer`), another turn ran first (`Unanswered`), or it aged out (`Expired`). A stopped turn is not
/// one of these: it is delivered, with `stopped`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropReason {
    Abandoned,
    NoAnswer,
    Unanswered,
    Expired,
}

/// A reply being sent: the card can show it at once, waiting for its answer. The words as they were sent (not yet scrubbed
/// or cut).
#[derive(Clone, Debug, PartialEq)]
pub struct Waiting {
    pub card_id: String,
    pub client_message_id: String,
    pub reply: Option<String>,
    pub replied_at: i64,
}

/// A reply no answer is delivered for.
#[derive(Clone, Debug, PartialEq)]
pub struct Dropped {
    pub card_id: String,
    pub client_message_id: String,
    pub why: DropReason,
}

/// A reply a card answers: made by the manager chat while the turn that read the reply runs.
#[derive(Clone, Debug, PartialEq)]
pub struct AnsweredReply {
    pub origin: Origin,
    pub replied_at: i64,
}

pub trait Deps: Send + Sync + 'static {
    fn canonical(&self, session_id: &str) -> String;
    /// Whether the session has no turn running now.
    fn is_idle(&self, session_id: &str) -> bool;
    /// The id of the latest turn the session opened, kept past its end; none when unknown.
    fn turn_id(&self, session_id: &str) -> Option<String>;
    fn now(&self) -> i64;
    fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel;
    fn deliver(&self, result: FollowupResult);
    /// Whether an unnamed reply whose judgement failed is given up and reported (`on_unanswered`), rather than left waiting.
    fn wants_unanswered(&self) -> bool {
        false
    }
    fn on_unanswered(&self, _reply: Unanswered) {}
    /// A reply is being sent (called from `expect`, before the send). Must not block.
    fn on_waiting(&self, _reply: Waiting) {}
    /// No answer is delivered for a reply. Only `Unanswered` without `wants_unanswered` keeps the reply followed: its own turn
    /// may still be named later, and its answer then comes through `deliver` all the same. Must not block.
    fn on_dropped(&self, _reply: Dropped) {}
    /// Whether drops are wanted: then a reply also ages out on a timer of its own, so one nobody answers is given up even
    /// when no other reply comes to prune it.
    fn wants_drops(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub grace_ms: i64,
    pub max_age_ms: i64,
    /// Hand over a turn that wrote nothing and made no card too (its `text` is then empty).
    pub deliver_empty: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { grace_ms: FOLLOWUP_GRACE_MS, max_age_ms: FOLLOWUP_MAX_AGE_MS, deliver_empty: false }
    }
}

/// What a turn said, as it would be sent; `stopped` when it did not end normally, with its error.
#[derive(Clone, Debug, PartialEq)]
pub struct Buffer {
    pub text: String,
    pub overflow: bool,
    pub stopped: bool,
    pub error: Option<String>,
}

impl Buffer {
    fn said(text: String, overflow: bool) -> Buffer {
        Buffer { text, overflow, stopped: false, error: None }
    }
}

/// A reply's own copy of the turn's text, one block per stretch between top-level tool calls.
#[derive(Clone, Debug)]
pub struct Collected {
    pub blocks: Vec<String>,
    pub size: usize,
    pub saw_tool: bool,
    pub overflow: bool,
}

impl Collected {
    pub fn new() -> Collected {
        Collected { blocks: vec![String::new()], size: 0, saw_tool: false, overflow: false }
    }
}

impl Default for Collected {
    fn default() -> Self {
        Collected::new()
    }
}

/// A short line: one line, under 40 characters, no number and no question. It may be a model's aside around a tool call — or
/// the whole answer ("No, it is expensive."). So it gives way only to a longer real block in the same turn.
pub fn is_throwaway_block(block: &str) -> bool {
    let b = block.trim_matches(js_space);
    !b.contains('\n') && units(b) < 40 && !b.chars().any(|c| c.is_ascii_digit()) && !b.contains(['?', '？'])
}

static CONFIRMATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        &("(?i)^(?:(?:the |a |new )?(?:card|report|decision card)(?: has been| was| is)? (?:sent|filed|created|opened|posted)".to_owned()
            + "|(?:i(?:'ve| have)? )?(?:sent|filed|opened|created|posted) (?:the |a |it )?(?:new )?(?:card|report)"
            + "|(?:đã )?(?:gửi|tạo|mở|báo)(?: xong)? (?:card|thẻ|báo cáo)(?: mới)?(?: rồi)?(?: ạ| anh)?"
            + "|(?:card|thẻ)(?: mới)? đã (?:được )?(?:gửi|tạo|mở)(?: rồi)?(?: ạ)?"
            + "|done|sent|reported|xong(?: rồi)?(?: ạ)?|đã gửi(?: ạ)?)[\\s.!…]*$"),
    )
    .unwrap()
});

/// A line that only says a tool call was made ("Card sent.", "Đã gửi card.", "Done.").
pub fn is_confirmation_block(block: &str) -> bool {
    CONFIRMATION.is_match(block.trim_matches(js_space))
}

fn append(c: &mut Collected, text: &str) {
    c.blocks.last_mut().expect("a block").push_str(text);
    c.size += units(text);
    // Memory is bounded per reply: the oldest blocks go first, since the answer comes last.
    while c.size > FOLLOWUP_BUFFER_MAX && c.blocks.len() > 1 {
        c.size -= units(&c.blocks.remove(0));
        c.overflow = true;
    }
    if c.size > FOLLOWUP_BUFFER_MAX {
        let cut = prefix(&c.blocks[0], FOLLOWUP_BUFFER_MAX).to_owned();
        c.blocks[0] = cut;
        c.size = FOLLOWUP_BUFFER_MAX;
        c.overflow = true;
    }
}

/// The answer in what a reply gathered. In a turn that opened no card it is every block, in order. In a turn that opened a
/// card: lines that only confirm a tool call go; short lines go only when a longer real block is there to be the answer;
/// with none, the last remaining block is it. When they do not fit what the user is shown, the earliest blocks give way.
pub fn answer_of(c: Option<&Collected>, opened_card: bool) -> Buffer {
    let Some(c) = c else { return Buffer::said(String::new(), false) };
    let mut blocks: Vec<String> = c.blocks.iter().map(|b| b.trim_matches(js_space).to_owned()).filter(|b| !b.is_empty()).collect();
    if c.saw_tool && opened_card {
        let kept: Vec<String> = blocks.into_iter().filter(|b| !is_confirmation_block(b)).collect();
        let real: Vec<String> = kept.iter().filter(|b| !is_throwaway_block(b)).cloned().collect();
        blocks = if !real.is_empty() { real } else { kept.last().cloned().into_iter().collect() };
    }
    fit_answer(blocks, c.overflow)
}

/// Fits the blocks into what the user is shown, keeping the last one whole: earlier blocks go first, the earliest whole
/// and the nearest one cut to fit with "…". An answer longer than the cap on its own is left for the follow-up's cut.
fn fit_answer(mut blocks: Vec<String>, overflow_in: bool) -> Buffer {
    let Some(last) = blocks.pop() else { return Buffer::said(String::new(), overflow_in) };
    let mut earlier = blocks;
    let mut overflow = overflow_in || units(&last) > CARD_FOLLOWUP_MAX_CHARS;
    let length = |earlier: &[String]| earlier.iter().fold(units(&last), |n, b| n + units(b) + 2) as i64;
    let max = CARD_FOLLOWUP_MAX_CHARS as i64;
    while !earlier.is_empty() && length(&earlier) > max {
        overflow = true;
        let excess = length(&earlier) - max;
        let first_len = units(&earlier[0]) as i64;
        // The one left beside the answer is cut rather than dropped when enough of it still fits.
        if earlier.len() == 1 && first_len - excess - 1 >= MIN_CUT_BLOCK {
            let cut = cut_followup_text(&earlier[0], (first_len - excess - 1) as usize, false).0;
            earlier[0] = format!("{cut}…");
        } else {
            earlier.remove(0);
        }
    }
    earlier.push(last);
    Buffer::said(earlier.join("\n\n"), overflow)
}

/// The start of `text` that fits `max` characters, never splitting a surrogate pair, and whether anything was left out
/// (`overflow`: the turn already said more than was kept).
pub fn cut_followup_text(text: &str, max: usize, overflow: bool) -> (String, bool) {
    let whole = text.trim_matches(js_space);
    if units(whole) <= max {
        return (whole.to_owned(), overflow);
    }
    (prefix(whole, max).trim_end_matches(js_space).to_owned(), true)
}

struct Pending {
    /// Told apart from a later reply under the same client id.
    seq: u64,
    card_id: String,
    client_message_id: String,
    origin: Origin,
    /// The manager chat under its current id: resolved once, then moved by `turn_started` and `migrated`.
    session_id: String,
    delivered: Option<Delivery>,
    bound: bool,
    /// The turn's text gathered for this reply; none while it is not in a turn (queued).
    collect: Option<Collected>,
    /// What a turn of the chat ended with while the send had not returned yet, and that turn's id.
    ended_before_attach: Option<(Buffer, Option<String>)>,
    /// An unnamed reply was judged against the first turn end after it went in; never again.
    judged: bool,
    /// For words pushed into a running turn: that turn's id when they went in.
    turn_at_insert: Option<String>,
    at: i64,
    new_cards: Vec<NewCard>,
    reply: Option<String>,
    /// Cancels the reply's age-out timer, once it no longer needs one.
    cancel_expiry: Option<Cancel>,
}

impl Pending {
    fn dropped(&self, why: DropReason) -> Dropped {
        Dropped { card_id: self.card_id.clone(), client_message_id: self.client_message_id.clone(), why }
    }
}

#[derive(Default)]
struct State {
    pending: Vec<Pending>,
    /// The chats a reply is followed in: every streamed event of every chat asks this and nothing else.
    watched: Vec<String>,
    next_seq: u64,
}

impl State {
    fn rewatch(&mut self) {
        let mut seen: Vec<String> = Vec::new();
        for p in &self.pending {
            if !seen.contains(&p.session_id) {
                seen.push(p.session_id.clone());
            }
        }
        self.watched = seen;
    }

    fn watching(&self, session: &str) -> bool {
        self.watched.iter().any(|w| w == session)
    }

    fn find(&mut self, id: &str, seq: u64) -> Option<&mut Pending> {
        self.pending.iter_mut().find(|p| p.client_message_id == id && p.seq == seq)
    }

    fn live(&self, id: &str, seq: u64) -> bool {
        self.pending.iter().any(|p| p.client_message_id == id && p.seq == seq)
    }

    fn forget(&mut self, id: &str, seq: u64) {
        if let Some(at) = self.pending.iter().position(|p| p.client_message_id == id && p.seq == seq) {
            if let Some(cancel) = self.pending.remove(at).cancel_expiry {
                cancel();
            }
            self.rewatch();
        }
    }

    /// The replies a turn of this chat is answering now: gathering their turn — named and running, or pushed into the
    /// running turn and not judged yet. Never a reply queued behind it.
    fn gathering_ids(&mut self, deps: &dyn Deps, session_id: Option<&str>) -> Vec<(String, u64)> {
        let Some(session_id) = session_id.filter(|s| !s.is_empty()) else { return Vec::new() };
        if self.pending.is_empty() {
            return Vec::new();
        }
        let session = if self.watching(session_id) { session_id.to_owned() } else { deps.canonical(session_id) };
        self.pending
            .iter()
            .filter(|p| p.session_id == session && p.collect.is_some() && (p.bound || matches!(p.delivered, Some(d) if d != Delivery::Queued)))
            .map(|p| (p.client_message_id.clone(), p.seq))
            .collect()
    }

    /// Forgets the replies that aged out, and the oldest past `MAX_PENDING`; each is reported dropped.
    fn prune(&mut self, deps: &dyn Deps, config: &Config, out: &mut Vec<Effect>) {
        let now = deps.now();
        let (keep, mut gone): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut self.pending).into_iter().partition(|p| now - p.at <= config.max_age_ms);
        self.pending = keep;
        while self.pending.len() > MAX_PENDING {
            gone.push(self.pending.remove(0));
        }
        for p in gone {
            out.push(Effect::Dropped(p.dropped(DropReason::Expired)));
            if let Some(cancel) = p.cancel_expiry {
                cancel();
            }
        }
        self.rewatch();
    }
}

/// Something to do once the tracker's lock is released.
enum Effect {
    Deliver(FollowupResult),
    Unanswered(Unanswered),
    Waiting(Waiting),
    Dropped(Dropped),
    /// Judge an unnamed reply after the grace.
    Judge { id: String, seq: u64, buffer: Buffer, ended_turn: Option<String> },
}

struct Inner {
    deps: Arc<dyn Deps>,
    config: Config,
    /// Outermost in the crate's lock order (`chat::socket`): `deps` reads the chats while this is held, so it must never be
    /// taken under a chat's state, the wake queue or the chats map.
    state: Mutex<State>,
}

/// The process-wide tracker's handle; clones share one tracker.
#[derive(Clone)]
pub struct FollowupTracker(Arc<Inner>);

/// What `expect` hands back: how the words went in, or that they never did.
pub struct FollowupHandle {
    inner: Arc<Inner>,
    id: String,
    seq: u64,
}

/// A chat's turn ended, as far as the tracker needs to know.
#[derive(Clone, Debug, Default)]
pub struct TurnEnd {
    pub outcome: Option<Outcome>,
    pub turn_still_running: bool,
    pub error: Option<String>,
}

pub struct Expect {
    pub card_id: String,
    pub client_message_id: String,
    pub origin: Origin,
    pub session_id: String,
    pub reply: Option<String>,
}

impl Inner {
    fn run(self: &Arc<Self>, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Deliver(r) => self.deps.deliver(r),
                Effect::Unanswered(u) => self.deps.on_unanswered(u),
                Effect::Waiting(w) => self.deps.on_waiting(w),
                Effect::Dropped(d) => self.deps.on_dropped(d),
                Effect::Judge { id, seq, buffer, ended_turn } => {
                    let me = self.clone();
                    // The timer's handle is not kept: a judged reply is dropped by `live` when it is gone.
                    let _ = self.deps.set_timer(Box::new(move || me.judged(&id, seq, buffer, ended_turn)), self.config.grace_ms);
                }
            }
        }
    }

    fn finish(&self, st: &mut State, id: &str, seq: u64, buffer: &Buffer, session: &str, out: &mut Vec<Effect>) {
        let Some(p) = st.pending.iter().find(|p| p.client_message_id == id && p.seq == seq) else { return };
        let no_answer = p.dropped(DropReason::NoAnswer);
        let mut result = FollowupResult {
            card_id: p.card_id.clone(),
            client_message_id: Some(p.client_message_id.clone()),
            origin: p.origin.clone(),
            session_id: session.to_owned(),
            text: String::new(),
            stopped: false,
            error: None,
            overflow: false,
            new_cards: p.new_cards.clone(),
            replied_at: p.at,
            reply: p.reply.clone(),
        };
        let has_cards = !p.new_cards.is_empty();
        st.forget(id, seq);
        if buffer.stopped {
            result.stopped = true;
            result.error = buffer.error.clone();
            out.push(Effect::Deliver(result));
            return;
        }
        let text = buffer.text.trim_matches(js_space);
        // A turn that answered with a card and wrote nothing else still answered.
        if text.is_empty() && !has_cards && !self.config.deliver_empty {
            out.push(Effect::Dropped(no_answer));
            return;
        }
        result.text = text.to_owned();
        result.overflow = buffer.overflow;
        out.push(Effect::Deliver(result));
    }

    /// The one judgement of an unnamed reply: after the grace, it belongs to the turn that ended only if its own turn was not
    /// named meanwhile and nothing else has run since. Otherwise nothing is sent, and it waits (until it ages out) for a
    /// `turn_started` that names it.
    fn judge_later(p: &mut Pending, buffer: Buffer, ended_turn: Option<String>, out: &mut Vec<Effect>) {
        p.judged = true;
        p.collect = None;
        out.push(Effect::Judge { id: p.client_message_id.clone(), seq: p.seq, buffer, ended_turn });
    }

    /// A reply's own age-out timer fired: given up if it is still followed and old enough on the clock.
    fn expired(self: &Arc<Self>, id: &str, seq: u64) {
        let dropped = {
            let mut st = self.state.lock().unwrap();
            let Some(p) = st.find(id, seq) else { return };
            if self.deps.now() - p.at < self.config.max_age_ms {
                return;
            }
            // This is the timer firing: nothing left to cancel.
            p.cancel_expiry = None;
            let dropped = p.dropped(DropReason::Expired);
            st.forget(id, seq);
            dropped
        };
        self.deps.on_dropped(dropped);
    }

    fn judged(self: &Arc<Self>, id: &str, seq: u64, buffer: Buffer, ended_turn: Option<String>) {
        let mut out = Vec::new();
        {
            let mut st = self.state.lock().unwrap();
            let Some(p) = st.pending.iter().find(|p| p.client_message_id == id && p.seq == seq) else { return };
            if p.bound {
                return;
            }
            let session = p.session_id.clone();
            let same_turn = self.deps.turn_id(&session) == ended_turn && (p.delivered != Some(Delivery::Inserted) || p.turn_at_insert == ended_turn);
            if self.deps.is_idle(&session) && same_turn {
                self.finish(&mut st, id, seq, &buffer, &session, &mut out);
            } else if self.deps.wants_unanswered() {
                let (card_id, origin, at) = (p.card_id.clone(), p.origin.clone(), p.at);
                let dropped = p.dropped(DropReason::Unanswered);
                st.forget(id, seq);
                out.push(Effect::Unanswered(Unanswered { card_id, origin, session_id: session, replied_at: at }));
                out.push(Effect::Dropped(dropped));
            } else {
                // The reply keeps waiting for its own turn to be named (or to age out), but whoever shows it is told no
                // answer is coming from the turn that just ended.
                out.push(Effect::Dropped(p.dropped(DropReason::Unanswered)));
            }
        }
        self.run(out);
    }
}

impl FollowupTracker {
    pub fn new(deps: Arc<dyn Deps>, config: Config) -> FollowupTracker {
        FollowupTracker(Arc::new(Inner { deps, config, state: Mutex::new(State::default()) }))
    }

    /// The user's words are about to be sent to `session_id` under `client_message_id`. Registered before the send, so a
    /// turn named — or even ended — before the send returns is still theirs.
    pub fn expect(&self, input: Expect) -> FollowupHandle {
        let inner = &self.0;
        let mut out = Vec::new();
        let mut st = inner.state.lock().unwrap();
        st.prune(&*inner.deps, &inner.config, &mut out);
        let reply = input.reply.as_deref().map(|r| prefix(r.trim_matches(js_space), FOLLOWUP_REPLY_KEEP).to_owned()).filter(|r| !r.is_empty());
        let seq = st.next_seq;
        st.next_seq += 1;
        let p = Pending {
            seq,
            card_id: input.card_id,
            client_message_id: input.client_message_id.clone(),
            origin: input.origin,
            session_id: inner.deps.canonical(&input.session_id),
            // Gathered from the start of the send, in case the words open a turn before it returns.
            delivered: None,
            bound: false,
            collect: Some(Collected::new()),
            ended_before_attach: None,
            judged: false,
            turn_at_insert: None,
            at: inner.deps.now(),
            new_cards: Vec::new(),
            reply,
            cancel_expiry: None,
        };
        let waiting = Waiting { card_id: p.card_id.clone(), client_message_id: p.client_message_id.clone(), reply: p.reply.clone(), replied_at: p.at };
        // A Map keeps the first position of a key it sets again.
        match st.pending.iter().position(|q| q.client_message_id == p.client_message_id) {
            Some(at) => {
                if let Some(cancel) = std::mem::replace(&mut st.pending[at], p).cancel_expiry {
                    cancel();
                }
            }
            None => st.pending.push(p),
        }
        st.rewatch();
        // Aged out on a timer of its own, judged on the clock when it fires, not merely on firing.
        if inner.deps.wants_drops() {
            let (me, id) = (inner.clone(), input.client_message_id.clone());
            let cancel = inner.deps.set_timer(Box::new(move || me.expired(&id, seq)), inner.config.max_age_ms);
            if let Some(p) = st.find(&input.client_message_id, seq) {
                p.cancel_expiry = Some(cancel);
            }
        }
        out.push(Effect::Waiting(waiting));
        drop(st);
        inner.run(out);
        FollowupHandle { inner: inner.clone(), id: input.client_message_id, seq }
    }

    /// Every event a chat sends its browsers (`chatLifecycle` `stream`).
    pub fn on_stream(&self, session_id: &str, event: &Value) {
        let mut st = self.0.state.lock().unwrap();
        if st.pending.is_empty() || !event.is_object() {
            return;
        }
        let kind = event["type"].as_str();
        if kind == Some("turn_started") {
            if let Some(id) = event["clientMessageId"].as_str() {
                if let Some(p) = st.pending.iter_mut().find(|p| p.client_message_id == id) {
                    p.bound = true;
                    p.session_id = session_id.to_owned();
                    p.collect = Some(Collected::new());
                    st.rewatch();
                }
                return;
            }
        }
        if !st.watching(session_id) || truthy(&event["parentToolUseId"]) || !matches!(kind, Some("text" | "tool_use")) {
            return;
        }
        for p in st.pending.iter_mut().filter(|p| p.session_id == session_id) {
            let Some(c) = p.collect.as_mut() else { continue };
            if kind == Some("text") {
                if let Some(text) = event["content"].as_str() {
                    append(c, text);
                }
            } else {
                // A top-level tool call ends a block; the blocks are sorted out when the turn ends.
                c.blocks.push(String::new());
                c.saw_tool = true;
            }
        }
    }

    /// A chat's turn ended. A builtin answering a message typed into a running turn (`turn_still_running`) is not its end. A
    /// turn stopped or failed has no answer.
    pub fn on_turn_ended(&self, session_id: &str, how: TurnEnd) {
        let mut out = Vec::new();
        {
            let inner = &self.0;
            let mut st = inner.state.lock().unwrap();
            if how.turn_still_running || !st.watching(session_id) {
                return;
            }
            let stopped = how.outcome.clone().unwrap_or(Outcome::Done) != Outcome::Done;
            let ids: Vec<(String, u64)> = st.pending.iter().filter(|p| p.session_id == session_id).map(|p| (p.client_message_id.clone(), p.seq)).collect();
            for (id, seq) in ids {
                let Some(p) = st.find(&id, seq) else { continue };
                let buffer = if stopped {
                    Buffer { text: String::new(), overflow: false, stopped: true, error: how.error.clone().filter(|e| !e.is_empty()) }
                } else {
                    answer_of(p.collect.as_ref(), !p.new_cards.is_empty())
                };
                if p.bound {
                    inner.finish(&mut st, &id, seq, &buffer, session_id, &mut out);
                    continue;
                }
                // Queued behind this turn, or judged already against an earlier one: not this turn's.
                if p.delivered == Some(Delivery::Queued) || p.judged {
                    continue;
                }
                let turn = inner.deps.turn_id(session_id);
                let p = st.find(&id, seq).expect("still pending");
                if p.delivered.is_none() {
                    // Only the first end counts; a later one before the send returns is not theirs.
                    if p.ended_before_attach.is_none() {
                        p.ended_before_attach = Some((buffer, turn));
                    }
                    p.collect = None;
                } else {
                    Inner::judge_later(p, buffer, turn, &mut out);
                }
            }
        }
        self.0.run(out);
    }

    /// A card was made: one the replied-to manager made while answering goes with the answer. Only while the reply is
    /// gathering its turn, so a card a schedule's turn made before or after is never named as its.
    pub fn on_card_created(&self, card: &CardCandidate) {
        if !is_answer_card(card) {
            return;
        }
        let inner = &self.0;
        let mut st = inner.state.lock().unwrap();
        for (id, seq) in st.gathering_ids(&*inner.deps, card.session_id.as_deref()) {
            if let Some(p) = st.find(&id, seq) {
                p.new_cards.push(NewCard { id: card.id.clone(), title: card.title.clone() });
            }
        }
    }

    /// The replies a turn of this chat is answering right now — the same ones a card it makes would be counted for. A pure
    /// question, so its answer does not depend on whether the asker's listener runs before or after this tracker's own.
    pub fn answering(&self, session_id: Option<&str>) -> Vec<AnsweredReply> {
        let inner = &self.0;
        let mut st = inner.state.lock().unwrap();
        let ids = st.gathering_ids(&*inner.deps, session_id);
        ids.into_iter().filter_map(|(id, seq)| st.find(&id, seq).map(|p| AnsweredReply { origin: p.origin.clone(), replied_at: p.at })).collect()
    }

    /// The provider renamed the chat: the replies followed in it follow it.
    pub fn on_migrated(&self, old: &str, new: &str) {
        let mut st = self.0.state.lock().unwrap();
        if !st.watching(old) {
            return;
        }
        for p in st.pending.iter_mut().filter(|p| p.session_id == old) {
            p.session_id = new.to_owned();
        }
        st.rewatch();
    }

    /// Replies still waiting for their answer, for tests and the log.
    #[cfg(test)]
    pub fn size(&self) -> usize {
        self.0.state.lock().unwrap().pending.len()
    }

    pub fn clear(&self) {
        let mut st = self.0.state.lock().unwrap();
        st.pending.clear();
        st.rewatch();
    }
}

impl FollowupHandle {
    pub fn attach(&self, delivered: Option<Delivery>) {
        let mut out = Vec::new();
        {
            let mut st = self.inner.state.lock().unwrap();
            let deps = self.inner.deps.clone();
            let Some(p) = st.find(&self.id, self.seq) else { return };
            let delivered = delivered.unwrap_or(Delivery::Started);
            p.delivered = Some(delivered);
            if p.bound {
                return;
            }
            // Behind a running turn: nothing is theirs until the turn they open is named.
            if delivered == Delivery::Queued {
                p.collect = None;
                return;
            }
            // The turn the words went into ended before the send returned: that end was the first.
            if let Some((buffer, turn)) = p.ended_before_attach.clone() {
                if delivered == Delivery::Inserted {
                    p.turn_at_insert = turn.clone();
                }
                Inner::judge_later(p, buffer, turn, &mut out);
            } else if delivered == Delivery::Inserted {
                // Joined a running turn: the answer is what follows the words, not what came before them.
                p.collect = Some(Collected::new());
                p.turn_at_insert = deps.turn_id(&p.session_id);
            }
        }
        self.inner.run(out);
    }

    pub fn abandon(&self) {
        let dropped = {
            let mut st = self.inner.state.lock().unwrap();
            let Some(p) = st.find(&self.id, self.seq) else { return };
            let dropped = p.dropped(DropReason::Abandoned);
            st.forget(&self.id, self.seq);
            dropped
        };
        self.inner.deps.on_dropped(dropped);
    }
}

#[cfg(test)]
mod waiting_and_dropped_tests {
    use super::*;
    use crate::assistant::telegram::ports::{Delivery, Outcome};

    #[derive(Default)]
    struct Fake {
        t: Mutex<i64>,
        timers: Mutex<Vec<(i64, Option<Box<dyn FnOnce() + Send>>, Arc<std::sync::atomic::AtomicBool>)>>,
        waiting: Mutex<Vec<Waiting>>,
        dropped: Mutex<Vec<Dropped>>,
        delivered: Mutex<Vec<FollowupResult>>,
    }

    impl Deps for Fake {
        fn canonical(&self, s: &str) -> String {
            s.to_owned()
        }
        fn is_idle(&self, _: &str) -> bool {
            true
        }
        fn turn_id(&self, _: &str) -> Option<String> {
            None
        }
        fn now(&self) -> i64 {
            *self.t.lock().unwrap()
        }
        fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel {
            let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
            self.timers.lock().unwrap().push((self.now() + ms, Some(f), live.clone()));
            Box::new(move || live.store(false, std::sync::atomic::Ordering::SeqCst))
        }
        fn deliver(&self, r: FollowupResult) {
            self.delivered.lock().unwrap().push(r);
        }
        fn on_waiting(&self, w: Waiting) {
            self.waiting.lock().unwrap().push(w);
        }
        fn on_dropped(&self, d: Dropped) {
            self.dropped.lock().unwrap().push(d);
        }
        fn wants_drops(&self) -> bool {
            true
        }
    }

    impl Fake {
        /// Moves the clock and fires every live timer that is due.
        fn advance(&self, to: i64) {
            *self.t.lock().unwrap() = to;
            let due: Vec<Box<dyn FnOnce() + Send>> = self
                .timers
                .lock()
                .unwrap()
                .iter_mut()
                .filter(|(at, f, live)| *at <= to && f.is_some() && live.load(std::sync::atomic::Ordering::SeqCst))
                .map(|(_, f, _)| f.take().unwrap())
                .collect();
            for f in due {
                f();
            }
        }
        fn reasons(&self) -> Vec<(String, DropReason)> {
            self.dropped.lock().unwrap().iter().map(|d| (d.client_message_id.clone(), d.why)).collect()
        }
    }

    fn expect(t: &FollowupTracker, id: &str, words: Option<&str>) -> FollowupHandle {
        t.expect(Expect { card_id: "c1".into(), client_message_id: id.into(), origin: Origin::Ppm, session_id: "S".into(), reply: words.map(str::to_owned) })
    }

    #[test]
    fn a_reply_is_shown_as_it_is_sent_and_its_answer_names_its_round() {
        let fake = Arc::new(Fake::default());
        let t = FollowupTracker::new(fake.clone(), Config::default());
        let h = expect(&t, "m1", Some("  go ahead  "));
        assert_eq!(*fake.waiting.lock().unwrap(), [Waiting { card_id: "c1".into(), client_message_id: "m1".into(), reply: Some("go ahead".into()), replied_at: 0 }]);
        h.attach(Some(Delivery::Started));
        t.on_stream("S", &json!({"type": "turn_started", "clientMessageId": "m1"}));
        t.on_stream("S", &json!({"type": "text", "content": "Done."}));
        t.on_turn_ended("S", TurnEnd { outcome: Some(Outcome::Done), ..TurnEnd::default() });
        let delivered = fake.delivered.lock().unwrap();
        assert_eq!(delivered[0].client_message_id.as_deref(), Some("m1"));
        assert!(fake.dropped.lock().unwrap().is_empty());
    }

    #[test]
    fn no_answer_is_reported_for_a_failed_send_a_silent_turn_and_an_old_reply() {
        let fake = Arc::new(Fake::default());
        let t = FollowupTracker::new(fake.clone(), Config::default());

        expect(&t, "lost", Some("words")).abandon();

        let h = expect(&t, "silent", Some("words"));
        h.attach(Some(Delivery::Started));
        t.on_stream("S", &json!({"type": "turn_started", "clientMessageId": "silent"}));
        t.on_turn_ended("S", TurnEnd { outcome: Some(Outcome::Done), ..TurnEnd::default() });

        expect(&t, "old", Some("words")).attach(Some(Delivery::Queued));
        fake.advance(FOLLOWUP_MAX_AGE_MS - 1);
        assert_eq!(t.size(), 1, "not old enough yet");
        fake.advance(FOLLOWUP_MAX_AGE_MS);
        assert_eq!(t.size(), 0);
        assert_eq!(
            fake.reasons(),
            [("lost".to_owned(), DropReason::Abandoned), ("silent".to_owned(), DropReason::NoAnswer), ("old".to_owned(), DropReason::Expired)]
        );
        // A forgotten reply's timer was cancelled: nothing more fires for it.
        fake.advance(FOLLOWUP_MAX_AGE_MS * 3);
        assert_eq!(fake.dropped.lock().unwrap().len(), 3);
    }
}
