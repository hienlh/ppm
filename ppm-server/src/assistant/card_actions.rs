//! What the user can do to a card: answer a manager chat's approval or question it mirrors, give an OK on a
//! needs-decision card, press one of its choices, or reply in their own words (TS `assistant-card-actions.ts` and
//! `card-reply-actions.ts`). Each checks the card's kind and status on the server and acts only on the exact request the
//! card mirrors. The first answer on any surface wins; a later one learns the card is already answered, and when.
//!
//! - **OK** is an approval. It is offered only where the whole decision is shown and nothing hidden (`card_ok.rs`), names
//!   the exact draft by its hash, and is compare-and-set on the card: the first OK forwards once.
//! - **A choice** works the same on a card that offers several: the button names one option by its id, the server looks
//!   that option up on the stored card and forwards its id and label.
//! - **A reply** goes word for word to the card's manager chat. A card that no longer waits, or is older than a day,
//!   asks first. The card is marked answered before the words leave, so a second surface cannot forward too; if the
//!   forward fails, the card is opened again and the error said.
//!
//! The card store, the clock and the forward are injected, so a test replays the pinned TS scenarios against fakes.
use super::card_images::{validate_reply_images, ValidImage};
use super::card_ok::{card_ok_offered, OK_CARD_KINDS};
use super::telegram::card_format::{js_space, units};
use super::telegram::document_kind::{display_file_name, is_file_kind_label};
use super::telegram::documents::{is_stored_telegram_file_path, SentFile};
use super::telegram::ports::BoxFut;
use serde_json::{json, Map, Value};

/// A reply to a card older than this (or no longer open) is sent only after the user confirms.
pub const STALE_REPLY_MS: i64 = 24 * 60 * 60_000;
/// The longest reply to a card PPM forwards word for word.
pub const CARD_REPLY_MAX_CHARS: usize = 8000;
/// A browser's recorder stops a beat after the limit; anything longer was not recorded by PPM.
const VOICE_DURATION_SLACK_SEC: f64 = 5.0;
pub const VOICE_MAX_SECONDS: f64 = 120.0;
const ANSWERABLE_CARD_KINDS: [&str; 2] = ["approval", "question"];
/// Kinds whose reply goes to the card's manager chat; any other card's reply goes to the Assistant.
const MANAGER_REPLY_CARD_KINDS: [&str; 6] = ["needs_decision", "urgent", "approval", "question", "done", "failed"];
/// Why a card whose pressed answer never left waits again; the note sends it out once more.
pub const PRESS_NOT_SENT_NOTE: &str = "Your answer was not sent to the manager chat. Press it again, or reply.";

/// Who sent the words, for the trace: a device in PPM or a Telegram chat.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Actor {
    /// `ppm` or `telegram`.
    pub channel: String,
    pub device_id: Option<String>,
    /// The PPM browser tab the user answered from (`?clientId=`): where `open_for_user` opens.
    pub client_id: Option<String>,
    pub fetch_site: Option<String>,
    pub telegram_chat_id: Option<String>,
    /// The card's message in that Telegram chat the user replied to.
    pub telegram_reply_to: Option<i64>,
    /// The user's own message in that chat (the reply itself).
    pub telegram_message_id: Option<i64>,
}

impl Actor {
    pub fn ppm() -> Self {
        Self { channel: "ppm".into(), ..Self::default() }
    }
    pub fn telegram(chat: &str) -> Self {
        Self { channel: "telegram".into(), telegram_chat_id: Some(chat.into()), ..Self::default() }
    }
    fn where_(&self) -> &'static str {
        where_(&self.channel)
    }
}

