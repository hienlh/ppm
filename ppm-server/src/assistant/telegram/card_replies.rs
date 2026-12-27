//! What the user does to the Assistant's cards from Telegram: a button (OK, one of a card's choices, Send anyway) or a
//! message sent as a reply to a card's message (`assistant-telegram-card-replies.ts`).
//!
//! A reply is matched on the pair (chat, replied-to message id): Telegram counts message ids per chat. A card that was
//! DECIDED (an OK, a choice, an Allow or Deny, dismissed, resolved, gone) takes no more words: they would reach its
//! manager as a second answer to a settled question. A card only answered in words still takes more (the conversation
//! with its manager going on), but asks first: "send anyway?". So does a card older than a day. For a card still
//! waiting, Send anyway confirms its age only (`confirmAge`), as PPM's own screen does, so a card decided while the
//! question waited is refused.
//!
//! Approve / Revert buttons on a rules-change card decide the held org layer or project manager
//! rules change through the same service as PPM's Rules screen.
use super::card_format::escape_hidden_characters;
use super::ports::BoxFut;
use crate::assistant::{
    card_actions::{Actor, Fail, Sent},
    card_store::truthy,
};
use crate::notifications::escape_html;
use serde_json::{json, Value};
use super::documents::{discard_stored_files, SentFile};
use std::{path::PathBuf, sync::Mutex};

/// What a reply to a card that was already decided is told: nothing is forwarded.
pub const CLOSED_CARD_NOT_SENT: &str = "Not sent: this card was already decided or closed.";
/// Said after a reply to a manager's card; no promise, since a turn with no text sends nothing.
pub const ANSWER_FOLLOWS: &str = "If the manager answers, it will come here.";

const MAX_PENDING: usize = 50;
/// The base64 the "send anyway?" questions may hold between them (~45 MB of images); the oldest go first.
const MAX_PENDING_IMAGE_CHARS: usize = 60_000_000;
const TOAST_MAX_UNITS: usize = 180;

/// A card button as a pressed code remembers it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardPress {
    pub card_id: String,
    /// `ok`, `choose`, `dismiss`, `send_anyway`, `approve`, `revert`, `lesson_save`, `lesson_reject`, or a retire card's
    /// `lesson_remove`, `lesson_keep`, `lesson_lock`.
    pub op: String,
    pub draft_sha256: Option<String>,
    pub option_id: Option<String>,
    pub pending_id: Option<String>,
    pub rules_hash: Option<String>,
    pub project_name: Option<String>,
    pub rules_scope: Option<(String, String)>,
    /// The second press on a button that cannot be undone ("Yes, do it" under the confirm message).
    pub confirmed: bool,
    /// The card's version the button was drawn for (`report_update` bumps it); a press on another is refused.
    pub rev: Option<i64>,
    /// A lesson card's item and the target its Save keeps it in (ppm/154).
    pub lesson: Option<(String, String)>,
}

/// The confirm message a first press on an irreversible button gets: what it does, repeated, and two buttons.
pub const CONFIRM_YES: &str = "Yes, do it";
pub const CONFIRM_CANCEL: &str = "Cancel";
pub const CONFIRM_TOAST: &str = "This cannot be undone: confirm in the message below.";
pub const CONFIRM_CANCELLED: &str = "Cancelled. Nothing was sent.";

/// The confirm message's text: the button's own words, then what pressing Yes does.
pub fn confirm_html(question: &str) -> String {
    format!("⚠️ <b>{}</b>\n<i>Press “{CONFIRM_YES}” to go ahead, or {CONFIRM_CANCEL}.</i>", escape_html(question))
}

/// A card reply, as the inbound router hands it over.
pub struct CardReplyMessage {
    pub text: String,
    /// `{data, mediaType}` objects, already fetched from Telegram (at most five).
    pub images: Vec<Value>,
    pub reply_to_message_id: i64,
    pub message_id: Option<i64>,
    /// Forwarded from someone, or sent through an inline bot.
    pub not_the_users: bool,
    /// The reply was a voice message the bridge stored and read; `text` is its transcript (`{path, durationSec, …}`).
    pub voice: Option<Value>,
    /// Files sent with the reply, already saved by the bridge (`documents.rs`).
    pub files: Vec<SentFile>,
}

