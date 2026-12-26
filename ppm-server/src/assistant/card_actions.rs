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
//!   asks first. The reply answers the card whatever its kind, so it leaves "Waiting on you"; the manager answers in a new
//!   card linked to it, which PPM files when the manager does not (`card_owed_answer.rs`). The typed reply is the answer:
//!   the card is closed for good, and what comes back is a report, never the old choices again.
//!   Replies on provider approval/question cards still supersede the provider request.
//!
//! The card store, the clock and the forward are injected, so a test replays the pinned TS scenarios against fakes.
use super::card_images::{validate_reply_images, ValidImage};
use super::card_ok::{ok_withheld, OkWithheld, OK_CARD_KINDS};
use super::telegram::card_format::{js_space, ok_does_text, ok_irreversible, one_line, units};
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
    /// The options ticked on a multi-select card and sent together, in the card's order (never with `ok` or `choice`).
    pub choices: Vec<(String, String)>,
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
    /// Clear follow-up requests on an already closed card without rewriting its decision history.
    fn dismiss_closed(&self, id: &str) -> BoxFut<Result<Transition, Fail>>;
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
    /// The value a PPM setting holds now (`settings_get` key), recorded beside a pressed button's `effects` so a later use
    /// can tell whether it changed since; none: unknown here, and such a press then allows no change.
    fn setting_now(&self, _key: &str) -> Option<Value> {
        None
    }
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
        return Err(Fail { status: 409, error: "already_answered".into(), question: withdrawal(&card).map(|_| "This card was withdrawn by its manager.".into()), card: Some(card) });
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
        // The tab the user answered from is the device a manager's `open_for_user` opens on — for the chat whose card
        // this is (a manager's own card names the manager; a mirror, its own chat). A tab with no id is no device.
        let device = super::user_devices::device_of_actor(false, b["clientId"].as_str(), None, jiff::Timestamp::now().as_millisecond());
        super::user_devices::DEVICES.note_or_forget(session_id, device);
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

/// Kinds the user may dismiss.
const DISMISSABLE_CARD_KINDS: [&str; 5] = ["needs_decision", "urgent", "done", "failed", "budget"];

/// The user dismissing a report or a decision they will not answer.
pub async fn dismiss_card<C: Cards, E: Env>(id: &str, cards: &C, env: &E) -> Result<Changed, Fail> {
    dismiss_card_as(id, &json!({}), Actor { channel: "ppm".into(), ..Actor::default() }, cards, env).await
}

pub async fn dismiss_card_as<C: Cards, E: Env>(id: &str, body: &Value, actor: Actor, cards: &C, env: &E) -> Result<Changed, Fail> {
    let Some(card) = cards.get(id).await else { return Err(fail(404, "No such card")) };
    stale_press(&card, body)?;
    if card["status"] != "open" {
        return match cards.dismiss_closed(id).await? {
            Transition { ok:true, card:Some(card) } => Ok(Changed { card, stale:false }),
            moved => Err(Fail {status:409,error:"This card changed meanwhile; try again.".into(),card:moved.card,question:None}),
        };
    }
    let sign_in = super::mcp_sign_in_notice::is_notice(&card);
    if !DISMISSABLE_CARD_KINDS.contains(&card["kind"].as_str().unwrap_or("")) && !sign_in {
        return Err(fail(400, "This card cannot be dismissed"));
    }
    let mut answer = json!({"by":"user","channel":actor.channel,"at":env.now()});
    // A sign-in card holds no chat up: skipping it leaves its chats going on without the server.
    if let Some(server) = card["payload"]["mcpServer"].as_str().filter(|_| sign_in) {
        answer["note"] = json!(format!("Skipped: the chats go on without {server}"));
    }
    match cards.transition(id, "dismissed", Some(answer)).await {
        Transition { ok: true, card: Some(card) } => Ok(Changed { card, stale: false }),
        moved => Err(Fail { status: 409, error: "already_answered".into(), card: moved.card, question: None }),
    }
}