/// How the words went in, and what the forward must carry beside them.
#[derive(Clone, Debug, Default)]
pub struct How {
    pub actor: Actor,
    pub ok: bool,
    /// The choice the user pressed on a card that offered several (never with `ok`).
    pub choice: Option<(String, String)>,
    pub draft_sha256: Option<String>,
    pub draft_to: Option<String>,
    /// The words answer the request the manager chat waits on (a reply to an approval or question card).
    pub supersede: bool,
    /// The manager's answer to these words goes back here once its turn ends (a reply, not an OK).
    pub follow_up: Option<Value>,
    /// Images sent with a reply, already checked; written to disk only by the forward.
    pub images: Vec<ValidImage>,
    /// The words were a voice message, the text its transcript: `{path, durationSec}`.
    pub voice: Option<Value>,
    /// Files sent with a Telegram reply, already saved by the bridge (see `DeliverWords::files`).
    pub files: Vec<SentFile>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Forwarded {
    /// `delivered` is how the words went in (`queued`: behind the running turn, in that process's memory until the next
    /// turn opens with them, under `client_message_id`).
    Manager { project_name: String, session_id: String, delivered: Option<String>, client_message_id: Option<String> },
    Assistant,
    Failed(String),
}

/// A card change that was refused, with what the caller needs to say why.
#[derive(Clone, Debug, PartialEq)]
pub struct Fail {
    pub status: u16,
    pub error: String,
    pub card: Option<Value>,
    pub question: Option<String>,
}

fn fail(status: u16, error: impl Into<String>) -> Fail {
    Fail { status, error: error.into(), card: None, question: None }
}

/// What a compare-and-set did: whether this caller changed the card, and the card as it is now.
pub struct Transition {
    pub ok: bool,
    pub card: Option<Value>,
}

pub trait Cards: Send + Sync {
    fn get(&self, id: &str) -> BoxFut<Option<Value>>;
    /// Moves an open card to `to`; the second caller gets `ok: false` and the card as it is.
    fn transition(&self, id: &str, to: &'static str, answer: Option<Value>) -> BoxFut<Transition>;
    /// Puts a card this caller just answered back to open (only from `answered`).
    fn reopen(&self, id: &str, note: Option<&str>) -> BoxFut<bool>;
    /// Adds to the answer of a card still answered (how its words were delivered).
    fn amend_answer(&self, id: &str, patch: Value) -> BoxFut<bool>;
    /// Brings back a card its author withdrew: only from `dismissed`, only when it was withdrawn, compare-and-set.
    fn restore(&self, id: &str) -> BoxFut<Transition>;
}

pub trait Env: Send + Sync {
    fn now(&self) -> i64;
    /// The user's time zone (Settings), for the times the user is told.
    fn zone(&self) -> Option<String>;
    /// Whether a turn already opened with the words sent under this id (they were taken in).
    fn turn_started(&self, _client_message_id: &str) -> bool {
        false
    }
    /// PPM's uploads folder, where the Telegram bridge saves the files a reply may name; none: no file is accepted.
    fn uploads(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// The user answered the chat's card from this PPM tab (its id, when it sent one): where that chat's `open_for_user`
    /// opens next. Nothing where devices are not recorded.
    fn answered_from(&self, _session_id: &str, _client_id: Option<&str>) {}
}

pub trait Forward: Send + Sync {
    fn forward(&self, card: &Value, text: &str, how: How) -> BoxFut<Forwarded>;
    /// Whether this process can wake a manager for the handed-off work checker's card.
    fn has_checker_wake(&self) -> bool {
        false
    }
    /// An OK on a card the checker raised: its findings go to the manager as a wake the user asked for, in place of a
    /// bare "OK" the manager could not place. Only called when `has_checker_wake` said yes.
    fn wake_for_checker(&self, _card: &Value, _actor: &Actor) -> Option<BoxFut<Forwarded>> {
        None
    }
}

/// What the chats said to an answer sent to one of their requests.
pub trait Chats: Send + Sync {
    /// `None` when chats are not available in this process; `Some("answered")` once the provider
    /// actually received the decision, `Some("failed")` on delivery failure (card stays open),
    /// or `Some("stale")` when nothing waits on that request any more.
    fn answer_approval(&self, session_id: &str, request_id: &str, answer: &Value, by: &'static str) -> BoxFut<Option<String>>;
}

fn is_object_str(v: &Value, key: &str) -> bool {
    v[key].as_str().is_some_and(|s| !s.is_empty())
}

fn where_(channel: &str) -> &'static str {
    match channel {
        "telegram" => "on Telegram",
        "chat" => "in the manager chat",
        _ => "in PPM",
    }
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sept", "Oct", "Nov", "Dec"];

fn zoned(ms: i64, zone: Option<&str>) -> jiff::Zoned {
    let tz = zone.and_then(|z| jiff::tz::TimeZone::get(z).ok()).unwrap_or_else(jiff::tz::TimeZone::system);
    jiff::Timestamp::from_millisecond(ms).unwrap_or(jiff::Timestamp::UNIX_EPOCH).to_zoned(tz)
}

/// "14:02" today, "9 Nov 14:02" another day, in the user's zone.
pub fn card_time_text(ms: i64, now: i64, zone: Option<&str>) -> String {
    let (at, today) = (zoned(ms, zone), zoned(now, zone));
    let time = format!("{:02}:{:02}", at.hour(), at.minute());
    if at.date() == today.date() {
        time
    } else {
        format!("{} {} {time}", at.day(), MONTHS[(at.month() - 1) as usize])
    }
}

fn withdrawal(card: &Value) -> Option<&Value> {
    (card["status"] == "dismissed").then(|| &card["answer"]["withdrawn"]).filter(|w| w.is_object())
}

/// "Already answered on Telegram at 22:41": what a second answer is told.
pub fn already_answered_text(card: &Value, now: i64, zone: Option<&str>) -> String {
    if let Some(w) = withdrawal(card) {
        if w["supersededBy"].is_object() {
            return format!("This card was replaced by \"{}\"; answer that one.", w["supersededBy"]["title"].as_str().unwrap_or(""));
        }
        return format!("This card was withdrawn at {}: {}", card_time_text(card["answer"]["at"].as_i64().unwrap_or(0), now, zone), w["reason"].as_str().unwrap_or(""));
    }
    let answer = &card["answer"];
    if answer.is_null() {
        return "This card is no longer waiting.".into();
    }
    format!("Already answered {} at {}.", where_(answer["channel"].as_str().unwrap_or("")), card_time_text(answer["at"].as_i64().unwrap_or(0), now, zone))
}

/// The question a reply to a stale card asks before anything is sent.
pub fn stale_question(card: &Value, now: i64, zone: Option<&str>) -> String {
    if let Some(w) = withdrawal(card) {
        let at = card_time_text(card["answer"]["at"].as_i64().unwrap_or(0), now, zone);
        return if w["supersededBy"].is_object() {
            format!("This card was replaced by \"{}\" at {at} — send to its manager anyway?", w["supersededBy"]["title"].as_str().unwrap_or(""))
        } else {
            format!("The manager withdrew this card at {at} ({}) — send anyway?", w["reason"].as_str().unwrap_or(""))
        };
    }
    if card["status"] != "open" {
        let at = card["answer"]["at"].as_i64().or_else(|| card["updatedAt"].as_i64()).unwrap_or(0);
        return format!("This card was {} at {} — send anyway?", if card["status"] == "answered" { "answered" } else { "closed" }, card_time_text(at, now, zone));
    }
    format!("This card is from {} — send anyway?", card_time_text(card["createdAt"].as_i64().unwrap_or(0), now, zone))
}

/// Whether a reply to this card goes to a manager chat rather than to the Assistant.
pub fn replies_to_manager(card: &Value) -> bool {
    card["kind"].as_str().is_some_and(|k| MANAGER_REPLY_CARD_KINDS.contains(&k)) && is_object_str(card, "sessionId")
}

/// An Overnight card PPM itself asks (ppm/162: the evening card, a level or dangerous-list change): no manager chat
/// takes the answer, PPM reads the pressed choice from the card. Only its choices can be pressed; there are no words
/// to forward.
pub fn overnight_pressable(card: &Value) -> bool {
    card["kind"] == "needs_decision"
        && card["payload"]["overnight"].is_object()
        && !is_object_str(card, "sessionId")
        && card["payload"]["options"].as_array().is_some_and(|o| !o.is_empty())
}

/// The Telegram chat or the PPM card the manager's answer to a reply goes back to; an OK gets none.
pub fn followup_origin(actor: &Actor) -> Option<Value> {
    if actor.channel == "ppm" {
        return Some(json!({"channel":"ppm"}));
    }
    let chat = actor.telegram_chat_id.as_ref()?;
    let mut origin = json!({"channel":"telegram","chatId":chat});
    if let Some(reply_to) = actor.telegram_reply_to {
        origin["replyTo"] = json!(reply_to);
    }
    if let Some(message) = actor.telegram_message_id {
        origin["messageId"] = json!(message);
    }
    Some(origin)
}

/// A card answered (or closed) before this answer: it is told who answered, and nothing is sent.
fn already_answered(card: Value, now: i64, zone: Option<&str>) -> Fail {
    Fail { status: 409, error: "already_answered".into(), question: Some(already_answered_text(&card, now, zone)), card: Some(card) }
}

// ── The answer a chat's approval or question card takes ──────────────────────────────────────────────────────────────

/// A card action that changed the card: the card now, and whether nothing waited on its request any more (`stale`).
pub struct Changed {
    pub card: Value,
    pub stale: bool,
}

fn answer_in_ppm_error(why: &str) -> &'static str {
    match why {
        "db_execute" | "vault" => "Answer this in the chat in PPM: it needs a password typed there.",
        "design" => "Answer this in the design in PPM: a Design chat is answered where its canvas is.",
        "review_in_ppm" => "Allow this in the chat in PPM, where the whole script is shown; it can be denied there too.",
        _ => "Sign in from the chat in PPM, or skip the card.",
    }
}

fn answer_list(v: &Value) -> Vec<String> {
    let list: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        Value::Null => vec![],
        other => vec![other],
    };
    list.into_iter().filter_map(|a| a.as_str()).filter(|a| !a.trim_matches(js_space).is_empty()).map(str::to_owned).collect()
}

/// Why `raw` is not a valid answer to `questions`, or `None` when it is (every question answered, with `require_all`).
pub fn answers_by_id_error(questions: &[Value], raw: &Value, require_all: bool) -> Option<String> {
    let Some(map) = raw.as_object() else { return Some("Answers must be an object of question id → list of answers.".into()) };
    let ids = || questions.iter().map(|q| q["id"].as_str().unwrap_or("")).collect::<Vec<_>>().join(", ");
    for (id, value) in map {
        let Some(q) = questions.iter().find(|q| q["id"] == *id) else {
            return Some(format!("\"{id}\" is not a question on this card (ids: {}).", if questions.is_empty() { "none".to_owned() } else { ids() }));
        };
        let list = value.as_array().filter(|a| a.iter().all(|x| x.as_str().is_some_and(|s| !s.trim_matches(js_space).is_empty())));
        let Some(list) = list else { return Some(format!("The answer to \"{id}\" must be a list of non-empty strings.")) };
        if q["multiSelect"] != true && list.len() > 1 {
            return Some(format!("\"{id}\" takes one answer, not {}.", list.len()));
        }
        if q["allowsFreeText"] != true {
            let labels: Vec<&str> = q["options"].as_array().map_or(vec![], |o| o.iter().map(|x| x["label"].as_str().unwrap_or("")).collect());
            if let Some(bad) = list.iter().filter_map(|a| a.as_str()).find(|a| !labels.contains(a)) {
                return Some(format!("\"{bad}\" is not an option of \"{id}\" (options: {}).", labels.join(", ")));
            }
        }
    }
    if require_all {
        let missing: Vec<&str> = questions.iter().filter(|q| answer_list(&raw[q["id"].as_str().unwrap_or("")]).is_empty()).map(|q| q["id"].as_str().unwrap_or("")).collect();
        if !missing.is_empty() {
            return Some(format!("Every question needs an answer; missing: {}.", missing.join(", ")));
        }
    }
    None
}

async fn open_card<C: Cards>(cards: &C, id: &str) -> Result<Value, Fail> {
    let Some(card) = cards.get(id).await else { return Err(fail(404, "No such card")) };
    if card["status"] != "open" {
        return Err(Fail { status: 409, error: "already_answered".into(), card: Some(card), question: None });
    }
    Ok(card)
}

/// Answers an approval or question card by answering the request in the chat it mirrors.
pub async fn answer_card<C: Cards, E: Env, H: Chats>(id: &str, body: &Value, cards: &C, env: &E, chats: &H) -> Result<Changed, Fail> {
    let card = open_card(cards, id).await?;
    let kind = card["kind"].as_str().unwrap_or("");
    if !ANSWERABLE_CARD_KINDS.contains(&kind) {
        return Err(fail(400, "This card is not answered here"));
    }
    let empty = Value::Null;
    let b = if body.is_object() { body } else { &empty };
    let decision = b.get("decision");
    if decision.is_some_and(|d| d != "allow" && d != "deny") {
        return Err(fail(400, "decision must be allow or deny"));
    }
    let payload = &card["payload"];
    let (Some(request_id), Some(session_id)) = (payload["requestId"].as_str().filter(|r| !r.is_empty()), card["sessionId"].as_str().filter(|s| !s.is_empty())) else {
        return Err(fail(400, "This card mirrors no request"));
    };
    // A password typed into PPM is the only answer: never Allow, and never a Deny from here either.
    if let Some(why) = payload["answerInPpm"].as_str() {
        return Err(fail(400, answer_in_ppm_error(why)));
    }
    // Not in front of its chat yet: the chat's provider has not even been asked for it.
    if payload["queued"] == true {
        return Err(fail(409, "This request waits behind another card of the chat: answer that one first."));
    }
    let answer = if kind == "approval" {
        let Some(decision) = decision.and_then(Value::as_str) else { return Err(fail(400, "decision is required")) };
        // The same bar as Telegram: Allow only where the whole request is on the card.
        if decision == "allow" && payload["deciding"]["complete"] != true {
            return Err(fail(400, format!("This request is not shown in full here; open the {} to answer it.", if payload["chat"].is_object() { "chat" } else { "manager chat" })));
        }
        // "Allow, and approve this kind next time": only on a card that offers it, and only with Allow.
        let remember = b["remember"] == true && decision == "allow" && !payload["remember"].is_null();
        let mut answer = json!({"approved": decision == "allow"});
        if remember {
            answer["remember"] = json!(true);
        }
        answer
    } else if decision.is_some_and(|d| d == "deny") {
        json!({"approved": false})
    } else {
        let questions = payload["questions"].as_array().cloned().unwrap_or_default();
        if let Some(invalid) = answers_by_id_error(&questions, &b["answersById"], true) {
            return Err(fail(400, invalid));
        }
        json!({"approved": true, "answersById": b["answersById"]})
    };
    let Some(outcome) = chats.answer_approval(session_id, request_id, &answer, "assistant_card").await else {
        return Err(fail(503, "Chats are not available in this PPM process"));
    };
    let at = env.now();
    let conflict = |moved: Transition| Fail { status: 409, error: "already_answered".into(), card: moved.card, question: None };
    if outcome == "answered" {
        // The chat whose card this is (a manager's own card names the manager; a mirror, its own chat).
        env.answered_from(session_id, crate::assistant::open_for_user::client_id_from(b["clientId"].as_str()).as_deref());
        let moved = cards.transition(id, "answered", Some(json!({"by":"user","channel":"ppm","at":at,"approved":answer["approved"]}))).await;
        return match moved {
            Transition { ok: true, card: Some(card) } => Ok(Changed { card, stale: false }),
            // A live chat's actor writes the answer itself before it releases the request (it owns that durable
            // success, even if this caller is gone by then); nothing else can answer the card while this caller held the
            // request, so an answered card here is this answer.
            Transition { card: Some(card), .. }
                if card["status"] == "answered" && card["answer"]["approved"] == answer["approved"] =>
            {
                Ok(Changed { card, stale: false })
            }
            moved => Err(conflict(moved)),
        };
    }
    if outcome == "answered_elsewhere" {
        // The provider took another caller's decision and its card is stored: this answer never ran.
        return Err(conflict(Transition { ok: false, card: cards.get(id).await }));
    }
    if outcome == "busy" {
        // Another caller's answer is currently queued or being written to the provider.
        // Never mark the DB card stale/resolved: the in-flight winner may still fail.
        let latest = cards.get(id).await;
        // The winner's actor writes the card's durable answer before it releases the request: a card no longer open is
        // already answered, whatever the claim still says.
        if let Some(card) = latest.as_ref().filter(|c| c["status"] != "open") {
            return Err(Fail { status: 409, error: "already_answered".into(), card: Some(card.clone()), question: None });
        }
        return Err(Fail {
            status: 409,
            error: "approval_in_progress".into(),
            card: latest,
            question: None,
        });
    }
    if outcome == "failed" {
        // Provider write failed, timed out, or the session was deleted/closed before completion:
        // keep the DB card open and emit no card-change event.
        return Err(fail(502, "Could not deliver the answer to the chat; the card is still open."));
    }
    // Definitive stale: nothing waits on that request any more: the card says so, and nothing ran.
    let moved = cards.transition(id, "resolved", Some(json!({"by":"ppm","channel":"ppm","at":at,"note":"No longer waiting"}))).await;
    match moved {
        Transition { ok: true, card: Some(card) } => Ok(Changed { card, stale: true }),
        moved => Err(conflict(moved)),
    }
}

/// The user dismissing a report, a decision they will not answer, or an MCP sign-in card.
pub async fn dismiss_card<C: Cards, E: Env>(id: &str, cards: &C, env: &E) -> Result<Changed, Fail> {
    let card = open_card(cards, id).await?;
    if !super::mcp_sign_in_card::card_dismissable(&card) {
        return Err(fail(400, "This card cannot be dismissed"));
    }
    let mut answer = json!({"by":"user","channel":"ppm","at":env.now()});
    // A sign-in card holds no chat up: skipping it leaves its chats going on without the server.
    if super::mcp_sign_in_card::is_mcp_sign_in_card(&card) {
        if let Some(server) = card["payload"]["mcpServer"].as_str().filter(|s| !s.is_empty()) {
            answer["note"] = json!(format!("Skipped: the chats go on without {server}"));
        }
    }
    match cards.transition(id, "dismissed", Some(answer)).await {
        Transition { ok: true, card: Some(card) } => Ok(Changed { card, stale: false }),
        moved => Err(Fail { status: 409, error: "already_answered".into(), card: moved.card, question: None }),
    }
}

/// Brings back a card its author withdrew: the user's Restore, from PPM. A card the user dismissed themselves, or one that
/// waits already, is refused.
pub async fn restore_card<C: Cards>(id: &str, cards: &C) -> Result<Changed, Fail> {
    let Some(card) = cards.get(id).await else { return Err(fail(404, "No such card")) };
    if card["status"] != "dismissed" || !super::card_store::truthy(&card["answer"]["withdrawn"]) {
        return Err(Fail { status: 409, error: "This card was not withdrawn".into(), card: Some(card), question: None });
    }
    match cards.restore(id).await {
        Transition { ok: true, card: Some(card) } => Ok(Changed { card, stale: false }),
        moved => Err(Fail { status: 409, error: "This card changed meanwhile".into(), card: moved.card, question: None }),
    }
}

// ── OK, a choice, a reply ───────────────────────────────────────────────────────────────────────────────────────────

/// A card answered by a press or a reply: the card now, where the words went, and the project when it was a manager.
pub struct Sent {
    pub card: Value,
    pub to: &'static str,
    pub project_name: Option<String>,
}

fn sha256_ok(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The checks a pressed answer (OK or a choice) shares: a card that takes one, open, shown whole.
fn press_refusal(card: &Value, now: i64, zone: Option<&str>, what: &str) -> Result<(), Fail> {
    if !OK_CARD_KINDS.contains(&card["kind"].as_str().unwrap_or("")) {
        return Err(fail(400, format!("This card does not take {what}")));
    }
    if card["status"] != "open" {
        return Err(already_answered(card.clone(), now, zone));
    }
    if !card_ok_offered(card) {
        return Err(fail(400, "This card is not shown in full here; open the manager chat to decide."));
    }
    Ok(())
}

/// How the words went in, on the card this caller answered. Words that started or joined a turn reached the model; words
/// queued behind the running turn live only in that chat's queue until the next turn opens with them, so the card stays
/// `pending` until the reconciler sees that turn start, or opens the card again if it never does.
async fn record_delivery<C: Cards, E: Env>(cards: &C, env: &E, id: &str, forwarded: &Forwarded) {
    let Forwarded::Manager { session_id, delivered, client_message_id, .. } = forwarded else {
        cards.amend_answer(id, json!({"delivery":"delivered"})).await;
        return;
    };
    match client_message_id {
        Some(client) if delivered.as_deref() == Some("queued") && !env.turn_started(client) => {
            cards.amend_answer(id, json!({"delivery":"pending","clientMessageId":client,"deliveredTo":session_id})).await;
        }
        _ => {
            cards.amend_answer(id, json!({"delivery":"delivered","deliveredTo":session_id})).await;
        }
    }
}

fn sent_of(card: Value, forwarded: Forwarded) -> Sent {
    match forwarded {
        Forwarded::Manager { project_name, .. } => Sent { card, to: "manager", project_name: Some(project_name) },
        _ => Sent { card, to: "assistant", project_name: None },
    }
}

enum Via {
    Forward,
    Checker,
}

/// Marks the card answered, then forwards the pressed answer. Compare-and-set: of two surfaces pressing at once only the
/// first forwards. A forward that fails opens the card again with a note: every copy lost its buttons when the card was
/// answered, and the note is what sends the card out again with fresh ones and says why in PPM.
async fn answer_by_press<C: Cards, E: Env, F: Forward>(
    card: &Value, answer: Value, text: &str, how: How, via: Via, cards: &C, env: &E, forward: &F,
) -> Result<Sent, Fail> {
    if !replies_to_manager(card) {
        return Err(fail(400, "This card has no manager chat"));
    }
    let id = card["id"].as_str().unwrap_or("");
    let mut stored = Map::new();
    stored.insert("by".into(), json!("user"));
    stored.insert("channel".into(), json!(how.actor.channel));
    stored.insert("at".into(), json!(env.now()));
    stored.extend(answer.as_object().cloned().unwrap_or_default());
    stored.insert("delivery".into(), json!("pending"));
    let moved = cards.transition(id, "answered", Some(Value::Object(stored))).await;
    let answered = match moved {
        Transition { ok: true, card: Some(answered) } => answered,
        other => return Err(already_answered(other.card.unwrap_or_else(|| card.clone()), env.now(), env.zone().as_deref())),
    };
    let wake = match via {
        Via::Checker => forward.wake_for_checker(card, &how.actor),
        Via::Forward => None,
    };
    let forwarded = match wake {
        Some(wake) => wake.await,
        None => forward.forward(card, text, how).await,
    };
    if let Forwarded::Failed(error) = &forwarded {
        cards.reopen(id, Some(PRESS_NOT_SENT_NOTE)).await;
        let current = cards.get(id).await;
        return Err(Fail { status: 502, error: format!("Not sent: {error}"), card: current, question: None });
    }
    record_delivery(cards, env, id, &forwarded).await;
    Ok(sent_of(answered, forwarded))
}

/// The words forwarded for a choice: what the user said by pressing its button.
pub fn choice_text(label: &str) -> String {
    format!("I choose: {label}")
}

/// The user's OK on a needs-decision card.
pub async fn ok_card<C: Cards, E: Env, F: Forward>(id: &str, body: &Value, actor: Actor, cards: &C, env: &E, forward: &F) -> Result<Sent, Fail> {
    let zone = env.zone();
    let Some(card) = cards.get(id).await else { return Err(fail(404, "No such card")) };
    press_refusal(&card, env.now(), zone.as_deref(), "an OK")?;
    if card["payload"]["options"].as_array().is_some_and(|o| !o.is_empty()) {
        return Err(fail(400, "This card asks you to pick one of its choices, not for an OK."));
    }
    let draft = &card["payload"]["draft"];
    let has_draft = draft.is_object();
    let sent = body.get("draftSha256").filter(|v| !v.is_null());
    let matches = if has_draft { sent.is_some_and(|s| *s == draft["sha256"]) } else { sent.is_none() };
    if !matches {
        return Err(fail(409, "The draft is not the one this OK was given for; look at the card again."));
    }
    if has_draft && !sha256_ok(draft["sha256"].as_str().unwrap_or("")) {
        return Err(fail(400, "This card's draft has no valid hash"));
    }
    let how = How {
        actor: actor.clone(),
        ok: true,
        draft_sha256: has_draft.then(|| draft["sha256"].as_str().unwrap_or("").to_owned()),
        draft_to: has_draft.then(|| draft["to"].as_str().unwrap_or("").to_owned()),
        ..How::default()
    };
    let note = format!("OK given {}", actor.where_());
    // The checker's card asks "tell the manager about this now?": the OK sends the findings it shows.
    let checker = !has_draft && crate::tasks::child_check::findings::is_checker_card(&card);
    let via = if checker && forward.has_checker_wake() { Via::Checker } else { Via::Forward };
    answer_by_press(&card, json!({"ok":true,"note":note}), "OK", how, via, cards, env, forward).await
}

/// The user pressed one of the card's choices. `optionId` names it; the label forwarded is the stored card's, never one
/// the caller sent, so a press can only pick what the card offered.
pub async fn choose_card_option<C: Cards, E: Env, F: Forward>(id: &str, body: &Value, actor: Actor, cards: &C, env: &E, forward: &F) -> Result<Sent, Fail> {
    let zone = env.zone();
    let Some(card) = cards.get(id).await else { return Err(fail(404, "No such card")) };
    press_refusal(&card, env.now(), zone.as_deref(), "a choice")?;
    let options = card["payload"]["options"].as_array().cloned().unwrap_or_default();
    if options.is_empty() {
        return Err(fail(400, "This card offers no choices."));
    }
    let Some(option_id) = body["optionId"].as_str() else { return Err(fail(400, "optionId is required")) };
    let Some(option) = options.iter().find(|o| o["id"] == option_id) else { return Err(fail(400, "That is not one of this card's choices.")) };
    let label = option["label"].as_str().unwrap_or("").to_owned();
    if overnight_pressable(&card) {
        return answer_overnight(&card, option_id, &label, &actor, cards, env).await;
    }
    let how = How { actor: actor.clone(), choice: Some((option_id.to_owned(), label.clone())), ..How::default() };
    let answer = json!({"choice":{"id":option_id,"label":label},"note":format!("Chose \"{label}\" {}", actor.where_())});
    answer_by_press(&card, answer, &choice_text(&label), how, Via::Forward, cards, env, forward).await
}

/// Stores the pressed choice on an Overnight card, with where the press came from: PPM reads it from the card
/// (`overnight::night`, `overnight::raise`) and decides by the channel whether a person pressed it.
async fn answer_overnight<C: Cards, E: Env>(card: &Value, option_id: &str, label: &str, actor: &Actor, cards: &C, env: &E) -> Result<Sent, Fail> {
    let id = card["id"].as_str().unwrap_or("");
    let mut answer = json!({"by":"user","channel":actor.channel,"at":env.now(),"choice":{"id":option_id,"label":label},
        "note":format!("Chose \"{label}\" {}", actor.where_())});
    if let Some(f) = &actor.fetch_site {
        answer["fetchSite"] = json!(f);
    }
    if let Some(c) = &actor.client_id {
        answer["clientId"] = json!(c);
    }
    if let Some(t) = &actor.telegram_chat_id {
        answer["telegramChatId"] = json!(t);
    }
    match cards.transition(id, "answered", Some(answer)).await {
        Transition { ok: true, card: Some(answered) } => Ok(Sent { card: answered, to: "ppm", project_name: None }),
        other => Err(already_answered(other.card.unwrap_or_else(|| card.clone()), env.now(), env.zone().as_deref())),
    }
}

/// A reply's `voice`: `Ok(None)` when there is none, `Err` when it is not acceptable. Two sources may claim a reply
/// was spoken, each with its own proof:
/// - the Telegram bridge, which downloaded the voice message and stored its audio itself;
/// - PPM's own screen, only with the receipt `POST /chat/upload` handed out for that very recording
///   (`basic::chat_misc::verify_voice_upload_receipt`) and a length no longer than PPM records.
fn spoken_words(raw: Option<&Value>, actor: &Actor) -> Result<Option<Value>, ()> {
    let Some(raw) = raw else { return Ok(None) };
    let (Some(path), Some(duration)) = (raw["path"].as_str(), raw["durationSec"].as_f64()) else { return Err(()) };
    if !raw.is_object() || !is_stored_voice_path(path) || !duration.is_finite() || duration < 0.0 {
        return Err(());
    }
    if actor.channel == "telegram" {
        return Ok(Some(json!({"path":path,"durationSec":raw["durationSec"]})));
    }
    if duration > VOICE_MAX_SECONDS + VOICE_DURATION_SLACK_SEC {
        return Err(());
    }
    if crate::basic::chat_misc::verify_voice_upload_receipt(path, raw.get("receipt").and_then(Value::as_str)) {
        Ok(Some(json!({"path":path,"durationSec":raw["durationSec"]})))
    } else {
        Err(())
    }
}

/// A stored voice message: a file under an `uploads` folder with a recording's extension, never a hidden file.
pub fn is_stored_voice_path(path: &str) -> bool {
    let Some(name) = path.rsplit(['/', '\\']).next().filter(|n| !n.is_empty() && path.len() > n.len()) else { return false };
    let before = &path[..path.len() - name.len()];
    // `/uploads/` with a separator before it as well: a bare `uploads/x.webm` is not one.
    let in_uploads = before.strip_suffix(['/', '\\']).and_then(|d| d.strip_suffix("uploads")).is_some_and(|d| d.ends_with(['/', '\\']));
    let (stem, ext) = match name.rsplit_once('.') {
        Some(parts) => parts,
        None => return false,
    };
    in_uploads
        && !name.starts_with('.')
        && !stem.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && ["webm", "ogg", "oga", "opus", "m4a", "mp4", "wav", "mp3"].contains(&ext.to_ascii_lowercase().as_str())
}

/// As many files as an album holds.
const MAX_REPLY_FILES: usize = 10;

/// A reply's `files`: none when there are none, `Err` when they are not acceptable. Only the Telegram bridge sends files,
/// and only ones it saved itself (`is_stored_telegram_file_path`): a body from PPM's REST route, or a path naming anything
/// else, is refused rather than forwarded.
fn sent_files(raw: Option<&Value>, actor: &Actor, uploads: Option<&std::path::Path>) -> Result<Vec<SentFile>, ()> {
    let Some(raw) = raw else { return Ok(Vec::new()) };
    let (Some(entries), Some(uploads)) = (raw.as_array(), uploads) else { return Err(()) };
    if actor.channel != "telegram" || entries.len() > MAX_REPLY_FILES {
        return Err(());
    }
    entries
        .iter()
        .map(|e| {
            let (Some(path), Some(name), Some(label)) = (e["path"].as_str(), e["name"].as_str(), e["label"].as_str()) else { return Err(()) };
            let bytes = e["bytes"].as_f64().filter(|b| b.is_finite() && *b >= 0.0).ok_or(())?;
            if !is_stored_telegram_file_path(path, uploads) || !is_file_kind_label(label) {
                return Err(());
            }
            // Cleaned again: the name goes into the note the chat reads.
            Ok(SentFile { path: path.to_owned(), name: display_file_name(Some(name)), label: label.to_owned(), bytes: bytes as u64 })
        })
        .collect()
}

/// The user's reply to a card: words, images, or both (`{ text, images?, force?, confirmAge? }`). Images are checked
/// whole here, before the card is touched; they are written to disk only by the forward, right before the words leave.
///
/// Without either flag, a card that no longer waits or is older than a day is asked about first. `force` ("Send anyway")
/// sends regardless. `confirmAge` (an answer given with the card's age in view) skips only the age question: a card
/// answered or closed meanwhile, or answered by someone else in the same moment, is `already_answered`.
pub async fn reply_to_card<C: Cards, E: Env, F: Forward>(id: &str, body: &Value, actor: Actor, cards: &C, env: &E, forward: &F) -> Result<Sent, Fail> {
    let empty = Value::Null;
    let b = if body.is_object() { body } else { &empty };
    let Some(text) = b["text"].as_str() else { return Err(fail(400, "text is required")) };
    if units(text) > CARD_REPLY_MAX_CHARS {
        return Err(fail(400, format!("A reply may be at most {CARD_REPLY_MAX_CHARS} characters")));
    }
    if b.get("force").is_some_and(|v| !v.is_boolean()) {
        return Err(fail(400, "force must be true or false"));
    }
    if b.get("confirmAge").is_some_and(|v| !v.is_boolean()) {
        return Err(fail(400, "confirmAge must be true or false"));
    }
    // Spoken words need their proof: a body from PPM's REST route may not simply claim them.
    let voice = match spoken_words(b.get("voice"), &actor) {
        Ok(voice) => voice,
        Err(()) => {
            return Err(fail(400, if actor.channel == "ppm" { "This recording could not be verified. Record it again." } else { "voice is not accepted here" }));
        }
    };
    let files = sent_files(b.get("files"), &actor, env.uploads().as_deref()).map_err(|()| fail(400, "files are not accepted here"))?;
    let blank = text.trim_matches(js_space).is_empty();
    if voice.is_some() && blank {
        return Err(fail(400, "text is required"));
    }
    let Some(card) = cards.get(id).await else { return Err(fail(404, "No such card")) };
    // Decoding the images is the costly check, so it comes after the cheap ones.
    let images = validate_reply_images(&b["images"]).map_err(|e| fail(400, e))?;
    if blank && images.is_empty() && files.is_empty() {
        return Err(fail(400, "text is required"));
    }
    if actor.channel == "ppm" && !replies_to_manager(&card) {
        return Err(fail(400, "This card has no manager chat: write to the Assistant instead."));
    }
    let (now, zone) = (env.now(), env.zone());
    // `force` sends whatever the card's state ("Send anyway"). `confirmAge` only says the user saw how old the card is:
    // it answers an open card, and never one answered or closed meanwhile.
    let force = b["force"] == true;
    let confirm_age = !force && b["confirmAge"] == true;
    if confirm_age && card["status"] != "open" {
        return Err(already_answered(card, now, zone.as_deref()));
    }
    let stale = card["status"] != "open" || now - card["createdAt"].as_i64().unwrap_or(0) > STALE_REPLY_MS;
    let confirm = |card: Value| Fail { status: 409, error: "confirm".into(), question: Some(stale_question(&card, now, zone.as_deref())), card: Some(card) };
    if stale && !force && !confirm_age {
        return Err(confirm(card));
    }
    // An open card is answered by the reply; one closed already is left as it was. A deferred card (allowed only in
    // PPM) is not: the words still reach the chat, the card keeps waiting.
    let mut answered = false;
    if card["status"] == "open" && card["payload"]["answerInPpm"] != "review_in_ppm" {
        let note = format!("You replied {}", actor.where_());
        let moved = cards.transition(id, "answered", Some(json!({"by":"user","channel":actor.channel,"at":now,"note":note,"delivery":"pending"}))).await;
        if moved.ok {
            answered = true;
        } else if confirm_age {
            return Err(already_answered(moved.card.unwrap_or(card), now, zone.as_deref()));
        } else if !force {
            return Err(confirm(moved.card.unwrap_or(card)));
        }
    }
    let supersede = answered && matches!(card["kind"].as_str(), Some("approval" | "question"));
    let how = How { follow_up: followup_origin(&actor), actor, supersede, images, voice, files, ..How::default() };
    let forwarded = forward.forward(&card, text, how).await;
    if let Forwarded::Failed(error) = &forwarded {
        if answered {
            cards.reopen(id, None).await;
        }
        return Err(fail(502, format!("Not sent: {error}")));
    }
    if answered {
        record_delivery(cards, env, id, &forwarded).await;
    }
    let current = cards.get(id).await.unwrap_or(card);
    Ok(sent_of(current, forwarded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::card_store::{amend_answer, cas, memory_db, read, reopen, restore};
    use rusqlite::{params, Connection};
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{
        atomic::{AtomicI64, Ordering},
        Arc, Mutex,
    };

    /// The cards on an in-memory database, the clock the scenario moves, and the fakes the TS runner uses.
    #[derive(Clone)]
    struct Rig {
        db: Arc<Mutex<Connection>>,
        now: Arc<AtomicI64>,
        zone: Option<String>,
        chats: Arc<Mutex<ChatsState>>,
        forwards: Arc<Mutex<ForwardState>>,
    }

    struct ChatsState {
        available: bool,
        outcomes: VecDeque<String>,
        calls: Vec<Value>,
    }

    #[derive(Default)]
    struct ForwardState {
        results: VecDeque<Value>,
        checker: bool,
        started: Vec<String>,
        calls: Vec<Value>,
        labels: BTreeMap<String, String>,
        /// `Env::answered_from`: the chat and the tab each answer came from.
        answered_from: Vec<(String, Option<String>)>,
    }

    impl Cards for Rig {
        fn get(&self, id: &str) -> BoxFut<Option<Value>> {
            let (db, id) = (self.db.clone(), id.to_owned());
            Box::pin(async move { read(&db.lock().unwrap(), &id).unwrap() })
        }
        fn transition(&self, id: &str, to: &'static str, answer: Option<Value>) -> BoxFut<Transition> {
            let (db, id, now) = (self.db.clone(), id.to_owned(), self.now.load(Ordering::SeqCst));
            Box::pin(async move {
                let moved = cas(&mut db.lock().unwrap(), &id, "open", to, answer.as_ref(), now).unwrap();
                Transition { ok: moved.ok, card: moved.card }
            })
        }
        fn reopen(&self, id: &str, note: Option<&str>) -> BoxFut<bool> {
            let (db, id, note, now) = (self.db.clone(), id.to_owned(), note.map(str::to_owned), self.now.load(Ordering::SeqCst));
            Box::pin(async move { reopen(&mut db.lock().unwrap(), &id, note.as_deref(), now).unwrap().ok })
        }
        fn amend_answer(&self, id: &str, patch: Value) -> BoxFut<bool> {
            let (db, id, now) = (self.db.clone(), id.to_owned(), self.now.load(Ordering::SeqCst));
            Box::pin(async move { amend_answer(&db.lock().unwrap(), &id, &patch, now).unwrap() })
        }
        fn restore(&self, id: &str) -> BoxFut<Transition> {
            let (db, id, now) = (self.db.clone(), id.to_owned(), self.now.load(Ordering::SeqCst));
            Box::pin(async move {
                let moved = restore(&mut db.lock().unwrap(), &id, now).unwrap();
                Transition { ok: moved.ok, card: moved.card }
            })
        }
    }

    impl Env for Rig {
        fn now(&self) -> i64 {
            self.now.load(Ordering::SeqCst)
        }
        fn zone(&self) -> Option<String> {
            self.zone.clone()
        }
        fn turn_started(&self, id: &str) -> bool {
            self.forwards.lock().unwrap().started.iter().any(|s| s == id)
        }
        fn answered_from(&self, session_id: &str, client_id: Option<&str>) {
            self.forwards.lock().unwrap().answered_from.push((session_id.to_owned(), client_id.map(str::to_owned)));
        }
    }

    impl Chats for Rig {
        fn answer_approval(&self, session_id: &str, request_id: &str, answer: &Value, by: &'static str) -> BoxFut<Option<String>> {
            let mut chats = self.chats.lock().unwrap();
            let result = if !chats.available {
                None
            } else {
                chats.calls.push(json!({"chat":"answerApproval","sessionId":session_id,"requestId":request_id,"answer":answer,"by":by}));
                let outcome = chats.outcomes.pop_front().unwrap_or_else(|| "answered".into());
                // `actor-wrote:<approved>[:<outcome>]`: the chat's actor wrote the card's durable answer, then this caller
                // got `<outcome>` (`answered` when it acked; `busy` while it still held the request).
                match outcome.strip_prefix("actor-wrote:") {
                    Some(rest) => {
                        let (approved, then) = rest.split_once(':').unwrap_or((rest, "answered"));
                        let now = self.now.load(Ordering::SeqCst);
                        super::super::card_store::answer_open_request_card_in_db(&mut self.db.lock().unwrap(), &[session_id], request_id, approved == "true", now).unwrap();
                        Some(then.into())
                    }
                    None => Some(outcome),
                }
            };
            Box::pin(async move { result })
        }
    }

    fn actor_json(a: &Actor) -> Value {
        let mut v = json!({"channel": a.channel});
        let fields = [("deviceId", a.device_id.as_ref().map(|s| json!(s))), ("clientId", a.client_id.as_ref().map(|s| json!(s))), ("fetchSite", a.fetch_site.as_ref().map(|s| json!(s))),
            ("telegramChatId", a.telegram_chat_id.as_ref().map(|s| json!(s))), ("telegramReplyTo", a.telegram_reply_to.map(|n| json!(n))),
            ("telegramMessageId", a.telegram_message_id.map(|n| json!(n)))];
        for (key, value) in fields {
            if let Some(value) = value {
                v[key] = value;
            }
        }
        v
    }

    fn forwarded_of(result: &Value) -> Forwarded {
        if result["ok"] != true {
            return Forwarded::Failed(result["error"].as_str().unwrap_or("").into());
        }
        if result["to"] == "assistant" {
            return Forwarded::Assistant;
        }
        Forwarded::Manager {
            project_name: result["projectName"].as_str().unwrap_or("").into(),
            session_id: result["sessionId"].as_str().unwrap_or("").into(),
            delivered: result["delivered"].as_str().map(str::to_owned),
            client_message_id: result["clientMessageId"].as_str().map(str::to_owned),
        }
    }

    impl Forward for Rig {
        fn forward(&self, card: &Value, text: &str, how: How) -> BoxFut<Forwarded> {
            let mut state = self.forwards.lock().unwrap();
            let label = state.labels.get(card["id"].as_str().unwrap_or("")).cloned();
            let images: Vec<Value> = how.images.iter().map(|i| json!({"mediaType":i.media_type,"bytes":i.bytes.len()})).collect();
            state.calls.push(json!({"forward":label,"text":text,"how":{
                "actor":actor_json(&how.actor),"ok":how.ok,"choice":how.choice.as_ref().map(|(id,label)| json!({"id":id,"label":label})),
                "draftSha256":how.draft_sha256,"draftTo":how.draft_to,"supersede":how.supersede,"followUp":how.follow_up,
                "images":images,"voice":how.voice}}));
            let result = state.results.pop_front().unwrap_or_else(|| {
                if replies_to_manager(card) {
                    json!({"ok":true,"to":"manager","projectName":"ppm","sessionId":"mgr-1","delivered":"inserted","clientMessageId":"card-fixed"})
                } else {
                    json!({"ok":true,"to":"assistant"})
                }
            });
            Box::pin(async move { forwarded_of(&result) })
        }
        fn has_checker_wake(&self) -> bool {
            self.forwards.lock().unwrap().checker
        }
        fn wake_for_checker(&self, card: &Value, actor: &Actor) -> Option<BoxFut<Forwarded>> {
            let mut state = self.forwards.lock().unwrap();
            if !state.checker {
                return None;
            }
            let label = state.labels.get(card["id"].as_str().unwrap_or("")).cloned();
            state.calls.push(json!({"wake":label,"actor":actor_json(actor)}));
            let result = state.results.pop_front().unwrap_or_else(|| {
                json!({"ok":true,"to":"manager","projectName":card["projectName"].as_str().unwrap_or(""),"sessionId":"mgr-1","delivered":"started","clientMessageId":"card-wake"})
            });
            Some(Box::pin(async move { forwarded_of(&result) }))
        }
    }

    fn resolve(v: Value) -> Value {
        match v {
            Value::Object(o) if o.get("$repeat").is_some_and(Value::is_array) => {
                let r = o["$repeat"].as_array().unwrap();
                Value::String(r[0].as_str().unwrap().repeat(r[1].as_u64().unwrap() as usize))
            }
            Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, resolve(v))).collect()),
            Value::Array(a) => Value::Array(a.into_iter().map(resolve).collect()),
            other => other,
        }
    }

    fn actor_of(v: &Value) -> Actor {
        if v.is_null() {
            return Actor::ppm();
        }
        Actor {
            channel: v["channel"].as_str().unwrap_or("ppm").into(),
            device_id: v["deviceId"].as_str().map(str::to_owned),
            client_id: v["clientId"].as_str().map(str::to_owned),
            fetch_site: v["fetchSite"].as_str().map(str::to_owned),
            telegram_chat_id: v["telegramChatId"].as_str().map(str::to_owned),
            telegram_reply_to: v["telegramReplyTo"].as_i64(),
            telegram_message_id: v["telegramMessageId"].as_i64(),
        }
    }

    fn fail_json(f: Fail) -> Value {
        let mut v = json!({"ok":false,"status":f.status,"error":f.error});
        if let Some(card) = f.card {
            v["card"] = card;
        }
        if let Some(question) = f.question {
            v["question"] = json!(question);
        }
        v
    }

    fn changed_json(r: Result<Changed, Fail>) -> Value {
        match r {
            Ok(c) => {
                let mut v = json!({"ok":true,"card":c.card});
                if c.stale {
                    v["stale"] = json!(true);
                }
                v
            }
            Err(f) => fail_json(f),
        }
    }

    fn sent_json(r: Result<Sent, Fail>) -> Value {
        match r {
            Ok(s) => {
                let mut v = json!({"ok":true,"card":s.card,"to":s.to});
                if let Some(project) = s.project_name {
                    v["projectName"] = json!(project);
                }
                v
            }
            Err(f) => fail_json(f),
        }
    }

    /// Every card id in the output goes by its label, so the run does not depend on the ids the store made up.
    fn named(value: Value, labels: &BTreeMap<String, String>) -> Value {
        let mut text = value.to_string();
        for (id, label) in labels {
            text = text.replace(id, &format!("<{label}>"));
        }
        serde_json::from_str(&text).unwrap()
    }

    async fn replay(scenario: &str) -> Value {
        let scenario = resolve(serde_json::from_str(scenario).unwrap());
        let db = memory_db();
        db.execute_batch("INSERT INTO projects(name,path) VALUES('ppm','/work/ppm'),('other','/work/other');").unwrap();
        let rig = Rig {
            db: Arc::new(Mutex::new(db)),
            now: Arc::new(AtomicI64::new(scenario["start"].as_i64().unwrap())),
            zone: scenario["zone"].as_str().map(str::to_owned),
            chats: Arc::new(Mutex::new(ChatsState { available: true, outcomes: VecDeque::new(), calls: vec![] })),
            forwards: Arc::new(Mutex::new(ForwardState::default())),
        };
        let mut ids: BTreeMap<String, String> = BTreeMap::new();
        let mut labels: BTreeMap<String, String> = BTreeMap::new();
        let mut last: BTreeMap<String, Value> = BTreeMap::new();
        let mut out = Vec::new();
        for (n, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            let op = step["op"].as_str().unwrap();
            let id = ids.get(step["card"].as_str().unwrap_or("")).cloned().unwrap_or_else(|| "00000000-0000-0000-0000-000000000000".into());
            let body = &step["body"];
            let actor = actor_of(&step["actor"]);
            let mut result = Value::Null;
            match op {
                "card" => {
                    let id = uuid::Uuid::new_v4().to_string();
                    let project = step["projectName"].as_str();
                    let mut payload = step["payload"].clone();
                    if payload.is_null() {
                        payload = json!({});
                    }
                    if let Some(project) = project {
                        payload["projectName"] = json!(project);
                    }
                    let now = rig.now.load(Ordering::SeqCst);
                    rig.db.lock().unwrap().execute(
                        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,wake,created_at,updated_at) VALUES(?,?,?,?,?,?,?, 'open','none',?,?)",
                        params![id, step["kind"].as_str().unwrap(), project.map(|p| format!("/work/{p}")), step["session"].as_str(), step["title"].as_str().unwrap(),
                            step["body"].as_str().unwrap_or(""), payload.to_string(), now, now],
                    ).unwrap();
                    let label = step["label"].as_str().unwrap().to_owned();
                    ids.insert(label.clone(), id.clone());
                    labels.insert(id.clone(), label.clone());
                    rig.forwards.lock().unwrap().labels.insert(id, label);
                }
                "time" => rig.now.store(step["at"].as_i64().unwrap(), Ordering::SeqCst),
                "advance" => {
                    rig.now.fetch_add(step["ms"].as_i64().unwrap(), Ordering::SeqCst);
                }
                "chats" => {
                    let mut chats = rig.chats.lock().unwrap();
                    chats.available = step["available"].as_bool().unwrap_or(true);
                    chats.outcomes = step["outcomes"].as_array().map(|o| o.iter().map(|x| x.as_str().unwrap().to_owned()).collect()).unwrap_or_default();
                }
                "forward" => {
                    let mut f = rig.forwards.lock().unwrap();
                    f.results = step["results"].as_array().cloned().unwrap_or_default().into();
                    f.checker = step["checker"] == true;
                }
                "started" => rig.forwards.lock().unwrap().started = step["ids"].as_array().map(|a| a.iter().map(|x| x.as_str().unwrap().to_owned()).collect()).unwrap_or_default(),
                "transition" => {
                    let to: &'static str = match step["to"].as_str().unwrap() {
                        "dismissed" => "dismissed",
                        "answered" => "answered",
                        "resolved" => "resolved",
                        other => panic!("{other}"),
                    };
                    result = json!(rig.transition(&id, to, Some(step["answer"].clone()).filter(|a| !a.is_null())).await.ok);
                }
                "reopen" => result = json!(rig.reopen(&id, step["note"].as_str()).await),
                "amend" => result = json!(rig.amend_answer(&id, step["patch"].clone()).await),
                "answer" => result = changed_json(answer_card(&id, body, &rig, &rig, &rig).await),
                "dismiss" => result = changed_json(dismiss_card(&id, &rig, &rig).await),
                "restore" => result = changed_json(restore_card(&id, &rig).await),
                "ok" => result = sent_json(ok_card(&id, body, actor, &rig, &rig, &rig).await),
                "choose" => result = sent_json(choose_card_option(&id, body, actor, &rig, &rig, &rig).await),
                "reply" => result = sent_json(reply_to_card(&id, body, actor, &rig, &rig, &rig).await),
                other => panic!("unknown op {other}"),
            }
            let mut calls = std::mem::take(&mut rig.chats.lock().unwrap().calls);
            calls.append(&mut std::mem::take(&mut rig.forwards.lock().unwrap().calls));
            let mut changed = serde_json::Map::new();
            for (label, id) in &ids {
                let now = read(&rig.db.lock().unwrap(), id).unwrap().map_or(Value::Null, |c| named(c, &labels));
                if last.get(label) != Some(&now) {
                    changed.insert(label.clone(), now.clone());
                }
                last.insert(label.clone(), now);
            }
            out.push(json!({"step":n,"op":op,"result":if result.is_null(){Value::Null}else{named(result,&labels)},"calls":calls,"changed":changed}));
        }
        Value::Array(out)
    }