/// The card store and actions, as the replies see them.
pub trait Actions: Send + Sync {
    /// The card a Telegram message shows, or answers a reply on.
    fn find(&self, chat: &str, message_id: i64) -> BoxFut<Option<Value>>;
    fn get(&self, id: &str) -> BoxFut<Option<Value>>;
    fn ok(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>>;
    fn choose(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>>;
    fn reply(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>>;
    fn dismiss(&self, _id: &str, _body: Value, _actor: Actor) -> BoxFut<Result<(), Fail>> {
        Box::pin(async { Err(Fail {status:400,error:"Dismiss unavailable".into(),card:None,question:None}) })
    }
    fn decide_rules(&self, _project: &str, _action: &str, _hash: &str) -> BoxFut<Result<(), String>> {
        Box::pin(async { Err("rules decisions are not available".into()) })
    }
    fn decide_layer(&self, _kind: &str, _id: &str, _action: &str, _hash: &str) -> BoxFut<Result<(), String>> {
        Box::pin(async { Err("rules decisions are not available".into()) })
    }
    /// A lesson card's Save (`save`, to `target`) or Not useful (`reject`), or a retire card's `remove`, `keep` or
    /// `lock`: the toast.
    fn lesson(&self, _item: &str, _action: &str, _target: &str) -> BoxFut<Result<String, String>> {
        Box::pin(async { Err("lessons are not available".into()) })
    }
    /// A pause card's "Let them keep talking": reopens the two AI chats (`ai_messages::pairs::resume`).
    fn resume_pair(&self, _id: &str) -> BoxFut<Result<(), String>> {
        Box::pin(async { Err("not available here".into()) })
    }
}

/// A build with no card store behind it: no message shows a card.
pub struct NoActions;
impl Actions for NoActions {
    fn find(&self, _: &str, _: i64) -> BoxFut<Option<Value>> {
        Box::pin(async { None })
    }
    fn get(&self, _: &str) -> BoxFut<Option<Value>> {
        Box::pin(async { None })
    }
    fn ok(&self, _: &str, _: Value, _: Actor) -> BoxFut<Result<Sent, Fail>> {
        Box::pin(async { Err(Fail { status: 503, error: "cards are not available".into(), card: None, question: None }) })
    }
    fn choose(&self, id: &str, b: Value, a: Actor) -> BoxFut<Result<Sent, Fail>> {
        self.ok(id, b, a)
    }
    fn reply(&self, id: &str, b: Value, a: Actor) -> BoxFut<Result<Sent, Fail>> {
        self.ok(id, b, a)
    }
}

/// Whether a card that no longer waits was settled by a decision, rather than only answered in words.
pub fn card_decided(card: &Value) -> bool {
    let status = card["status"].as_str().unwrap_or("");
    if status == "open" || status == "info" {
        return false;
    }
    // Withdrawn by its author, not decided by the user: their words may still be sent, after asking.
    if status == "dismissed" && truthy(&card["answer"]["withdrawn"]) {
        return false;
    }
    if status != "answered" {
        return true;
    }
    let a = &card["answer"];
    if a.is_null() || !truthy(a) {
        return true;
    }
    a["ok"] == true || truthy(&a["choice"]) || a.get("approved").is_some()
}

/// What a reply carries besides its words, kept whole while "Send anyway?" is asked.
struct Extras {
    images: Vec<Value>,
    message_id: Option<i64>,
    voice: Option<Value>,
    files: Vec<SentFile>,
}

struct Waiting {
    id: String,
    chat: String,
    card_id: String,
    text: String,
    extras: Extras,
}

/// What a reply or a press says back: a message to the chat (html, buttons already minted by the caller's `ask`).
pub struct Say {
    pub html: String,
    pub markup: Option<Value>,
}

/// Which button a reply in words only picks (`card_reply_pick::pick`), or `None`.
pub type Pick = std::sync::Arc<dyn Fn(Value, String) -> BoxFut<Option<String>> + Send + Sync>;
/// Sends the card again with its real buttons under the user's message: `(chat, card, head html, reply to, extra row)`;
/// false when nothing could be sent (the card shows no button in that chat).
pub type Offer = std::sync::Arc<dyn Fn(&str, &Value, &str, i64, Value) -> bool + Send + Sync>;

pub struct CardReplies {
    actions: Box<dyn Actions>,
    pending: Mutex<Vec<Waiting>>,
    /// PPM's uploads folder, where the bridge saves a reply's files; a file no reply will name is removed from it.
    uploads: Option<PathBuf>,
    /// A reply that only picks a button is answered with the card's buttons, never taken as the answer.
    reoffer: Option<(Pick, Offer)>,
    /// The options ticked so far on each multi-select card, per chat, in the order they were ticked. Memory only: the
    /// buttons on the message show it, and a restart that forgets it leaves them showing a set that sends nothing.
    ticked: Mutex<std::collections::HashMap<(String, String), Vec<String>>>,
    /// The link that opens a card in PPM, for the refusals that send the user there to press it.
    card_link: Option<CardLink>,
}

/// Builds the link that opens a card (by id) in PPM, when PPM has an address to link to.
pub type CardLink = std::sync::Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// How many multi-select cards' ticks are kept before the oldest answers are let go.
const MAX_TICKED_CARDS: usize = 200;

/// Telegram cuts a button's toast at 200 characters.
const TOAST_MAX: usize = 200;

/// The toast a pressed OK or choice shows at once: what was pressed, then where it went, so a mis-tap is caught before the
/// card's message is rewritten. Plain text (a toast takes no HTML), counted in whole characters.
pub fn pressed_toast(card: &Value, sent: &str) -> String {
    let choice = &card["answer"]["choice"];
    let what: Vec<char> = if crate::assistant::card_store::truthy(choice) {
        let label = escape_hidden_characters(&crate::org::rules::propose::es_collapse_whitespace(choice["label"].as_str().unwrap_or("")));
        format!("You chose \"{label}\".").chars().collect()
    } else if crate::assistant::card_store::truthy(&card["answer"]["ok"]) {
        "You gave your OK.".chars().collect()
    } else {
        Vec::new()
    };
    let room = TOAST_MAX as i64 - sent.chars().count() as i64 - 1;
    // A cut label keeps its closing quote: `…".` is three characters.
    let head: String = if what.len() as i64 > room {
        let keep = (room - 3).max(0) as usize;
        format!("{}…\".", what[..keep].iter().collect::<String>())
    } else {
        what.iter().collect()
    };
    let whole = if head.is_empty() { sent.to_owned() } else { format!("{head} {sent}") };
    whole.chars().take(TOAST_MAX).collect()
}

fn units_prefix(s: &str, max: usize) -> String {
    let mut n = 0;
    s.chars()
        .take_while(|c| {
            n += c.len_utf16();
            n <= max
        })
        .collect()
}

fn image_chars(images: &[Value]) -> usize {
    images.iter().map(|i| i["data"].as_str().map_or(0, str::len)).sum()
}

impl CardReplies {
    pub fn new(actions: Box<dyn Actions>) -> Self {
        Self { actions, pending: Mutex::default(), uploads: None, reoffer: None, ticked: Mutex::default(), card_link: None }
    }

    /// Ticks the option if it is not ticked, unticks it if it is; the set as it is now.
    pub fn toggle(&self, chat: &str, card_id: &str, option_id: &str) -> Vec<String> {
        let mut all = self.ticked.lock().unwrap();
        if all.len() >= MAX_TICKED_CARDS && !all.contains_key(&(chat.to_owned(), card_id.to_owned())) {
            all.clear();
        }
        let set = all.entry((chat.to_owned(), card_id.to_owned())).or_default();
        match set.iter().position(|o| o == option_id) {
            Some(i) => {
                set.remove(i);
            }
            None => set.push(option_id.to_owned()),
        }
        set.clone()
    }

    /// What is ticked on the card in this chat.
    pub fn ticked_on(&self, chat: &str, card_id: &str) -> Vec<String> {
        self.ticked.lock().unwrap().get(&(chat.to_owned(), card_id.to_owned())).cloned().unwrap_or_default()
    }

    fn forget_ticks(&self, chat: &str, card_id: &str) {
        self.ticked.lock().unwrap().remove(&(chat.to_owned(), card_id.to_owned()));
    }
    /// Removes the files of a reply that will not be sent from `uploads`.
    pub fn with_card_link(mut self, link: CardLink) -> Self {
        self.card_link = Some(link);
        self
    }
    pub fn with_uploads(mut self, uploads: PathBuf) -> Self {
        self.uploads = Some(uploads);
        self
    }
    /// Words that only pick one of a waiting card's buttons get the card back with its buttons (`card_reply_pick.rs`).
    pub fn with_reoffer(mut self, pick: Pick, offer: Offer) -> Self {
        self.reoffer = Some((pick, offer));
        self
    }
    fn discard(&self, files: &[SentFile]) {
        if let Some(dir) = &self.uploads {
            discard_stored_files(files, dir);
        }
    }
    pub async fn find_card(&self, chat: &str, message_id: i64) -> Option<Value> {
        self.actions.find(chat, message_id).await
    }

    /// The card with this id, as the card store has it now.
    pub async fn get_card(&self, id: &str) -> Option<Value> {
        self.actions.get(id).await
    }

    pub fn none() -> Self {
        Self::new(Box::new(NoActions))
    }

    fn actor(chat: &str, reply_to: Option<i64>, message_id: Option<i64>) -> Actor {
        Actor { telegram_reply_to: reply_to, telegram_message_id: message_id, ..Actor::telegram(chat) }
    }

    /// Whether this message of this chat shows one of the Assistant's cards.
    pub async fn is_card_message(&self, chat: &str, message_id: i64) -> bool {
        self.actions.find(chat, message_id).await.is_some()
    }

    fn make_room(&self, incoming: usize) {
        let mut all = self.pending.lock().unwrap();
        while !all.is_empty() && (all.len() >= MAX_PENDING || all.iter().map(|p| image_chars(&p.extras.images)).sum::<usize>() + incoming > MAX_PENDING_IMAGE_CHARS) {
            // Its "Send anyway" can no longer be pressed: its files are named by nothing.
            let oldest = all.remove(0);
            self.discard(&oldest.extras.files);
        }
    }

    fn body(text: &str, extras: &Extras, extra: Option<(&str, bool)>) -> Value {
        let mut b = json!({"text": text});
        if !extras.images.is_empty() {
            b["images"] = json!(extras.images);
        }
        if let Some(v) = &extras.voice {
            b["voice"] = v.clone();
        }
        if !extras.files.is_empty() {
            b["files"] = json!(extras.files);
        }
        if let Some((k, v)) = extra {
            b[k] = json!(v);
        }
        b
    }

    /// Whether the message answered a card (and so is not for the Assistant). `ask` mints the Send anyway button's code
    /// for `(card, pending id)`; `say` sends a message to the chat.
    pub async fn reply(&self, chat: &str, m: CardReplyMessage, ask: &(dyn Fn(&str, &str) -> String + Sync), say: &(dyn Fn(Say) + Sync)) -> bool {
        let Some(row) = self.actions.find(chat, m.reply_to_message_id).await else { return false };
        let card_id = row["id"].as_str().unwrap_or_default().to_owned();
        let plain = |html: &str| say(Say { html: html.into(), markup: None });
        if m.not_the_users {
            self.discard(&m.files);
            plain("A forwarded message cannot answer a card. Reply to the card with your own words.");
            return true;
        }
        if m.text.trim().is_empty() && m.images.is_empty() && m.files.is_empty() {
            plain("To answer a card, reply to it with text, a photo or a file.");
            return true;
        }
        let extras = Extras { images: m.images, message_id: m.message_id, voice: m.voice, files: m.files };
        if self.offered_again(chat, &row, &m.text, &extras, m.reply_to_message_id, ask).await {
            return true;
        }
        let result = self
            .actions
            .reply(&card_id, Self::body(&m.text, &extras, None), Self::actor(chat, Some(m.reply_to_message_id), extras.message_id))
            .await;
        self.answered(chat, &card_id, result, m.text, extras, ask, say);
        true
    }

    /// A reply that only picks one of the card's buttons ("ok", "2", "rollback đi"): the card is sent back under it with
    /// its real buttons and "Send my words instead", and the words wait. True when that happened; false sends the words
    /// on as before (no pick, a photo or file with them, a card with nothing to press on the phone).
    async fn offered_again(
        &self,
        chat: &str,
        card: &Value,
        text: &str,
        extras: &Extras,
        replied_to: i64,
        ask: &(dyn Fn(&str, &str) -> String + Sync),
    ) -> bool {
        let Some((pick, offer)) = &self.reoffer else { return false };
        if !extras.images.is_empty() || !extras.files.is_empty() || !crate::assistant::card_reply_pick::offerable(card) {
            return false;
        }
        let Some(picked) = pick(card.clone(), text.to_owned()).await else { return false };
        let Some(label) = crate::assistant::card_reply_pick::picked_label(card, &picked) else { return false };
        let card_id = card["id"].as_str().unwrap_or_default().to_owned();
        let id = uuid::Uuid::new_v4().to_string();
        let kept = Extras { images: Vec::new(), message_id: extras.message_id, voice: extras.voice.clone(), files: Vec::new() };
        self.make_room(0);
        self.pending.lock().unwrap().push(Waiting { id: id.clone(), chat: chat.into(), card_id: card_id.clone(), text: text.to_owned(), extras: kept });
        let code = ask(&card_id, &id);
        let row = json!([{"text": crate::assistant::card_reply_pick::SEND_WORDS_INSTEAD, "callback_data": code}]);
        let head = crate::assistant::card_reply_pick::offer_head_html(&label);
        if offer(chat, card, &head, extras.message_id.unwrap_or(replied_to), row) {
            return true;
        }
        self.pending.lock().unwrap().retain(|w| w.id != id);
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn answered(
        &self,
        chat: &str,
        card_id: &str,
        result: Result<Sent, Fail>,
        text: String,
        extras: Extras,
        ask: &(dyn Fn(&str, &str) -> String + Sync),
        say: &(dyn Fn(Say) + Sync),
    ) {
        let plain = |html: String| say(Say { html, markup: None });
        let fail = match result {
            Ok(sent) => {
                plain(if sent.to == "manager" {
                    format!("Sent to the <b>{}</b> manager, word for word. {ANSWER_FOLLOWS}", escape_html(sent.project_name.as_deref().filter(|p| !p.is_empty()).unwrap_or("project")))
                } else {
                    "Sent to the Assistant.".into()
                });
                return;
            }
            Err(f) => f,
        };
        // A decided card is not asked about: more words would be a second answer.
        if fail.error == "already_answered" || (fail.error == "confirm" && fail.card.as_ref().is_some_and(card_decided)) {
            self.discard(&extras.files);
            plain(CLOSED_CARD_NOT_SENT.into());
            return;
        }
        if let (true, Some(question)) = (fail.error == "confirm", &fail.question) {
            // The photos and files are kept with the words: "Send anyway" sends the reply as it was written.
            self.make_room(image_chars(&extras.images));
            let id = uuid::Uuid::new_v4().to_string();
            self.pending.lock().unwrap().push(Waiting { id: id.clone(), chat: chat.into(), card_id: card_id.into(), text, extras });
            let code = ask(card_id, &id);
            say(Say { html: escape_html(question), markup: Some(json!({"inline_keyboard": [[{"text": "Send anyway", "callback_data": code}]]})) });
            return;
        }
        // Only a reply sent, or one held for "Send anyway", keeps its files.
        self.discard(&extras.files);
        // A typed "ok" on a card that takes no OK here says where to press it: the card in PPM, one tap away.
        let open_in_ppm = [crate::assistant::card_actions::PRESS_TOO_LONG_FOR_TELEGRAM, crate::assistant::card_actions::OK_WORD_HIDDEN]
            .contains(&fail.error.as_str())
            .then(|| self.card_link.as_ref().and_then(|link| link(card_id)))
            .flatten()
            .map(|url| format!("\n<a href=\"{}\">Open this card in PPM</a>", escape_html(&url)))
            .unwrap_or_default();
        plain(format!("⚠️ {}{open_in_ppm}", escape_html(&fail.error)));
    }

    /// A button on one of the Assistant's cards: the toast to show, after acting. `drop_group` spends the card's codes;
    /// `mint` makes another button of the same card (the confirm message's Yes and Cancel).
    #[allow(clippy::too_many_arguments)]
    pub async fn press(
        &self,
        chat: &str,
        press: &CardPress,
        drop_group: &(dyn Fn() + Sync),
        ask: &(dyn Fn(&str, &str) -> String + Sync),
        mint: &(dyn Fn(CardPress) -> String + Sync),
        say: &(dyn Fn(Say) + Sync),
    ) -> String {
        match press.op.as_str() {
            "dismiss" => match self.actions.dismiss(&press.card_id, json!({"rev":press.rev}), Self::actor(chat, None, None)).await {
                Ok(()) => {
                    drop_group();
                    match self.actions.get(&press.card_id).await {
                        Some(card) if card["status"] == "answered" || card["status"] == "resolved" => "Already answered; follow-ups cleared.".into(),
                        Some(card) if super::super::card_store::truthy(&card["answer"]["withdrawn"]) => "Withdrawn; follow-ups cleared.".into(),
                        _ => "Dismissed.".into(),
                    }
                }
                Err(f) if f.error == "already_answered" => "This card was already answered or dismissed.".into(),
                Err(f) => units_prefix(f.question.as_deref().unwrap_or(&f.error), TOAST_MAX_UNITS),
            },
            "resume_pair" => match self.actions.resume_pair(&press.card_id).await {
                Ok(()) => {
                    drop_group();
                    "They can keep talking now; PPM told them to resend what was held.".into()
                }
                Err(e) => units_prefix(&e, TOAST_MAX_UNITS),
            },
            "ok" | "choose" | "send_choices" => {
                // The card is checked again by the action (still open, still offering this choice): a code outlives
                // nothing but the card's own state.
                let mut body = match press.op.as_str() {
                    "ok" => json!({"draftSha256": press.draft_sha256}),
                    // A multi-select card sends what is ticked now, never what the button was drawn with.
                    "send_choices" => json!({"optionIds": self.ticked_on(chat, &press.card_id)}),
                    _ => json!({"optionId": press.option_id}),
                };
                if let Some(rev) = press.rev {
                    body["rev"] = json!(rev);
                }
                if press.confirmed {
                    body["confirmed"] = json!(true);
                }
                let result = if press.op == "ok" {
                    self.actions.ok(&press.card_id, body, Self::actor(chat, None, None)).await
                } else {
                    self.actions.choose(&press.card_id, body, Self::actor(chat, None, None)).await
                };
                // A button that cannot be undone: the first press asks again with what it does, and the card's own
                // buttons stay alive (Cancel leaves the card waiting as it was).
                if let Err(f) = &result {
                    if f.error == crate::assistant::card_actions::CONFIRM_IRREVERSIBLE && !press.confirmed {
                        let yes = mint(CardPress { confirmed: true, ..press.clone() });
                        let no = mint(CardPress { op: "confirm_cancel".into(), ..press.clone() });
                        say(Say {
                            html: confirm_html(f.question.as_deref().unwrap_or("This cannot be undone.")),
                            markup: Some(json!({"inline_keyboard": [[{"text": CONFIRM_YES, "callback_data": yes}, {"text": CONFIRM_CANCEL, "callback_data": no}]]})),
                        });
                        return CONFIRM_TOAST.into();
                    }
                }
                // A forward that failed opened the card again with a note that sends it out once more with fresh
                // buttons; these codes are spent with the card's old copy either way.
                match result {
                    Ok(sent) => {
                        drop_group();
                        self.forget_ticks(chat, &press.card_id);
                        let said = if sent.to == "manager" {
                            format!("Sent to the {} manager.", sent.project_name.as_deref().filter(|p| !p.is_empty()).unwrap_or("project"))
                        } else {
                            "Sent.".into()
                        };
                        pressed_toast(&sent.card, &said)
                    }
                    Err(f) => {
                        // Too few or too many ticked: the buttons stay, so the user can tick again.
                        if f.status != 502 && f.error != "choice_count" {
                            drop_group();
                        }
                        units_prefix(f.question.as_deref().unwrap_or(&f.error), TOAST_MAX_UNITS)
                    }
                }
            }
            "confirm_cancel" => CONFIRM_CANCELLED.into(),
            "send_anyway" => {
                drop_group();
                let waiting = {
                    let mut all = self.pending.lock().unwrap();
                    let found = press.pending_id.as_deref().and_then(|id| all.iter().position(|w| w.id == id && w.chat == chat && w.card_id == press.card_id));
                    found.map(|i| all.remove(i))
                };
                let Some(w) = waiting else { return "This button is no longer valid.".into() };
                // Looked at as it is now, not as it was when the question was asked.
                let now = self.actions.get(&press.card_id).await;
                if let Some(card) = now.as_ref().filter(|c| card_decided(c)) {
                    let fail = Fail { status: 409, error: "already_answered".into(), card: Some(card.clone()), question: None };
                    self.answered(chat, &press.card_id, Err(fail), w.text, w.extras, ask, say);
                    return "Not sent.".into();
                }
                // A card still waiting: its age only, so a card decided in the meantime is refused by the action too.
                // A card answered only in words: the conversation goes on, which only `force` sends.
                let extra = if now.as_ref().is_some_and(|c| c["status"] != "open") { ("force", true) } else { ("confirmAge", true) };
                let result = self
                    .actions
                    .reply(&press.card_id, Self::body(&w.text, &w.extras, Some(extra)), Self::actor(chat, None, w.extras.message_id))
                    .await;
                let ok = result.is_ok();
                self.answered(chat, &press.card_id, result, w.text, w.extras, ask, say);
                if ok { "Sent.".into() } else { "Not sent.".into() }
            }
            "approve" | "revert" => {
                drop_group();
                let Some(hash) = press.rules_hash.as_deref().filter(|h| !h.is_empty()) else {
                    return "This button is no longer valid.".into();
                };
                let project = press.project_name.as_deref().filter(|p| !p.is_empty());
                if project.is_none() && press.rules_scope.is_none() {
                    return "This button is no longer valid.".into();
                }
                let result = if let Some((kind, id)) = &press.rules_scope {
                    self.actions.decide_layer(kind, id, &press.op, hash).await
                } else {
                    self.actions.decide_rules(project.unwrap_or(""), &press.op, hash).await
                };
                match result {
                    Ok(()) => if press.op == "approve" { "Change approved.".into() } else { "Change reverted.".into() },
                    Err(msg) => {
                        let text = if msg.trim().is_empty() { "Could not decide the change." } else { &msg };
                        units_prefix(text, TOAST_MAX_UNITS)
                    }
                }
            }
            "lesson_save" | "lesson_reject" | "lesson_remove" | "lesson_keep" | "lesson_lock" | "lesson_save_all" | "lesson_review_each" => {
                drop_group();
                let Some((item, target)) = &press.lesson else { return "This button is no longer valid.".into() };
                // A card answered in PPM (or by another press) keeps its old buttons on Telegram: they decide nothing.
                if !self.actions.get(&press.card_id).await.is_some_and(|c| c["status"] == "open") {
                    return "This card was already answered.".into();
                }
                let action = press.op.trim_start_matches("lesson_");
                match self.actions.lesson(item, action, target).await {
                    Ok(said) => said,
                    Err(msg) => units_prefix(if msg.trim().is_empty() { "Could not decide the lesson." } else { &msg }, TOAST_MAX_UNITS),
                }
            }
            _ => {
                drop_group();
                "This button is no longer valid.".into()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type Calls = Arc<Mutex<Vec<String>>>;

    struct Fake {
        card: Mutex<Value>,
        calls: Calls,
        reply: Mutex<Vec<Result<Sent, Fail>>>,
        rules: Mutex<Vec<Result<(), String>>>,
    }
    impl Fake {
        fn sent(to: &'static str) -> Result<Sent, Fail> {
            Ok(Sent { card: json!({}), to, project_name: Some("ppm".into()) })
        }
        fn log(&self, what: String) {
            self.calls.lock().unwrap().push(what);
        }
    }
    struct Shared(Arc<Fake>);
    impl Actions for Shared {
        fn find(&self, chat: &str, message_id: i64) -> BoxFut<Option<Value>> {
            let (me, hit) = (self.0.clone(), chat == "5" && message_id == 77);
            Box::pin(async move { hit.then(|| me.card.lock().unwrap().clone()) })
        }
        fn get(&self, _: &str) -> BoxFut<Option<Value>> {
            let me = self.0.clone();
            Box::pin(async move { Some(me.card.lock().unwrap().clone()) })
        }
        fn ok(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
            self.0.log(format!("ok {id} {body} {}", actor.channel));
            let r = self.0.reply.lock().unwrap().remove(0);
            Box::pin(async move { r })
        }
        fn choose(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
            self.0.log(format!("choose {id} {body} {}", actor.channel));
            let r = self.0.reply.lock().unwrap().remove(0);
            Box::pin(async move { r })
        }
        fn reply(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
            self.0.log(format!("reply {id} {body} {:?}/{:?}", actor.telegram_reply_to, actor.telegram_message_id));
            let r = self.0.reply.lock().unwrap().remove(0);
            Box::pin(async move { r })
        }
        fn decide_rules(&self, project: &str, action: &str, hash: &str) -> BoxFut<Result<(), String>> {
            self.0.log(format!("decide_rules {project} {action} {hash}"));
            let r = self.0.rules.lock().unwrap().remove(0);
            Box::pin(async move { r })
        }
        fn decide_layer(&self, kind: &str, id: &str, action: &str, hash: &str) -> BoxFut<Result<(), String>> {
            self.0.log(format!("decide_layer {kind}/{id} {action} {hash}"));
            let r = self.0.rules.lock().unwrap().remove(0);
            Box::pin(async move { r })
        }
    }

    #[tokio::test]
    async fn a_lesson_button_on_a_card_already_answered_decides_nothing() {
        let press = CardPress {
            card_id: "c1".into(),
            op: "lesson_remove".into(),
            lesson: Some(("li-1".into(), "memory".into())),
            ..CardPress::default()
        };
        let (answered, _) = rig(json!({"id":"c1","status":"answered"}), vec![]);
        assert_eq!(answered.press("5", &press, &|| (), &|_, _| String::new(), &|_| String::new(), &|_| ()).await, "This card was already answered.");
        // An open card reaches the lesson action (which this rig does not have).
        let (open, _) = rig(json!({"id":"c1","status":"open"}), vec![]);
        assert_eq!(open.press("5", &press, &|| (), &|_, _| String::new(), &|_| String::new(), &|_| ()).await, "lessons are not available");
    }

    fn rig(card: Value, replies: Vec<Result<Sent, Fail>>) -> (CardReplies, Arc<Fake>) {
        let fake = Arc::new(Fake { card: Mutex::new(card), calls: Calls::default(), reply: Mutex::new(replies), rules: Mutex::new(vec![]) });
        (CardReplies::new(Box::new(Shared(fake.clone()))), fake)
    }
    fn msg(text: &str) -> CardReplyMessage {
        CardReplyMessage { text: text.into(), images: vec![], reply_to_message_id: 77, message_id: Some(78), not_the_users: false, voice: None, files: vec![] }
    }
    fn fail(error: &str, status: u16, question: Option<&str>, card: Option<Value>) -> Result<Sent, Fail> {
        Err(Fail { status, error: error.into(), card, question: question.map(str::to_owned) })
    }
    async fn reply(r: &CardReplies, m: CardReplyMessage) -> (bool, Vec<Say>) {
        let said = Mutex::new(vec![]);
        let handled = r.reply("5", m, &|c, p| format!("code:{c}:{p}"), &|s| said.lock().unwrap().push(s)).await;
        (handled, said.into_inner().unwrap())
    }

    /// A typed "ok" refused because the card takes no OK on the phone says where to press it, with the card's link in PPM;
    /// any other refusal is said as before, with no link.
    #[tokio::test]
    async fn a_refused_ok_word_says_where_to_press_with_the_cards_link() {
        use crate::assistant::card_actions::{OK_WORD_HIDDEN, PRESS_TOO_LONG_FOR_TELEGRAM};
        for why in [PRESS_TOO_LONG_FOR_TELEGRAM, OK_WORD_HIDDEN] {
            let (r, _) = rig(json!({"id":"c1","status":"open"}), vec![fail(why, 400, None, None)]);
            let r = r.with_card_link(Arc::new(|id| Some(format!("https://ppm.example/waiting?card={id}"))));
            let (_, said) = reply(&r, msg("ok")).await;
            let html = &said[0].html;
            assert!(html.starts_with("⚠️ "), "{html}");
            assert!(html.contains("<a href=\"https://ppm.example/waiting?card=c1\">Open this card in PPM</a>"), "{html}");
        }
        let (r, _) = rig(json!({"id":"c1","status":"open"}), vec![fail("text is required", 400, None, None)]);
        let r = r.with_card_link(Arc::new(|id| Some(format!("https://ppm.example/waiting?card={id}"))));
        let (_, said) = reply(&r, msg("ok")).await;
        assert_eq!(said[0].html, "⚠️ text is required");
    }

    #[test]
    fn decided_means_a_decision_not_words() {
        let c = |v: Value| card_decided(&v);
        assert!(!c(json!({"status":"open"})) && !c(json!({"status":"info"})));
        assert!(c(json!({"status":"dismissed","answer":{"by":"user"}})));
        assert!(!c(json!({"status":"dismissed","answer":{"withdrawn":{"reason":"x"}}})));
        assert!(c(json!({"status":"resolved"})) && c(json!({"status":"gone"})));
        assert!(!c(json!({"status":"answered","answer":{"by":"user","text":"hi"}})));
        assert!(c(json!({"status":"answered","answer":{"ok":true}})));
        assert!(c(json!({"status":"answered","answer":{"choice":"a"}})));
        assert!(c(json!({"status":"answered","answer":{"approved":false}})));
        assert!(c(json!({"status":"answered","answer":null})));
    }

    #[tokio::test]
    async fn a_reply_to_a_card_is_answered_a_stranger_is_not_and_a_forward_is_refused() {
        let (r, fake) = rig(json!({"id":"c1","status":"open"}), vec![Fake::sent("manager")]);
        let (handled, said) = reply(&r, msg("yes do it")).await;
        assert!(handled);
        assert!(said[0].html.starts_with("Sent to the <b>ppm</b> manager, word for word. If the manager answers"));
        assert_eq!(fake.calls.lock().unwrap()[0], r#"reply c1 {"text":"yes do it"} Some(77)/Some(78)"#);
        // Another message is no card's.
        let said = Mutex::new(vec![]);
        let other = CardReplyMessage { reply_to_message_id: 5, ..msg("x") };
        assert!(!r.reply("5", other, &|_, _| String::new(), &|s| said.lock().unwrap().push(s)).await);
        // A forward and an empty message are told, never sent.
        let (_, said) = reply(&r, CardReplyMessage { not_the_users: true, ..msg("x") }).await;
        assert!(said[0].html.starts_with("A forwarded message cannot answer a card"));
        let (_, said) = reply(&r, msg("  ")).await;
        assert_eq!(said[0].html, "To answer a card, reply to it with text, a photo or a file.");
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_decided_card_is_refused_in_one_line_and_an_old_one_asks_then_sends_anyway() {
        let decided = json!({"id":"c1","status":"answered","answer":{"ok":true}});
        let (r, _) = rig(decided.clone(), vec![fail("confirm", 409, Some("old?"), Some(decided))]);
        assert_eq!(reply(&r, msg("late")).await.1[0].html, CLOSED_CARD_NOT_SENT);

        let open = json!({"id":"c1","status":"open"});
        let (r, fake) = rig(open, vec![fail("confirm", 409, Some("This card is 2 days old. Send anyway?"), Some(json!({"status":"open"}))), Fake::sent("assistant")]);
        let (_, said) = reply(&r, msg("hello <b>")).await;
        assert_eq!(said[0].html, "This card is 2 days old. Send anyway?");
        let code = said[0].markup.as_ref().unwrap()["inline_keyboard"][0][0]["callback_data"].as_str().unwrap().to_owned();
        let pending_id = code.rsplit(':').next().unwrap().to_owned();
        let press = CardPress { card_id: "c1".into(), op: "send_anyway".into(), pending_id: Some(pending_id.clone()), ..CardPress::default() };
        let said = Mutex::new(vec![]);
        let spent = Mutex::new(0);
        let toast = r.press("5", &press, &|| *spent.lock().unwrap() += 1, &|_, _| String::new(), &|_| String::new(), &|s| said.lock().unwrap().push(s)).await;
        assert_eq!(toast, "Sent.");
        assert_eq!(said.lock().unwrap()[0].html, "Sent to the Assistant.");
        assert!(fake.calls.lock().unwrap()[1].contains(r#""confirmAge":true"#) && fake.calls.lock().unwrap()[1].contains("hello <b>"));
        // The question is spent: pressing again is no longer valid, and so is another chat's.
        let again = r.press("5", &press, &|| (), &|_, _| String::new(), &|_| String::new(), &|_| ()).await;
        assert_eq!(again, "This button is no longer valid.");
    }

    #[tokio::test]
    async fn send_anyway_on_a_card_decided_meanwhile_is_refused_and_one_answered_in_words_is_forced() {
        let (r, _) = rig(json!({"id":"c1","status":"open"}), vec![fail("confirm", 409, Some("q?"), Some(json!({"status":"open"})))]);
        let code = reply(&r, msg("w")).await.1[0].markup.clone().unwrap()["inline_keyboard"][0][0]["callback_data"].as_str().unwrap().to_owned();
        let id = code.rsplit(':').next().unwrap().to_owned();
        let press = CardPress { card_id: "c1".into(), op: "send_anyway".into(), pending_id: Some(id), ..CardPress::default() };
        // Decided while the question waited.
        let (r2, _) = rig(json!({"id":"c1","status":"dismissed","answer":{"by":"user"}}), vec![]);
        r2.pending.lock().unwrap().extend(r.pending.lock().unwrap().drain(..));
        let said = Mutex::new(vec![]);
        let toast = r2.press("5", &press, &|| (), &|_, _| String::new(), &|_| String::new(), &|s| said.lock().unwrap().push(s)).await;
        assert_eq!(toast, "Not sent.");
        assert_eq!(said.lock().unwrap()[0].html, CLOSED_CARD_NOT_SENT);

        // Answered only in words: force.
        let (r3, fake) = rig(json!({"id":"c1","status":"answered","answer":{"by":"user","text":"x"}}), vec![Fake::sent("manager")]);
        r3.pending.lock().unwrap().push(Waiting { id: "p".into(), chat: "5".into(), card_id: "c1".into(), text: "more".into(), extras: Extras { images: vec![], message_id: None, voice: None, files: vec![] } });
        let press = CardPress { pending_id: Some("p".into()), ..press };
        assert_eq!(r3.press("5", &press, &|| (), &|_, _| String::new(), &|_| String::new(), &|_| ()).await, "Sent.");
        assert!(fake.calls.lock().unwrap()[0].contains(r#""force":true"#));
    }

    #[tokio::test]
    async fn ok_and_choose_toast_the_outcome_and_keep_codes_alive_after_a_bad_gateway() {
        let (r, fake) = rig(json!({}), vec![Fake::sent("manager"), fail("Could not reach the chat", 502, None, None), fail("already_answered", 409, Some("Answered 3 min ago."), None), Fake::sent("assistant")]);
        let spent = Mutex::new(0);
        let ok = CardPress { card_id: "c1".into(), op: "ok".into(), draft_sha256: Some("ab".into()), ..CardPress::default() };
        async fn go(r: &CardReplies, spent: &Mutex<i32>, p: &CardPress) -> String {
            r.press("5", p, &|| *spent.lock().unwrap() += 1, &|_, _| String::new(), &|_| String::new(), &|_| ()).await
        }
        assert_eq!(go(&r, &spent, &ok).await, "Sent to the ppm manager.");
        assert_eq!(*spent.lock().unwrap(), 1);
        assert_eq!(go(&r, &spent, &ok).await, "Could not reach the chat");
        assert_eq!(*spent.lock().unwrap(), 1, "a 502 leaves the codes for another press");
        let choose = CardPress { op: "choose".into(), option_id: Some("o1".into()), draft_sha256: None, ..ok.clone() };
        assert_eq!(go(&r, &spent, &choose).await, "Answered 3 min ago.");
        assert_eq!(*spent.lock().unwrap(), 2);
        assert_eq!(go(&r, &spent, &ok).await, "Sent.");
        assert_eq!(fake.calls.lock().unwrap()[0], r#"ok c1 {"draftSha256":"ab"} telegram"#);
        assert_eq!(fake.calls.lock().unwrap()[2], r#"choose c1 {"optionId":"o1"} telegram"#);
    }

    /// The first press on an irreversible button sends a confirm message with Yes and Cancel (minted as the card's own
    /// buttons); Yes presses again with `confirmed`; Cancel acts on nothing. The version a button was drawn for travels.
    #[tokio::test]
    async fn an_irreversible_button_is_confirmed_in_a_message_below() {
        let confirm = Fail {
            status: 409,
            error: crate::assistant::card_actions::CONFIRM_IRREVERSIBLE.into(),
            card: None,
            question: Some("This cannot be undone. “Restore 1.4”: Puts 1.4 back now".into()),
        };
        let (r, fake) = rig(json!({"id":"c1"}), vec![Err(confirm), Fake::sent("manager")]);
        let minted: Mutex<Vec<CardPress>> = Mutex::default();
        let said: Mutex<Vec<Say>> = Mutex::default();
        let spent = Mutex::new(0);
        let press = CardPress { card_id: "c1".into(), op: "choose".into(), option_id: Some("back".into()), rev: Some(2), ..CardPress::default() };
        let mint = |p: CardPress| {
            minted.lock().unwrap().push(p.clone());
            format!("code-{}", minted.lock().unwrap().len())
        };
        let toast = r.press("5", &press, &|| *spent.lock().unwrap() += 1, &|_, _| String::new(), &mint, &|s| said.lock().unwrap().push(s)).await;
        assert_eq!(toast, CONFIRM_TOAST);
        assert_eq!(*spent.lock().unwrap(), 0, "the card's buttons stay alive");
        let said = said.into_inner().unwrap();
        assert_eq!(said[0].html, "⚠️ <b>This cannot be undone. “Restore 1.4”: Puts 1.4 back now</b>\n<i>Press “Yes, do it” to go ahead, or Cancel.</i>");
        assert_eq!(said[0].markup.as_ref().unwrap()["inline_keyboard"][0][0], json!({"text":"Yes, do it","callback_data":"code-1"}));
        let minted = minted.into_inner().unwrap();
        assert!(minted[0].confirmed && minted[0].op == "choose" && minted[0].rev == Some(2));
        assert_eq!(minted[1].op, "confirm_cancel");
        let toast = r.press("5", &minted[0], &|| *spent.lock().unwrap() += 1, &|_, _| String::new(), &|_| String::new(), &|_| ()).await;
        assert_eq!(toast, "Sent to the ppm manager.");
        assert_eq!(r.press("5", &minted[1], &|| (), &|_, _| String::new(), &|_| String::new(), &|_| ()).await, CONFIRM_CANCELLED);
        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(calls, vec![
            r#"choose c1 {"optionId":"back","rev":2} telegram"#.to_owned(),
            r#"choose c1 {"optionId":"back","rev":2,"confirmed":true} telegram"#.to_owned(),
        ]);
    }

    /// A reply that only picks a button gets the card back with its buttons and "Send my words instead"; the words wait.
    /// Words that say more, or come with a photo, go to the manager as before.
    #[tokio::test]
    async fn a_reply_that_only_picks_a_button_gets_the_card_back() {
        let card = json!({"id":"c1","status":"open","kind":"urgent","okOffered":true,"title":"Site down","payload":{"options":[
            {"id":"back","label":"Restore 1.4","description":"Puts 1.4 back now"},{"id":"wait","label":"Patch 1.5","description":"Patch by 20:00"}]}});
        let (r, fake) = rig(card, vec![Fake::sent("manager"), Fake::sent("manager")]);
        let offered: Arc<Mutex<Vec<(String, i64, Value)>>> = Arc::default();
        let off = offered.clone();
        let pick: Pick = Arc::new(|card, text| Box::pin(async move { crate::assistant::card_reply_pick::quick_pick(&card, &text) }));
        let offer: Offer = Arc::new(move |_chat, _card, head, reply_to, row| {
            off.lock().unwrap().push((head.to_owned(), reply_to, row));
            true
        });
        let r = r.with_reoffer(pick, offer);
        let (handled, said) = reply(&r, CardReplyMessage { message_id: Some(90), ..msg("2") }).await;
        assert!(handled && said.is_empty());
        let got = offered.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert!(got[0].0.contains("“Patch 1.5”"));
        assert_eq!(got[0].1, 90, "under the user's own message");
        assert_eq!(got[0].2[0]["text"], "Send my words instead");
        assert!(fake.calls.lock().unwrap().is_empty(), "the words were not sent");
        // More than a pick: sent as words.
        let (handled, _) = reply(&r, msg("patch 1.5 but only after 21:00")).await;
        assert!(handled);
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
        assert_eq!(offered.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_toast_is_cut_at_180_units() {
        assert_eq!(units_prefix(&"é".repeat(300), 180).chars().count(), 180);
        assert_eq!(units_prefix(&"😀".repeat(300), 180).chars().count(), 90);
    }

    #[tokio::test]
    async fn approve_and_revert_decide_manager_rules_or_org_layer_and_report_errors() {
        let (r, fake) = rig(json!({}), vec![]);
        *fake.rules.lock().unwrap() = vec![
            Ok(()),
            Ok(()),
            Err("That rules change is no longer waiting".into()),
            Err(String::new()),
        ];
        let spent = Mutex::new(0);
        async fn go(r: &CardReplies, spent: &Mutex<i32>, p: &CardPress) -> String {
            r.press("5", p, &|| *spent.lock().unwrap() += 1, &|_, _| String::new(), &|_| String::new(), &|_| ()).await
        }

        // Missing hash or missing both project and scope -> invalid.
        let invalid = CardPress { card_id: "r1".into(), op: "approve".into(), ..CardPress::default() };
        assert_eq!(go(&r, &spent, &invalid).await, "This button is no longer valid.");
        assert_eq!(*spent.lock().unwrap(), 1);

        // Manager rules approve.
        let mgr_approve = CardPress {
            card_id: "r1".into(),
            op: "approve".into(),
            rules_hash: Some("h1".into()),
            project_name: Some("ppm".into()),
            ..CardPress::default()
        };
        assert_eq!(go(&r, &spent, &mgr_approve).await, "Change approved.");

        // Org layer revert.
        let layer_revert = CardPress {
            card_id: "r2".into(),
            op: "revert".into(),
            rules_hash: Some("h2".into()),
            rules_scope: Some(("department".into(), "eng".into())),
            ..CardPress::default()
        };
        assert_eq!(go(&r, &spent, &layer_revert).await, "Change reverted.");

        // Error message propagated; empty error falls back to default copy.
        assert_eq!(go(&r, &spent, &mgr_approve).await, "That rules change is no longer waiting");
        assert_eq!(go(&r, &spent, &layer_revert).await, "Could not decide the change.");

        assert_eq!(
            *fake.calls.lock().unwrap(),
            vec![
                "decide_rules ppm approve h1",
                "decide_layer department/eng revert h2",
                "decide_rules ppm approve h1",
                "decide_layer department/eng revert h2",
            ]
        );
    }
}

#[cfg(test)]
mod pressed_toast_tests {
    use super::*;
    use serde_json::json;

    fn answered(answer: Value) -> Value {
        json!({"status": "answered", "answer": answer})
    }

    #[test]
    fn names_what_was_pressed_before_where_it_went() {
        let said = "Sent to the nxsys manager.";
        assert_eq!(
            pressed_toast(&answered(json!({"by": "user", "channel": "telegram", "at": 1, "choice": {"id": "a", "label": "Ship\n tonight"}})), said),
            "You chose \"Ship tonight\". Sent to the nxsys manager."
        );
        assert_eq!(pressed_toast(&answered(json!({"by": "user", "channel": "telegram", "at": 1, "ok": true})), said), "You gave your OK. Sent to the nxsys manager.");
        assert_eq!(pressed_toast(&answered(json!({"by": "user", "channel": "telegram", "at": 1})), "Sent."), "Sent.");
    }

    #[test]
    fn shows_a_labels_hidden_characters_as_its_button_did() {
        assert_eq!(
            pressed_toast(&answered(json!({"by": "user", "channel": "telegram", "at": 1, "choice": {"id": "a", "label": "Ship\u{202e} tonight"}})), "Sent."),
            "You chose \"Ship⟨U+202E⟩ tonight\". Sent."
        );
    }

    #[test]
    fn fits_telegrams_200_characters_keeping_where_it_went_whole() {
        let toast = pressed_toast(&answered(json!({"by": "user", "channel": "telegram", "at": 1, "choice": {"id": "a", "label": "x".repeat(300)}})), "Sent to the nxsys manager.");
        assert!(toast.chars().count() <= 200);
        assert!(toast.ends_with("…\". Sent to the nxsys manager."), "{toast}");
    }
}