/// Brings back a card its author withdrew, or one a bulk dismissal of old reports took: the user's Restore, from PPM. A
/// card the user dismissed themselves, or one that waits already, is refused.
pub async fn restore_card<C: Cards>(id: &str, cards: &C) -> Result<Changed, Fail> {
    let Some(card) = cards.get(id).await else { return Err(fail(404, "No such card")) };
    if !super::card_store::restorable(&card) {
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

/// Refusal for a press on a card that hid a value: no press can approve what the user could not see.
pub const PRESS_HIDDEN: &str = "A part of this card was hidden as a secret, so it cannot be approved with a press. Answer it in words, or open the manager chat.";
/// Refusal for a press from Telegram on a card too long for one message there: PPM shows it whole and takes the press.
pub const PRESS_TOO_LONG_FOR_TELEGRAM: &str = "This card is too long to show whole on Telegram. Open it in PPM to read it all and press OK there.";

/// What a bare "ok" typed on a decision with a hidden value is told: no word or press can approve it as it is.
pub const OK_WORD_HIDDEN: &str = "\"OK\" cannot approve this card: a part of it was hidden as a secret, so it takes no OK, typed or pressed. Ask the manager in your own words to send it again without the hidden value, or open the manager chat.";

/// How to approve a card the user typed a bare "ok" on, when its OK button is not offered where they are: a hidden value
/// (nowhere), or a decision too long for one Telegram message (on Telegram; PPM shows its OK button). `None` lets the
/// words go on as before.
fn bare_ok_without_button(card: &Value, text: &str, actor: &Actor) -> Option<&'static str> {
    if !OK_CARD_KINDS.contains(&card["kind"].as_str().unwrap_or("")) || card["payload"]["options"].as_array().is_some_and(|o| !o.is_empty()) {
        return None;
    }
    if super::card_reply_pick::quick_pick(card, text).as_deref() != Some(super::card_reply_pick::OK_PICK) {
        return None;
    }
    match ok_withheld(card)? {
        OkWithheld::Hidden => Some(OK_WORD_HIDDEN),
        OkWithheld::TooLong if actor.channel == "telegram" => Some(PRESS_TOO_LONG_FOR_TELEGRAM),
        OkWithheld::TooLong => None,
    }
}

/// The checks a pressed answer (OK or a choice) shares: a card that takes one, open, shown whole where it was pressed.
/// PPM shows a card whole however long it is; Telegram only shows one message, so there a long decision is not pressable.
fn press_refusal(card: &Value, actor: &Actor, now: i64, zone: Option<&str>, what: &str) -> Result<(), Fail> {
    if !OK_CARD_KINDS.contains(&card["kind"].as_str().unwrap_or("")) {
        return Err(fail(400, format!("This card does not take {what}")));
    }
    if card["status"] != "open" {
        return Err(already_answered(card.clone(), now, zone));
    }
    match ok_withheld(card) {
        Some(OkWithheld::Hidden) => Err(fail(400, PRESS_HIDDEN)),
        Some(OkWithheld::TooLong) if actor.channel == "telegram" => Err(fail(400, PRESS_TOO_LONG_FOR_TELEGRAM)),
        _ => Ok(()),
    }
}

/// The error a press on a card rewritten since its buttons were drawn gets (`report_update`): the press named another
/// version of the card, so it is refused rather than applied to words the user never saw.
pub const CARD_CHANGED: &str = "This card was updated after you saw it; look at it again before you answer.";
/// The error a first press on a button that cannot be undone gets: the surface asks again, repeating what it does.
pub const CONFIRM_IRREVERSIBLE: &str = "confirm_irreversible";

/// A press that names a version (`rev`) other than the card's own is refused. Absent: an older surface, taken as is.
/// What a press on a button that changes PPM Settings stores in the answer: the button's effects, each with the value its
/// setting holds at the press (`before`). Such a press must name the card version it was drawn for (`rev`): an older
/// surface that sends none could otherwise press effects the user never saw.
fn pressed_effects<E: Env>(card: &Value, option_id: Option<&str>, body: &Value, env: &E) -> Result<Option<Value>, Fail> {
    let Some(mut effects) = super::card_effects::pressed(card, option_id) else { return Ok(None) };
    if body.get("rev").and_then(Value::as_i64).is_none() {
        return Err(Fail { status: 409, error: CARD_CHANGED.into(), card: Some(card.clone()), question: None });
    }
    for e in effects.as_array_mut().into_iter().flatten() {
        if let Some(now) = e["setting"].as_str().and_then(|key| env.setting_now(key)) {
            e["before"] = now;
        }
    }
    Ok(Some(effects))
}

fn stale_press(card: &Value, body: &Value) -> Result<(), Fail> {
    let Some(seen) = body.get("rev").and_then(Value::as_i64) else { return Ok(()) };
    let now = card["payload"]["rev"].as_i64().unwrap_or(0);
    if seen != now {
        return Err(Fail { status: 409, error: CARD_CHANGED.into(), card: Some(card.clone()), question: None });
    }
    Ok(())
}

/// A button that cannot be undone acts only on a second, confirming press (`confirmed: true`). The first is refused
/// with `CONFIRM_IRREVERSIBLE` and, as its question, what the button does: every surface asks with those words.
fn unconfirmed(card: &Value, body: &Value, label: &str, does: Option<String>) -> Result<(), Fail> {
    if body["confirmed"] == true {
        return Ok(());
    }
    let does = does.map(|d| format!(" {}", one_line(&d))).unwrap_or_default();
    Err(Fail {
        status: 409,
        error: CONFIRM_IRREVERSIBLE.into(),
        card: Some(card.clone()),
        question: Some(format!("This cannot be undone. “{}”:{does}", one_line(label))),
    })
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
    let mut answered = answered;
    if let Some(requests) = cards.get(id).await.and_then(|c| c.get("replyRequests").cloned()) {
        answered["replyRequests"] = requests;
    }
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
    press_refusal(&card, &actor, env.now(), zone.as_deref(), "an OK")?;
    if card["payload"]["options"].as_array().is_some_and(|o| !o.is_empty()) {
        return Err(fail(400, "This card asks you to pick one of its choices, not for an OK."));
    }
    stale_press(&card, body)?;
    if ok_irreversible(&card) {
        unconfirmed(&card, body, if card["payload"]["draft"].is_object() { "OK, send" } else { "OK" }, ok_does_text(&card))?;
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
    let checker = !has_draft && card["kind"] == "needs_decision" && card["payload"]["detected"] == true && card["payload"]["tasks"].as_array().is_some_and(|t| !t.is_empty());
    let via = if checker && forward.has_checker_wake() { Via::Checker } else { Via::Forward };
    let mut answer = json!({"ok":true,"note":note});
    if let Some(effects) = pressed_effects(&card, None, body, env)? {
        answer["effects"] = effects;
    }
    answer_by_press(&card, answer, "OK", how, via, cards, env, forward).await
}

/// The user pressed one of the card's choices. `optionId` names it; the label forwarded is the stored card's, never one
/// the caller sent, so a press can only pick what the card offered.
pub async fn choose_card_option<C: Cards, E: Env, F: Forward>(id: &str, body: &Value, actor: Actor, cards: &C, env: &E, forward: &F) -> Result<Sent, Fail> {
    let zone = env.zone();
    let Some(card) = cards.get(id).await else { return Err(fail(404, "No such card")) };
    press_refusal(&card, &actor, env.now(), zone.as_deref(), "a choice")?;
    let options = card["payload"]["options"].as_array().cloned().unwrap_or_default();
    if options.is_empty() {
        return Err(fail(400, "This card offers no choices."));
    }
    if card["payload"]["multiple"] == true {
        return choose_several(&card, &options, body, actor, cards, env, forward).await;
    }
    if body.get("optionIds").is_some_and(|v| !v.is_null()) {
        return Err(fail(400, "This card takes one choice, not several."));
    }
    let Some(option_id) = body["optionId"].as_str() else { return Err(fail(400, "optionId is required")) };
    let Some(option) = options.iter().find(|o| o["id"] == option_id) else { return Err(fail(400, "That is not one of this card's choices.")) };
    let label = option["label"].as_str().unwrap_or("").to_owned();
    stale_press(&card, body)?;
    if overnight_pressable(&card) {
        return answer_overnight(&card, option_id, &label, &actor, cards, env).await;
    }
    if option["irreversible"] == true {
        unconfirmed(&card, body, &label, option["description"].as_str().map(str::to_owned))?;
    }
    let how = How { actor: actor.clone(), choice: Some((option_id.to_owned(), label.clone())), ..How::default() };
    let mut answer = json!({"choice":{"id":option_id,"label":label},"note":format!("Chose \"{label}\" {}", actor.where_())});
    // The settings this press names, as the card showed them: a later rewrite of the card cannot change them (`card_grant`).
    if let Some(effects) = pressed_effects(&card, Some(option_id), body, env)? {
        answer["effects"] = effects;
    }
    answer_by_press(&card, answer, &choice_text(&label), how, Via::Forward, cards, env, forward).await
}

/// The words forwarded for several ticked options: every label, then every id, so the manager reads which buttons they were.
pub fn choices_text(picked: &[(String, String)]) -> String {
    let labels: Vec<&str> = picked.iter().map(|(_, l)| l.as_str()).collect();
    let ids: Vec<&str> = picked.iter().map(|(i, _)| i.as_str()).collect();
    format!("I choose: {} (option ids: {})", labels.join(", "), ids.join(", "))
}

/// The user sent the options they ticked on a multi-select card (`optionIds`). The set is checked against the stored card
/// (each id offered, none twice, between `min` and `max`); labels come from the card, never from the caller. A card whose
/// ticked options include one that cannot be undone asks once, for the whole set.
async fn choose_several<C: Cards, E: Env, F: Forward>(
    card: &Value, options: &[Value], body: &Value, actor: Actor, cards: &C, env: &E, forward: &F,
) -> Result<Sent, Fail> {
    if body.get("optionId").is_some_and(|v| !v.is_null()) {
        return Err(fail(400, "This card takes several choices: send optionIds."));
    }
    let Some(sent) = body["optionIds"].as_array() else { return Err(fail(400, "optionIds is required")) };
    let mut wanted: Vec<&str> = Vec::with_capacity(sent.len());
    for v in sent {
        let Some(s) = v.as_str() else { return Err(fail(400, "optionIds is a list of option ids.")) };
        if wanted.contains(&s) {
            return Err(fail(400, "An option can be chosen only once."));
        }
        wanted.push(s);
    }
    if wanted.iter().any(|w| !options.iter().any(|o| o["id"] == *w)) {
        return Err(fail(400, "That is not one of this card's choices."));
    }
    let count = options.len() as i64;
    let min = card["payload"]["min"].as_i64().unwrap_or(1).max(1);
    let max = card["payload"]["max"].as_i64().unwrap_or(count).min(count);
    let n = wanted.len() as i64;
    if n < min || n > max {
        let said = if min == max {
            format!("Choose exactly {min}.")
        } else if n < min {
            format!("Choose at least {min}.")
        } else {
            format!("Choose at most {max}.")
        };
        return Err(Fail { status: 400, error: "choice_count".into(), card: Some(card.clone()), question: Some(said) });
    }
    stale_press(card, body)?;
    // In the card's own order, whatever order the presses came in.
    let picked_options: Vec<&Value> = options.iter().filter(|o| wanted.iter().any(|w| o["id"] == *w)).collect();
    let picked: Vec<(String, String)> = picked_options.iter().map(|o| (o["id"].as_str().unwrap_or("").to_owned(), o["label"].as_str().unwrap_or("").to_owned())).collect();
    let irreversible: Vec<&&Value> = picked_options.iter().filter(|o| o["irreversible"] == true).collect();
    if !irreversible.is_empty() {
        let names = irreversible.iter().map(|o| format!("“{}”", one_line(o["label"].as_str().unwrap_or("")))).collect::<Vec<_>>().join(", ");
        let does = irreversible.iter().filter_map(|o| o["description"].as_str()).map(one_line).collect::<Vec<_>>().join(" ");
        let does = if does.is_empty() { String::new() } else { format!(" {does}") };
        if body["confirmed"] != true {
            return Err(Fail {
                status: 409,
                error: CONFIRM_IRREVERSIBLE.into(),
                card: Some(card.clone()),
                question: Some(format!("This cannot be undone. {names}:{does}")),
            });
        }
    }
    let joined_id = picked.iter().map(|(i, _)| i.as_str()).collect::<Vec<_>>().join(",");
    let joined_label = picked.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>().join(", ");
    let how = How { actor: actor.clone(), choices: picked.clone(), ..How::default() };
    let quoted = picked.iter().map(|(_, l)| format!("\"{l}\"")).collect::<Vec<_>>().join(", ");
    let answer = json!({
        "choice": {"id": joined_id, "label": joined_label},
        "choices": picked.iter().map(|(i, l)| json!({"id": i, "label": l})).collect::<Vec<_>>(),
        "note": format!("Chose {quoted} {}", actor.where_()),
    });
    answer_by_press(card, answer, &choices_text(&picked), how, Via::Forward, cards, env, forward).await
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
    // A bare "ok" typed on a card whose OK button is not offered where the user is. Words are never the OK, and passing
    // them on answers the card, so the manager files the same draft again and the user is again left with nothing to
    // press. PPM says how to approve it instead, and the card keeps waiting; "Send anyway" (`force`) still sends the words.
    if !force && voice.is_none() && images.is_empty() && files.is_empty() && card["status"] == "open" {
        if let Some(how) = bare_ok_without_button(&card, text, &actor) {
            return Err(fail(400, how));
        }
    }
    if confirm_age && card["status"] != "open" {
        return Err(already_answered(card, now, zone.as_deref()));
    }
    let stale = card["status"] != "open" || now - card["createdAt"].as_i64().unwrap_or(0) > STALE_REPLY_MS;
    let confirm = |card: Value| Fail { status: 409, error: "confirm".into(), question: Some(stale_question(&card, now, zone.as_deref())), card: Some(card) };
    if stale && !force && !confirm_age {
        return Err(confirm(card));
    }
    // A reply takes its card out of "Waiting on you", whatever the kind: the manager answers in a new card linked to this one
    // (PPM files it when the manager does not, as a report: `card_owed_answer`). A reply to a decision is the user's answer
    // to it: the card is closed and never comes back with its choices. Provider approval/question cards still supersede
    // their outstanding provider request as before.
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
    mod reply_decision { include!("card_actions_reply_decision_tests.rs"); }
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
    }

    impl Cards for Rig {
        fn dismiss_closed(&self, id: &str) -> BoxFut<Result<Transition, Fail>> {
            let (moved, _) = super::super::card_store::dismiss_closed(&mut self.db.lock().unwrap(), id, self.now()).unwrap();
            Box::pin(async move { Ok(Transition {ok:moved.ok,card:moved.card}) })
        }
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
        fn setting_now(&self, key: &str) -> Option<Value> {
            (key == "assistant.timezone").then(|| json!("Asia/Saigon"))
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
        let fields = [("deviceId", a.device_id.as_ref().map(|s| json!(s))), ("fetchSite", a.fetch_site.as_ref().map(|s| json!(s))),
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
            // Only a multi-select press adds a key, so the recorded traces of every other press stay as they were.
            if !how.choices.is_empty() {
                let last = state.calls.last_mut().unwrap();
                last["how"]["choices"] = json!(how.choices.iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>());
            }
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
            client_id: None,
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
    #[tokio::test]
    async fn card_actions_trace_reply() {
        // v10: a reply answers a decision card too (it used to leave it open), so the trace changed. Regenerate with
        // `PPM_WRITE_GOLDEN=1 cargo test card_actions_trace_reply` and read the diff against v9 before committing it.
        let got = replay(include_str!("../../../tests/contracts/card-actions-traces/reply-cards.json")).await;
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/contracts/card-actions-traces/reply-cards.rust-v10.golden.json");
        if std::env::var_os("PPM_WRITE_GOLDEN").is_some() {
            std::fs::write(path, format!("{}\n", serde_json::to_string_pretty(&got).unwrap())).unwrap();
        }
        let want: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("run once with PPM_WRITE_GOLDEN=1 to write the golden")).unwrap();
        same(&got, &want, "reply-cards v10");
    }

    /// A press copies the settings the pressed button (or the OK) names into the answer, and only that button's: the
    /// card-verified grant reads them from the answer, so a later rewrite of the card cannot change what was chosen.
    #[tokio::test]
    async fn a_press_keeps_the_settings_its_button_named_in_the_answer() {
        let rig = Rig {
            db: Arc::new(Mutex::new(super::super::card_store::memory_db())),
            now: Arc::new(AtomicI64::new(1000)),
            zone: None,
            chats: Arc::new(Mutex::new(ChatsState { available: true, outcomes: VecDeque::new(), calls: Vec::new() })),
            forwards: Arc::new(Mutex::new(ForwardState::default())),
        };
        let insert = |id: &str, payload: Value| {
            rig.db.lock().unwrap().execute(
                "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, wake, created_at, updated_at) \
                 VALUES(?1, 'needs_decision', '/work/ppm', 'mgr-1', 'Zone', '', 'open', ?2, 'none', 100, 100)",
                rusqlite::params![id, payload.to_string()],
            ).unwrap();
        };
        let london = json!([{"setting":"assistant.timezone","value":"Europe/London","label":"Time zone","shown":"Europe/London"}]);
        let choices = json!({"options": [
            {"id":"london","label":"Move to London","description":"Switches now","effects":london,"effectsText":"Changes in Settings: Time zone → Europe/London."},
            {"id":"keep","label":"Keep Saigon","description":"Nothing changes"}]});
        let actor = Actor::telegram("5");
        // What the press stores: the button's effects, each with the value its setting held at the press.
        let mut pressed = london.clone();
        pressed[0]["before"] = json!("Asia/Saigon");
        let a = "00000000-0000-4000-8000-0000000000e1";
        insert(a, choices.clone());
        // A press that names no card version cannot press a button that changes settings (an older surface).
        let Err(no_rev) = choose_card_option(a, &json!({"optionId":"london"}), actor.clone(), &rig, &rig, &rig).await else { panic!("needs rev") };
        assert_eq!((no_rev.status, no_rev.error.as_str()), (409, CARD_CHANGED));
        assert_eq!(read(&rig.db.lock().unwrap(), a).unwrap().unwrap()["status"], "open", "nothing happened");
        let sent = choose_card_option(a, &json!({"optionId":"london","rev":0}), actor.clone(), &rig, &rig, &rig).await.unwrap();
        assert_eq!(sent.card["answer"]["effects"], pressed);
        assert_eq!(sent.card["answer"]["by"], "user");

        let b = "00000000-0000-4000-8000-0000000000e2";
        insert(b, choices);
        // A button that changes no setting is pressed as before, with or without a version.
        let kept = choose_card_option(b, &json!({"optionId":"keep"}), actor.clone(), &rig, &rig, &rig).await.unwrap();
        assert!(kept.card["answer"].get("effects").is_none(), "the other button named no setting: {}", kept.card["answer"]);

        let c = "00000000-0000-4000-8000-0000000000e3";
        insert(c, json!({"does":"Switches now","effects":london}));
        assert!(ok_card(c, &json!({}), actor.clone(), &rig, &rig, &rig).await.is_err(), "an OK that changes settings names the version too");
        let ok = ok_card(c, &json!({"rev":0}), actor, &rig, &rig, &rig).await.unwrap();
        assert_eq!(ok.card["answer"]["effects"], pressed);
    }

    /// A button that cannot be undone acts only on the second, confirming press, and a press drawn for an older
    /// version of the card (`report_update`) is refused rather than applied to words the user never saw.
    #[tokio::test]
    async fn irreversible_buttons_ask_again_and_a_press_on_an_old_version_is_refused() {
        let rig = Rig {
            db: Arc::new(Mutex::new(super::super::card_store::memory_db())),
            now: Arc::new(AtomicI64::new(1000)),
            zone: None,
            chats: Arc::new(Mutex::new(ChatsState { available: true, outcomes: VecDeque::new(), calls: Vec::new() })),
            forwards: Arc::new(Mutex::new(ForwardState::default())),
        };
        let insert = |id: &str, payload: Value| {
            rig.db.lock().unwrap().execute(
                "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, wake, created_at, updated_at) \
                 VALUES(?1, 'urgent', '/work/ppm', 'mgr-1', 'Site down', '', 'open', ?2, 'none', 100, 100)",
                rusqlite::params![id, payload.to_string()],
            ).unwrap();
        };
        let choices = json!({"rev": 1, "options": [
            {"id":"back","label":"Restore 1.4","description":"Puts 1.4 back now; down ~30 min","irreversible":true},
            {"id":"wait","label":"Patch 1.5","description":"Keeps 1.5; patch by 20:00"}]});
        let a = "00000000-0000-4000-8000-00000000000a";
        insert(a, choices.clone());
        let actor = Actor::telegram("5");

        let Err(first) = choose_card_option(a, &json!({"optionId":"back","rev":1}), actor.clone(), &rig, &rig, &rig).await else { panic!("asks again") };
        assert_eq!((first.status, first.error.as_str()), (409, CONFIRM_IRREVERSIBLE));
        assert_eq!(first.question.as_deref(), Some("This cannot be undone. “Restore 1.4”: Puts 1.4 back now; down ~30 min"));
        assert_eq!(read(&rig.db.lock().unwrap(), a).unwrap().unwrap()["status"], "open", "nothing happened yet");
        assert!(rig.forwards.lock().unwrap().calls.is_empty());

        let Err(old) = choose_card_option(a, &json!({"optionId":"back","rev":0,"confirmed":true}), actor.clone(), &rig, &rig, &rig).await else { panic!("old version") };
        assert_eq!((old.status, old.error.as_str()), (409, CARD_CHANGED));

        let sent = choose_card_option(a, &json!({"optionId":"back","rev":1,"confirmed":true}), actor.clone(), &rig, &rig, &rig).await.unwrap();
        assert_eq!(sent.card["answer"]["choice"]["id"], "back");

        // A plain choice needs no second press; a surface that names no version is taken as it is.
        let b = "00000000-0000-4000-8000-00000000000b";
        insert(b, choices.clone());
        assert!(choose_card_option(b, &json!({"optionId":"wait"}), actor.clone(), &rig, &rig, &rig).await.is_ok());

        // An OK that cannot be undone asks again with what it does.
        let c = "00000000-0000-4000-8000-00000000000c";
        insert(c, json!({"does":"Deletes the old bucket now; it cannot be restored.","irreversible":true}));
        let Err(ok_first) = ok_card(c, &json!({}), actor.clone(), &rig, &rig, &rig).await else { panic!("asks again") };
        assert_eq!(ok_first.question.as_deref(), Some("This cannot be undone. “OK”: Deletes the old bucket now; it cannot be restored."));
        assert!(ok_card(c, &json!({"confirmed":true}), actor, &rig, &rig, &rig).await.is_ok());
    }

    /// A multi-select card takes a set (`optionIds`): checked against the card's own options and limits, forwarded with
    /// every label and id, answered once; an irreversible option in the set asks once for the whole set.
    #[tokio::test]
    async fn a_multi_select_card_takes_the_ticked_set() {
        let rig = Rig {
            db: Arc::new(Mutex::new(super::super::card_store::memory_db())),
            now: Arc::new(AtomicI64::new(1000)),
            zone: None,
            chats: Arc::new(Mutex::new(ChatsState { available: true, outcomes: VecDeque::new(), calls: Vec::new() })),
            forwards: Arc::new(Mutex::new(ForwardState::default())),
        };
        let insert = |id: &str, payload: Value| {
            rig.db.lock().unwrap().execute(
                "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, wake, created_at, updated_at) \
                 VALUES(?1, 'needs_decision', '/work/ppm', 'mgr-1', 'Which fixes?', '', 'open', ?2, 'none', 100, 100)",
                rusqlite::params![id, payload.to_string()],
            ).unwrap();
        };
        let multi = |extra: Value| {
            let mut p = json!({"rev": 1, "multiple": true, "min": 1, "max": 3, "options": [
                {"id":"a","label":"Fix A","description":"Fixes A now"},
                {"id":"b","label":"Fix B","description":"Fixes B now"},
                {"id":"c","label":"Drop C","description":"Deletes C for good","irreversible":true}]});
            for (k, v) in extra.as_object().unwrap() {
                p[k] = v.clone();
            }
            p
        };
        let actor = Actor::telegram("5");
        let one = "00000000-0000-4000-8000-0000000000a1";
        insert(one, multi(json!({})));

        // Wrong shapes are refused before the card is touched.
        for (body, status) in [
            (json!({"optionId":"a"}), 400),
            (json!({}), 400),
            (json!({"optionIds":["a","zzz"]}), 400),
            (json!({"optionIds":["a","a"]}), 400),
            (json!({"optionIds":"a"}), 400),
        ] {
            let Err(f) = choose_card_option(one, &body, actor.clone(), &rig, &rig, &rig).await else { panic!("{body} must be refused") };
            assert_eq!(f.status, status, "{body}");
        }
        let Err(none) = choose_card_option(one, &json!({"optionIds":[]}), actor.clone(), &rig, &rig, &rig).await else { panic!("min") };
        assert_eq!((none.error.as_str(), none.question.as_deref()), ("choice_count", Some("Choose at least 1.")));
        assert_eq!(read(&rig.db.lock().unwrap(), one).unwrap().unwrap()["status"], "open");

        // A set that fits goes through in the card's own order, with the stored labels, once.
        let sent = choose_card_option(one, &json!({"optionIds":["b","a"],"rev":1}), actor.clone(), &rig, &rig, &rig).await.unwrap();
        assert_eq!(sent.card["answer"]["choice"], json!({"id":"a,b","label":"Fix A, Fix B"}));
        assert_eq!(sent.card["answer"]["choices"], json!([{"id":"a","label":"Fix A"},{"id":"b","label":"Fix B"}]));
        let calls = rig.forwards.lock().unwrap().calls.clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["text"], "I choose: Fix A, Fix B (option ids: a, b)");
        assert_eq!(calls[0]["how"]["choices"], json!([{"id":"a","label":"Fix A"},{"id":"b","label":"Fix B"}]));
        assert!(calls[0]["how"]["choice"].is_null());
        assert!(choose_card_option(one, &json!({"optionIds":["a"]}), actor.clone(), &rig, &rig, &rig).await.is_err(), "answered once");

        // `max` and a stale version are refused; a single-choice card refuses a set.
        let capped = "00000000-0000-4000-8000-0000000000a2";
        insert(capped, multi(json!({"min": 2, "max": 2})));
        let Err(many) = choose_card_option(capped, &json!({"optionIds":["a","b","c"],"confirmed":true}), actor.clone(), &rig, &rig, &rig).await else { panic!("max") };
        assert_eq!(many.question.as_deref(), Some("Choose exactly 2."));
        let Err(old) = choose_card_option(capped, &json!({"optionIds":["a","b"],"rev":0}), actor.clone(), &rig, &rig, &rig).await else { panic!("stale") };
        assert_eq!(old.error, CARD_CHANGED);
        let plain = "00000000-0000-4000-8000-0000000000a3";
        insert(plain, json!({"rev":1,"options":[{"id":"a","label":"A","description":"x"},{"id":"b","label":"B","description":"y"}]}));
        assert!(choose_card_option(plain, &json!({"optionIds":["a","b"]}), actor.clone(), &rig, &rig, &rig).await.is_err());

        // An irreversible option in the set asks once, for the set, then the confirming press sends it.
        let risky = "00000000-0000-4000-8000-0000000000a4";
        insert(risky, multi(json!({})));
        let Err(ask) = choose_card_option(risky, &json!({"optionIds":["a","c"]}), actor.clone(), &rig, &rig, &rig).await else { panic!("asks") };
        assert_eq!((ask.status, ask.error.as_str()), (409, CONFIRM_IRREVERSIBLE));
        assert_eq!(ask.question.as_deref(), Some("This cannot be undone. “Drop C”: Deletes C for good"));
        assert_eq!(read(&rig.db.lock().unwrap(), risky).unwrap().unwrap()["status"], "open");
        let sent = choose_card_option(risky, &json!({"optionIds":["c","a"],"confirmed":true}), actor, &rig, &rig, &rig).await.unwrap();
        assert_eq!(sent.card["answer"]["choice"]["id"], "a,c");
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
    #[tokio::test]
    async fn card_actions_trace_dismiss_restore() {
        let got=replay(include_str!("../../../tests/contracts/card-actions-traces/dismiss-restore.json")).await;
        let mut want:Value=serde_json::from_str(include_str!("../../../tests/contracts/card-actions-traces/dismiss-restore.golden.json")).unwrap();
        // Clearing an already dismissed card is now idempotent; preserve the original TS trace.
        want[11]["result"]=want[10]["result"].clone();
        same(&got,&want,"dismiss-restore");
    }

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