    /// Compares one step at a time so a failure names the step and what differs.
    fn same(got: &Value, want: &Value, name: &str) {
        let (got, want) = (got.as_array().unwrap(), want.as_array().unwrap());
        for (g, w) in got.iter().zip(want) {
            assert_eq!(g, w, "{name} step {} ({})", w["step"], w["op"]);
        }
        assert_eq!(got.len(), want.len(), "{name} step count");
    }

    macro_rules! scenario {
        ($test:ident, $file:literal) => {
            #[tokio::test]
            async fn $test() {
                let got = replay(include_str!(concat!("../../../tests/contracts/card-actions-traces/", $file, ".json"))).await;
                let want: Value = serde_json::from_str(include_str!(concat!("../../../tests/contracts/card-actions-traces/", $file, ".golden.json"))).unwrap();
                same(&got, &want, $file);
            }
        };
    }
    scenario!(card_actions_trace_answer, "answer-cards");
    scenario!(card_actions_trace_press, "press-cards");
    scenario!(card_actions_trace_reply, "reply-cards");

    /// TS `mcp-sign-in-notice.test.ts` "dismissing a notice" (ppm/259).
    #[tokio::test]
    async fn an_mcp_sign_in_card_is_skipped_with_a_note_and_an_ordinary_approval_still_refused() {
        let rig = Rig {
            db: Arc::new(Mutex::new(super::super::card_store::memory_db())),
            now: Arc::new(AtomicI64::new(5)),
            zone: None,
            chats: Arc::new(Mutex::new(ChatsState { available: true, outcomes: VecDeque::new(), calls: Vec::new() })),
            forwards: Arc::new(Mutex::new(ForwardState::default())),
        };
        let cards = [
            ("00000000-0000-4000-8000-000000000001", "failed", json!({"mcpServer": "vanta", "mcpChats": [{"sessionId": "c1", "projectName": "Nxsys"}]})),
            ("00000000-0000-4000-8000-000000000002", "approval", json!({"requestId": "mcp-sign-in:D:/nxsys:vanta", "answerInPpm": "mcp_sign_in", "mcpServer": "vanta"})),
            ("00000000-0000-4000-8000-000000000003", "approval", json!({"requestId": "r1", "deciding": {"complete": true}})),
        ];
        for (id, kind, payload) in &cards {
            rig.db.lock().unwrap().execute(
                "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) VALUES(?1, ?2, 'D:/nxsys', 'c1', 't', '', 'open', ?3, 1, 1)",
                rusqlite::params![id, kind, payload.to_string()],
            ).unwrap();
        }
        for (id, _, _) in &cards[..2] {
            let done = dismiss_card(id, &rig, &rig).await.unwrap_or_else(|_| panic!("{id} must be dismissed"));
            assert_eq!(done.card["status"], "dismissed");
            assert_eq!(done.card["answer"], json!({"by": "user", "channel": "ppm", "at": 5, "note": "Skipped: the chats go on without vanta"}));
        }
        let Err(refused) = dismiss_card(cards[2].0, &rig, &rig).await else { panic!("an ordinary approval is not dismissed") };
        assert_eq!((refused.status, refused.error.as_str()), (400, "This card cannot be dismissed"));
    }

    #[tokio::test]
    async fn answer_card_distinguishes_busy_and_failed_from_definitive_stale() {
        let rig = Rig {
            db: Arc::new(Mutex::new(super::super::card_store::memory_db())),
            now: Arc::new(AtomicI64::new(1000)),
            zone: None,
            chats: Arc::new(Mutex::new(ChatsState {
                available: true,
                outcomes: VecDeque::new(),
                calls: Vec::new(),
            })),
            forwards: Arc::new(Mutex::new(ForwardState::default())),
        };
        let cid = "00000000-0000-4000-8000-000000007777";
        rig.db.lock().unwrap().execute(
            "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
             VALUES(?1, 'approval', '/p', 's1', 'Run', 'Body', 'open', ?2, 100, 100)",
            rusqlite::params![
                cid,
                json!({"requestId":"r1","deciding":{"complete":true}}).to_string()
            ],
        ).unwrap();

        // Busy (another answer is in flight): 409 approval_in_progress, DB card stays open.
        rig.chats.lock().unwrap().outcomes = VecDeque::from(["busy".into()]);
        let Err(busy_err) = answer_card(cid, &json!({"decision":"deny"}), &rig, &rig, &rig).await else {
            panic!("busy must return Err");
        };
        assert_eq!(busy_err.status, 409);
        assert_eq!(busy_err.error, "approval_in_progress");
        assert_eq!(busy_err.card.as_ref().unwrap()["status"], "open");
        assert_eq!(read(&rig.db.lock().unwrap(), cid).unwrap().unwrap()["status"], "open");

        // Delivery failure: 502, DB card stays open.
        rig.chats.lock().unwrap().outcomes = VecDeque::from(["failed".into()]);
        let Err(fail_err) = answer_card(cid, &json!({"decision":"allow"}), &rig, &rig, &rig).await else {
            panic!("failed must return Err");
        };
        assert_eq!(fail_err.status, 502);
        assert_eq!(read(&rig.db.lock().unwrap(), cid).unwrap().unwrap()["status"], "open");

        // Definitive stale: 200 stale:true, DB card moves to resolved "No longer waiting".
        rig.chats.lock().unwrap().outcomes = VecDeque::from(["stale".into()]);
        let Ok(stale_ok) = answer_card(cid, &json!({"decision":"allow"}), &rig, &rig, &rig).await else {
            panic!("definitive stale must return Ok");
        };
        assert!(stale_ok.stale);
        assert_eq!(stale_ok.card["status"], "resolved");
        assert_eq!(stale_ok.card["answer"]["note"], "No longer waiting");
        // None of these reached the chat: no device is recorded for it.
        assert!(rig.forwards.lock().unwrap().answered_from.is_empty());
    }

    /// TS b9e6b0a36 (e): a text reply to a deferred card's copy (a script schedule allowed only in PPM) reaches the chat
    /// and leaves the card waiting; the same reply answers an ordinary approval's copy.
    #[tokio::test]
    async fn a_text_reply_to_a_deferred_card_forwards_the_words_and_leaves_it_waiting() {
        let rig = Rig {
            db: Arc::new(Mutex::new(super::super::card_store::memory_db())),
            now: Arc::new(AtomicI64::new(1000)),
            zone: None,
            chats: Arc::new(Mutex::new(ChatsState { available: true, outcomes: VecDeque::new(), calls: Vec::new() })),
            forwards: Arc::new(Mutex::new(ForwardState::default())),
        };
        let (deferred, ordinary) = ("00000000-0000-4000-8000-000000007791", "00000000-0000-4000-8000-000000007792");
        for (cid, payload) in [
            (deferred, json!({"requestId":"deferred-1","answerInPpm":"review_in_ppm"})),
            (ordinary, json!({"requestId":"r1","deciding":{"complete":true}})),
        ] {
            rig.db.lock().unwrap().execute(
                "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
                 VALUES(?1, 'approval', '/p', 's1', 'Create the script schedule', '', 'open', ?2, 100, 100)",
                rusqlite::params![cid, payload.to_string()],
            ).unwrap();
        }
        let sent = reply_to_card(deferred, &json!({"text":"only on weekdays, please"}), Actor::ppm(), &rig, &rig, &rig).await;
        assert!(sent.is_ok(), "{}", sent_json(sent));
        assert_eq!(read(&rig.db.lock().unwrap(), deferred).unwrap().unwrap()["status"], "open", "the deferred card still waits");
        let calls = rig.forwards.lock().unwrap().calls.clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["text"], "only on weekdays, please");
        assert_eq!(calls[0]["how"]["supersede"], false, "nothing the chat waits on is superseded");

        let sent = reply_to_card(ordinary, &json!({"text":"no"}), Actor::ppm(), &rig, &rig, &rig).await;
        assert!(sent.is_ok(), "{}", sent_json(sent));
        assert_eq!(read(&rig.db.lock().unwrap(), ordinary).unwrap().unwrap()["status"], "answered");
    }

    /// `open-for-user-answer-device.test.ts` (4d62fae81): an answer that reached the chat names the tab it came from
    /// (none for a tab that sends no id, or a malformed one).
    #[tokio::test]
    async fn an_answered_card_records_the_tab_the_user_answered_from() {
        let rig = Rig {
            db: Arc::new(Mutex::new(super::super::card_store::memory_db())),
            now: Arc::new(AtomicI64::new(1000)),
            zone: None,
            chats: Arc::new(Mutex::new(ChatsState { available: true, outcomes: VecDeque::new(), calls: Vec::new() })),
            forwards: Arc::new(Mutex::new(ForwardState::default())),
        };
        let ids = ["00000000-0000-4000-8000-000000007781", "00000000-0000-4000-8000-000000007782", "00000000-0000-4000-8000-000000007783"];
        for (i, cid) in ids.iter().enumerate() {
            rig.db.lock().unwrap().execute(
                "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
                 VALUES(?1, 'approval', '/p', 'mgr', 'Run', 'Body', 'open', ?2, 100, 100)",
                rusqlite::params![cid, json!({"requestId":format!("r{i}"),"deciding":{"complete":true}}).to_string()],
            ).unwrap();
        }
        for (cid, body) in ids.iter().zip([
            json!({"decision":"allow","clientId":"tab-aaaaaaaa"}),
            json!({"decision":"deny"}),
            json!({"decision":"deny","clientId":"<tab>"}),
        ]) {
            assert!(answer_card(cid, &body, &rig, &rig, &rig).await.is_ok());
        }
        assert_eq!(
            rig.forwards.lock().unwrap().answered_from,
            vec![("mgr".to_owned(), Some("tab-aaaaaaaa".to_owned())), ("mgr".to_owned(), None), ("mgr".to_owned(), None)]
        );
    }

    /// The chat's actor owns the durable answer of a card it answered the provider for: the HTTP caller then finds the
    /// card already answered with its own decision, and that is still its normal 200. A card answered otherwise is not.
    #[tokio::test]
    async fn answer_card_reports_the_actor_written_answer_as_its_own_success() {
        let rig = Rig {
            db: Arc::new(Mutex::new(super::super::card_store::memory_db())),
            now: Arc::new(AtomicI64::new(1000)),
            zone: None,
            chats: Arc::new(Mutex::new(ChatsState { available: true, outcomes: VecDeque::new(), calls: Vec::new() })),
            forwards: Arc::new(Mutex::new(ForwardState::default())),
        };
        let insert = |cid: &str, req: &str| {
            rig.db.lock().unwrap().execute(
                "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
                 VALUES(?1, 'approval', '/p', 's1', 'Run', 'Body', 'open', ?2, 100, 100)",
                rusqlite::params![cid, json!({"requestId":req,"deciding":{"complete":true}}).to_string()],
            ).unwrap();
        };
        let (same, other) = ("00000000-0000-4000-8000-000000007778", "00000000-0000-4000-8000-000000007779");
        insert(same, "r-same");
        insert(other, "r-other");

        rig.chats.lock().unwrap().outcomes = VecDeque::from(["actor-wrote:true".into()]);
        let Ok(ok) = answer_card(same, &json!({"decision":"allow"}), &rig, &rig, &rig).await else {
            panic!("the actor's answer is this caller's success");
        };
        assert!(!ok.stale);
        assert_eq!(ok.card["status"], "answered");
        assert_eq!(ok.card["answer"]["approved"], true);

        rig.chats.lock().unwrap().outcomes = VecDeque::from(["actor-wrote:false".into()]);
        let Err(err) = answer_card(other, &json!({"decision":"allow"}), &rig, &rig, &rig).await else {
            panic!("a card answered with another decision is not this caller's success");
        };
        assert_eq!(err.status, 409);
        assert_eq!(err.error, "already_answered");
        assert_eq!(err.card.as_ref().unwrap()["answer"]["approved"], false);

        // A loser that finds the request still held after the winner's actor already wrote the card: the card is no
        // longer open, so it is already answered, never "in progress" beside an answered card.
        let late = "00000000-0000-4000-8000-000000007780";
        insert(late, "r-late");
        rig.chats.lock().unwrap().outcomes = VecDeque::from(["actor-wrote:true:busy".into()]);
        let Err(err) = answer_card(late, &json!({"decision":"deny"}), &rig, &rig, &rig).await else {
            panic!("a loser never succeeds");
        };
        assert_eq!((err.status, err.error.as_str()), (409, "already_answered"));
        assert_eq!(err.card.as_ref().unwrap()["status"], "answered");
    }
    scenario!(card_actions_trace_dismiss_restore, "dismiss-restore");

    #[test]
    fn a_stored_voice_path_is_a_recording_in_an_uploads_folder() {
        assert!(is_stored_voice_path("/home/me/.ppm/uploads/voice-1.webm"));
        assert!(is_stored_voice_path("C:\\Users\\me\\uploads\\v.MP3"));
        for bad in ["uploads/voice.webm", "/tmp/voice.webm", "/a/uploads/.hidden.webm", "/a/uploads/x.txt", "/a/uploads/a b.webm", "/a/uploads/"] {
            assert!(!is_stored_voice_path(bad), "{bad}");
        }
    }

    #[test]
    fn spoken_words_verifies_ppm_upload_receipt_and_duration_limit() {
        let ppm = Actor::ppm();
        let tg = Actor::telegram("7");
        let path = "/home/me/.ppm/uploads/abcd1234-voice-1.webm";
        let receipt = crate::basic::chat_misc::mint_voice_upload_receipt(path);

        // PPM screen succeeds with a minted receipt for this path up to VOICE_MAX_SECONDS + slack (125s).
        let ok = spoken_words(Some(&json!({"path": path, "durationSec": 125, "receipt": receipt})), &ppm).unwrap().unwrap();
        assert_eq!(ok, json!({"path": path, "durationSec": 125}));

        // Over duration limit fails even with a valid receipt.
        assert!(spoken_words(Some(&json!({"path": path, "durationSec": 125.1, "receipt": receipt})), &ppm).is_err());
        // Missing, forged, or mismatched-path receipt fails on PPM screen.
        assert!(spoken_words(Some(&json!({"path": path, "durationSec": 3})), &ppm).is_err());
        assert!(spoken_words(Some(&json!({"path": path, "durationSec": 3, "receipt": "0.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"})), &ppm).is_err());
        assert!(spoken_words(Some(&json!({"path": "/home/me/.ppm/uploads/abcd1234-voice-2.webm", "durationSec": 3, "receipt": receipt})), &ppm).is_err());
        // Telegram does not require a receipt.
        let tg_ok = spoken_words(Some(&json!({"path": path, "durationSec": 400})), &tg).unwrap().unwrap();
        assert_eq!(tg_ok, json!({"path": path, "durationSec": 400}));
    }
}
