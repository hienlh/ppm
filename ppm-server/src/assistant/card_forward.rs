//! The user's own words, from a reply to one of the Assistant's cards or their OK on its draft, forwarded word for word to
//! the card's manager chat (TS `forward-verbatim.ts`). The block that says who wrote them is built here and nowhere else
//! (`forward_blocks.rs`): it names the card by id and carries what PPM checked, never the card's title.
//!
//! A card no chat filed (PPM raised it itself: the handed-off work checker, a manager turn that stopped) is one the manager
//! never saw, so it goes along as a second block. Forwarding is the user writing: the pair counts start again, the main
//! Assistant session hears about it on its next turn, and the session trace records which device or Telegram chat sent it.
//! A card that belongs to no manager chat (a digest, a rules or budget card) has nobody to forward to: a Telegram reply to
//! one goes to the Assistant as an ordinary message instead.
use super::card_actions::{replies_to_manager, Forward, Forwarded, How};
use super::card_images::{ValidImage, WrittenImage};
use super::card_notes::{CardAnswerNote, NoteChannel, NotedCardAnswer};
use super::forward_blocks::{card_context_for_chat, card_context_from, CardContext, UserWords};
use super::card_followup_tracker::{Expect, FollowupHandle, Origin};
use super::telegram::ports::{BoxFut, Delivery, DeliverWords, Delivered, Image};
use super::telegram::documents::with_sent_files;
use super::telegram::voice_card::{encode_voice_part, VoicePart};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

/// The chat a card came from, with its project as PPM lists it now.
#[derive(Clone, Debug, PartialEq)]
pub struct ForwardTarget {
    pub session_id: String,
    pub provider_id: String,
    pub project_name: String,
    pub project_path: String,
}

/// What forwarding needs from the running server.
pub trait ForwardEnv: Send + Sync {
    fn now(&self) -> i64;
    /// The card's manager chat as it is now; `None` when the chat or its project is gone.
    fn manager_target(&self, card: &Value) -> BoxFut<Option<ForwardTarget>>;
    fn deliver(&self, words: DeliverWords) -> BoxFut<Result<Delivered, String>>;
    /// An ordinary message from the user to the main Assistant session, typed on Telegram; `card` is the one it replies to.
    /// `files`: the saved files the message names, which the main session may then read unasked.
    fn send_to_assistant(&self, text: String, card: Value, images: Vec<Image>, files: Vec<std::path::PathBuf>) -> BoxFut<Result<(), String>>;
    fn user_wrote(&self, session_id: &str);
    /// Where the user wrote from (a PPM tab, a Telegram chat), so a manager's `open_for_user` opens on that device.
    fn note_device(&self, _session_id: &str, _actor: &super::card_actions::Actor) {}
    fn main_session(&self) -> BoxFut<Option<String>>;
    /// One answer for the main Assistant session's next turn (`card_notes`).
    fn note(&self, main_session: &str, note: CardAnswerNote);
    fn trace(&self, session_id: &str, provider_id: &str, payload: Value);
    /// Writes a reply's images where the manager chat can read them.
    fn write_images(&self, images: &[ValidImage]) -> std::io::Result<Vec<WrittenImage>>;
    /// Removes images written for words that never went out; nothing refers to them.
    fn discard_images(&self, paths: &[PathBuf]);
    /// Starts following the turn that will answer words sent under `client_message_id` (TS `expectFollowup`); none when
    /// nothing follows replies in this process.
    fn expect_followup(&self, _input: Expect) -> Option<FollowupHandle> {
        None
    }
    /// Whether this process can wake a project's manager for an OK on the handed-off work checker's card.
    fn can_wake_checker(&self) -> bool {
        false
    }
    /// One wake of the project's manager the user asked for (TS `wakeManager` with the user as actor and
    /// `overBudgetOnce`), carrying `lines` before its news, announced under `client_message_id`.
    fn checker_wake(&self, _project_key: &str, _lines: Vec<String>, _client_message_id: String) -> BoxFut<CheckerWake> {
        Box::pin(async { CheckerWake::Refused { reason: "no_chat", error: None } })
    }
}

/// How a wake for a checker card went (TS `DeliverOutcome`).
#[derive(Clone, Debug, PartialEq)]
pub enum CheckerWake {
    Sent { session_id: String, delivered: String },
    /// `reason`: `no_session`, `budget`, `busy`, `no_chat`, `nothing` or `error`.
    Refused { reason: &'static str, error: Option<String> },
}

fn refused_text(reason: &str) -> &'static str {
    match reason {
        "no_session" => "this project has no manager chat any more",
        "budget" => "PPM has sent this project's manager its most wakes for the hour or the day",
        "busy" => "the manager chat is busy",
        "no_chat" => "no chat layer runs in this process",
        "nothing" => "there was nothing to send",
        _ => "the send failed",
    }
}

/// The user's OK on a card the handed-off work checker raised (TS `checker-card-ok.ts`). The checker posts such a card
/// only when it could not wake the manager, so the OK means "tell the manager now": the card's findings go to it as one
/// wake the user asked for, which first lifts the project's pause and goes even past the hourly and daily caps, once. The
/// rest is what forwarding the user's words does, minus the Assistant's note: the wake goes out under a `card-` client id
/// (an OK queued behind a running turn stays pending until a turn opens with it), the pair counts start again, and the
/// session trace records who pressed it, where.
pub async fn wake_for_checker_card(card: &Value, actor: &super::card_actions::Actor, env: &dyn ForwardEnv) -> Forwarded {
    let Some(key) = card["projectKey"].as_str().filter(|k| !k.is_empty()) else {
        return Forwarded::Failed("This card names no project".into());
    };
    let client_message_id = format!("card-{}", uuid::Uuid::new_v4());
    let lines = crate::tasks::child_check::findings::checker_card_wake_lines(card, &actor.channel);
    let (session_id, delivered) = match env.checker_wake(key, lines, client_message_id.clone()).await {
        CheckerWake::Sent { session_id, delivered } => (session_id, delivered),
        CheckerWake::Refused { reason, error: Some(error) } => return Forwarded::Failed(format!("{} ({error})", refused_text(reason))),
        CheckerWake::Refused { reason, error: None } => return Forwarded::Failed(refused_text(reason).to_owned()),
    };
    env.user_wrote(&session_id);
    let provider = env.manager_target(card).await.map(|t| t.provider_id).unwrap_or_else(|| "claude".into());
    let mut payload = json!({"cardId":card["id"],"channel":actor.channel,"ok":true,"wake":true});
    if let Some(d) = &actor.device_id {
        payload["deviceId"] = json!(d);
    }
    if let Some(f) = &actor.fetch_site {
        payload["fetchSite"] = json!(f);
    }
    if let Some(t) = &actor.telegram_chat_id {
        payload["telegramChatId"] = json!(t);
    }
    env.trace(&session_id, &provider, payload);
    Forwarded::Manager {
        project_name: card["projectName"].as_str().unwrap_or("").to_owned(),
        session_id,
        delivered: Some(delivered),
        client_message_id: Some(client_message_id),
    }
}

pub fn kind_name(kind: &str) -> &'static str {
    match kind {
        "needs_decision" => "needs-decision",
        "urgent" => "urgent",
        "approval" => "approval",
        "question" => "question",
        "done" => "done",
        "failed" => "failed",
        "digest" => "morning digest",
        "rules_note" => "rules",
        "rules_change" => "rules change",
        "budget" => "messaging pause",
        _ => "card",
    }
}

use super::card_store::truthy;

/// The card's own block for words forwarded on it: full context for a card PPM raised itself (`detected && !chat`),
/// and title-only context (`"filedBy":"chat"`, empty body) for a card a chat filed or mirrored (ppm/205).
pub fn forwarded_card_context(card: &Value) -> Option<CardContext> {
    let id = card["id"].as_str()?;
    let kind = card["kind"].as_str()?;
    let title = card["title"].as_str().unwrap_or("");
    let payload = &card["payload"];
    if truthy(&payload["detected"]) && !truthy(&payload["chat"]) {
        return card_context_from(id, kind, title, card["body"].as_str().unwrap_or(""), &payload["tasks"]);
    }
    card_context_for_chat(id, kind, title)
}

fn discard(env: &dyn ForwardEnv, written: &[WrittenImage]) {
    if !written.is_empty() {
        env.discard_images(&written.iter().map(|w| w.path.clone()).collect::<Vec<_>>());
    }
}

pub async fn forward_user_words(card: &Value, text: &str, how: How, env: &dyn ForwardEnv) -> Forwarded {
    let actor = &how.actor;
    let kind = card["kind"].as_str().unwrap_or("");
    let card_id = card["id"].as_str().unwrap_or("");
    if !replies_to_manager(card) {
        if actor.channel != "telegram" {
            return Forwarded::Failed("This card has no manager chat: write to the Assistant instead.".into());
        }
        let project = card["projectName"].as_str().filter(|p| !p.is_empty()).map(|p| format!(" for {p}")).unwrap_or_default();
        let images: Vec<Image> = how.images.iter().map(|i| Image { data: i.data.clone(), media_type: i.media_type.clone() }).collect();
        // Spoken, the transcript goes as the voice part a voice message to the Assistant always carries.
        let said = match &how.voice {
            Some(v) => encode_voice_part(&VoicePart { path: v["path"].as_str().unwrap_or("").into(), duration_sec: v["durationSec"].as_f64().unwrap_or(0.0), transcript: text.to_owned() }),
            None => text.to_owned(),
        };
        // Files lead the message, so the chat draws them as attachments.
        let message = with_sent_files(&format!("(My reply to the {} card{project}.)\n\n{said}", kind_name(kind)), &how.files);
        return match env.send_to_assistant(message, card.clone(), images, how.files.iter().map(|f| std::path::PathBuf::from(&f.path)).collect()).await {
            Ok(()) => Forwarded::Assistant,
            Err(e) => Forwarded::Failed(e),
        };
    }
    let Some(target) = env.manager_target(card).await else { return Forwarded::Failed("The manager chat this card came from cannot be found any more.".into()) };
    let user_words = UserWords {
        card_id: Some(card_id.to_owned()),
        channel: actor.channel.clone(),
        at_ms: env.now(),
        ok: how.ok,
        draft_sha256: if how.ok { how.draft_sha256.clone().filter(|s| !s.is_empty()) } else { None },
        draft_to: if how.ok && how.draft_sha256.as_deref().is_some_and(|s| !s.is_empty()) { how.draft_to.clone().filter(|s| !s.is_empty()) } else { None },
        choice: if how.ok { None } else { how.choice.clone() },
    };
    let card_context = forwarded_card_context(card);
    // Written only now, with every check passed and the chat found: a reply that goes nowhere leaves no file behind, and
    // one whose send fails below has its files removed again.
    let written = if how.images.is_empty() {
        Vec::new()
    } else {
        match env.write_images(&how.images) {
            Ok(w) => w,
            Err(e) => return Forwarded::Failed(format!("the images could not be saved ({})", if e.to_string().is_empty() { "write failed".into() } else { e.to_string() })),
        }
    };
    // Chosen here, before the send, so the turn it opens can be followed even when the provider names it first.
    let client_message_id = format!("card-{}", uuid::Uuid::new_v4());
    // The words go along so the answer can be shown beside the start of what it answers.
    let following = how.follow_up.as_ref().and_then(Origin::from_value).and_then(|origin| {
        env.expect_followup(Expect { card_id: card_id.to_owned(), client_message_id: client_message_id.clone(), origin, session_id: target.session_id.clone(), reply: Some(text.to_owned()) })
    });
    let delivered = env
        .deliver(DeliverWords {
            target_session_id: target.session_id.clone(),
            provider_id: target.provider_id.clone(),
            project_name: target.project_name.clone(),
            project_path: target.project_path.clone(),
            text: text.to_owned(),
            images: written.clone(),
            voice: how.voice.clone(),
            files: how.files.clone(),
            user_words,
            card_context,
            task_refs: Vec::new(),
            supersede: how.supersede,
            client_message_id,
        })
        .await;
    let delivered = match delivered {
        Ok(d) => d,
        Err(error) => {
            // A send that failed delivered nothing: a reply left followed would wait 12 hours for a turn.
            if let Some(f) = &following {
                f.abandon();
            }
            discard(env, &written);
            return Forwarded::Failed(error);
        }
    };
    if let Some(f) = &following {
        f.attach(match delivered.delivered.as_str() {
            "inserted" => Some(Delivery::Inserted),
            "queued" => Some(Delivery::Queued),
            "started" => Some(Delivery::Started),
            _ => None,
        });
    }
    env.user_wrote(&delivered.session_id);
    env.note_device(&delivered.session_id, actor);
    let mut trace = json!({"cardId":card_id,"channel":actor.channel,"ok":how.ok});
    if let Some((id, _)) = &how.choice {
        trace["choice"] = json!(id);
    }
    if !written.is_empty() {
        trace["imageCount"] = json!(written.len());
    }
    if how.voice.is_some() {
        trace["voice"] = json!(true);
    }
    if !how.files.is_empty() {
        trace["fileCount"] = json!(how.files.len());
    }
    for (key, value) in [("deviceId", &actor.device_id), ("fetchSite", &actor.fetch_site), ("telegramChatId", &actor.telegram_chat_id)] {
        if let Some(v) = value.as_ref().filter(|v| !v.is_empty()) {
            trace[key] = json!(v);
        }
    }
    env.trace(&delivered.session_id, &target.provider_id, trace);
    if let Some(main) = env.main_session().await {
        let answer = if how.ok {
            let draft_to = how.draft_sha256.as_deref().is_some_and(|sha| !sha.is_empty()).then(|| {
                how.draft_to.clone().unwrap_or_else(|| card["payload"]["draft"]["to"].as_str().unwrap_or("").to_owned())
            });
            NotedCardAnswer::Ok { draft_to }
        } else if let Some((id, label)) = &how.choice {
            NotedCardAnswer::Choice { id: id.clone(), label: label.clone() }
        } else {
            NotedCardAnswer::Reply { text: text.to_owned(), voice: how.voice.is_some(), images: written.len() }
        };
        env.note(
            &main,
            CardAnswerNote::Card {
                card_id: card_id.to_owned(),
                at: env.now(),
                channel: NoteChannel::of(&actor.channel),
                answer,
                project_name: target.project_name.clone(),
                to_chat: truthy(&card["payload"]["chat"]),
            },
        );
    }
    Forwarded::Manager { project_name: target.project_name, session_id: delivered.session_id, delivered: Some(delivered.delivered), client_message_id: Some(delivered.client_message_id) }
}

/// The card actions' `Forward` over a live environment.
#[derive(Clone)]
pub struct LiveForward(pub Arc<dyn ForwardEnv>);

impl Forward for LiveForward {
    fn forward(&self, card: &Value, text: &str, how: How) -> BoxFut<Forwarded> {
        let (env, card, text) = (self.0.clone(), card.clone(), text.to_owned());
        Box::pin(async move { forward_user_words(&card, &text, how, env.as_ref()).await })
    }
    fn has_checker_wake(&self) -> bool {
        self.0.can_wake_checker()
    }
    fn wake_for_checker(&self, card: &Value, actor: &super::card_actions::Actor) -> Option<BoxFut<Forwarded>> {
        let (env, card, actor) = (self.0.clone(), card.clone(), actor.clone());
        Some(Box::pin(async move { wake_for_checker_card(&card, &actor, env.as_ref()).await }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::card_actions::Actor;
    use crate::assistant::forward_blocks::UserWords as Uw;
    use std::sync::Mutex;

    /// A string written as `{"$repeat": ["ab ", 3]}` stands for "ab ab ab ".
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

    struct Fake {
        case: Value,
        calls: Mutex<Vec<Value>>,
        /// Set by the tests that follow a reply; the traced cases never do.
        tracker: Option<FollowupTracker>,
    }

    fn uw_json(w: &Uw) -> Value {
        let at = jiff::Timestamp::from_millisecond(w.at_ms).unwrap().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let mut v = json!({"channel":w.channel,"at":at});
        if let Some(c) = &w.card_id {
            v["cardId"] = json!(c);
        }
        if let Some(s) = &w.draft_sha256 {
            v["draftSha256"] = json!(s);
        }
        if let Some(t) = &w.draft_to {
            v["draftTo"] = json!(t);
        }
        if w.ok {
            v["ok"] = json!(true);
        }
        if let Some((id, label)) = &w.choice {
            v["choice"] = json!({"id":id,"label":label});
        }
        v
    }

    fn ctx_json(c: &CardContext) -> Value {
        let mut v = json!({"version":1,"cardId":c.card_id,"kind":c.kind,"title":c.title,"body":c.body});
        if !c.tasks.is_empty() {
            v["tasks"] = Value::Array(
                c.tasks
                    .iter()
                    .map(|t| {
                        let mut x = json!({"taskId":t.task_id,"ref":t.reference,"sessionId":t.session_id});
                        if let Some(title) = &t.title {
                            x["title"] = json!(title);
                        }
                        x
                    })
                    .collect(),
            );
        }
        v
    }

    /// A note as the pinned `NotedCardAnswer` / `CardAnswerNote` print.
    fn note_json(n: &CardAnswerNote) -> Value {
        let channel = |c: &NoteChannel| if *c == NoteChannel::Telegram { "telegram" } else { "ppm" };
        match n {
            CardAnswerNote::Card { card_id, at, channel: c, answer, project_name, to_chat } => {
                let answer = match answer {
                    NotedCardAnswer::Ok { draft_to } => match draft_to {
                        Some(to) => json!({"type":"ok","draftTo":to}),
                        None => json!({"type":"ok"}),
                    },
                    NotedCardAnswer::Choice { id, label } => json!({"type":"choice","id":id,"label":label}),
                    NotedCardAnswer::Reply { text, voice, images } => {
                        let mut v = json!({"type":"reply","text":text});
                        if *voice {
                            v["voice"] = json!(true);
                        }
                        if *images > 0 {
                            v["images"] = json!(images);
                        }
                        v
                    }
                    NotedCardAnswer::Decision { approved } => json!({"type":"decision","approved":approved}),
                    NotedCardAnswer::Dismissed => json!({"type":"dismissed"}),
                };
                json!({"kind":"card","cardId":card_id,"at":at,"channel":channel(c),"answer":answer,"projectName":project_name,"to":if *to_chat {"chat"} else {"manager"}})
            }
            CardAnswerNote::Task { at, channel: c, task_ref, task_id, project_name, voice, to_child } => {
                json!({"kind":"task","at":at,"channel":channel(c),"taskRef":task_ref,"taskId":task_id,"projectName":project_name,"voice":voice,"to":if *to_child {"child"} else {"manager"}})
            }
        }
    }

    impl Fake {
        fn env(&self) -> &Value {
            &self.case["env"]
        }
        fn push(&self, v: Value) {
            self.calls.lock().unwrap().push(v);
        }
    }

    use super::super::card_followup_tracker::{Cancel, Config as FollowConfig, Deps as FollowDeps, FollowupResult, FollowupTracker, TurnEnd};

    impl ForwardEnv for Fake {
        fn expect_followup(&self, input: Expect) -> Option<FollowupHandle> {
            self.tracker.as_ref().map(|t| t.expect(input))
        }
        fn now(&self) -> i64 {
            self.case["now"].as_i64().unwrap_or(1796119200000)
        }
        fn manager_target(&self, card: &Value) -> BoxFut<Option<ForwardTarget>> {
            self.push(json!({"managerTarget":card["id"]}));
            let t = &self.env()["target"];
            let target = if self.env().get("target").is_some_and(Value::is_null) {
                None
            } else {
                let s = |k: &str, d: &str| if t.is_object() { t[k].as_str().unwrap_or(d).to_owned() } else { d.to_owned() };
                Some(ForwardTarget { session_id: s("sessionId", "mgr-1"), provider_id: s("providerId", "claude"), project_name: s("projectName", "ppm"), project_path: s("projectPath", "/work/ppm") })
            };
            Box::pin(async move { target })
        }
        fn deliver(&self, w: DeliverWords) -> BoxFut<Result<Delivered, String>> {
            let mut d = json!({"targetSessionId":w.target_session_id,"providerId":w.provider_id,"projectName":w.project_name,"projectPath":w.project_path,
                "text":w.text,"userWords":uw_json(&w.user_words),"supersede":w.supersede,"clientMessageId":w.client_message_id});
            // Pinned TS 76b70b9d1 attaches cardContext only for PPM-raised cards (filed_by: None);
            // chat-filed title-only context is a ppm-rs deviation (docs/deviations.md), tested separately below.
            if let Some(c) = w.card_context.as_ref().filter(|c| c.filed_by.is_none()) {
                d["cardContext"] = ctx_json(c);
            }
            if !w.images.is_empty() {
                d["images"] = Value::Array(w.images.iter().map(|i| json!({"path":i.path.to_string_lossy(),"mediaType":i.media_type})).collect());
            }
            if let Some(v) = &w.voice {
                d["voice"] = v.clone();
            }
            self.push(json!({"deliver":d}));
            let result = if let Some(error) = self.env()["deliverThrows"].as_str() {
                // The pinned one rethrows; the Rust port has no exceptions, so a send that threw is a failed delivery.
                Err(error.to_owned())
            } else if self.env()["deliver"]["ok"] == false {
                Err(self.env()["deliver"]["error"].as_str().unwrap_or("").to_owned())
            } else if self.env()["deliver"].is_object() {
                let r = &self.env()["deliver"];
                Ok(Delivered { session_id: r["sessionId"].as_str().unwrap_or("").into(), delivered: r["delivered"].as_str().unwrap_or("").into(), client_message_id: r["clientMessageId"].as_str().map_or(w.client_message_id.clone(), str::to_owned) })
            } else {
                Ok(Delivered { session_id: "mgr-1".into(), delivered: "inserted".into(), client_message_id: w.client_message_id.clone() })
            };
            Box::pin(async move { result })
        }
        fn send_to_assistant(&self, text: String, card: Value, images: Vec<Image>, _files: Vec<std::path::PathBuf>) -> BoxFut<Result<(), String>> {
            self.push(json!({"assistant":{"text":text,"card":card["id"],"images":if images.is_empty(){Value::Null}else{Value::Array(images.iter().map(|i|json!(i.media_type)).collect())}}}));
            let result = if self.env()["assistant"]["ok"] == false { Err(self.env()["assistant"]["error"].as_str().unwrap_or("").to_owned()) } else { Ok(()) };
            Box::pin(async move { result })
        }
        fn user_wrote(&self, session_id: &str) {
            self.push(json!({"userWrote":session_id}));
        }
        fn main_session(&self) -> BoxFut<Option<String>> {
            let main = if self.env().get("main").is_some_and(Value::is_null) { None } else { Some(self.env()["main"].as_str().unwrap_or("main-1").to_owned()) };
            Box::pin(async move { main })
        }
        fn note(&self, main: &str, note: CardAnswerNote) {
            self.push(json!({"note":{"session":main,"note":note_json(&note)}}));
        }
        fn trace(&self, session_id: &str, provider_id: &str, payload: Value) {
            self.push(json!({"trace":{"session":session_id,"provider":provider_id,"payload":payload}}));
        }
        fn write_images(&self, images: &[ValidImage]) -> std::io::Result<Vec<WrittenImage>> {
            if let Some(e) = self.env()["writeFails"].as_str() {
                return Err(std::io::Error::other(e.to_owned()));
            }
            Ok(images.iter().enumerate().map(|(n, i)| WrittenImage { data: i.data.clone(), media_type: i.media_type.clone(), path: PathBuf::from(format!("/up/card-{n}.png")) }).collect())
        }
        fn discard_images(&self, paths: &[PathBuf]) {
            self.push(json!({"discard":paths.iter().map(|p|p.to_string_lossy()).collect::<Vec<_>>()}));
        }
        fn can_wake_checker(&self) -> bool {
            true
        }
        fn checker_wake(&self, project_key: &str, lines: Vec<String>, client_message_id: String) -> BoxFut<CheckerWake> {
            self.push(json!({"checkerWake":{"projectKey":project_key,"lines":lines,"clientMessageId":client_message_id}}));
            let answer = match self.env()["checkerWake"]["reason"].as_str() {
                Some("no_session") => CheckerWake::Refused { reason: "no_session", error: None },
                Some(_) => CheckerWake::Refused { reason: "budget", error: self.env()["checkerWake"]["error"].as_str().map(str::to_owned) },
                None => CheckerWake::Sent { session_id: "mgr".into(), delivered: "queued".into() },
            };
            Box::pin(async move { answer })
        }
    }

    fn how_of(c: &Value) -> How {
        let h = &c["how"];
        let a = &h["actor"];
        let actor = Actor {
            channel: a["channel"].as_str().unwrap_or("ppm").into(),
            device_id: a["deviceId"].as_str().map(str::to_owned),
            client_id: a["clientId"].as_str().map(str::to_owned),
            fetch_site: a["fetchSite"].as_str().map(str::to_owned),
            telegram_chat_id: a["telegramChatId"].as_str().map(str::to_owned),
            telegram_reply_to: a["telegramReplyTo"].as_i64(),
            telegram_message_id: a["telegramMessageId"].as_i64(),
        };
        let images = h["images"]
            .as_array()
            .map(|all| {
                all.iter()
                    .map(|i| {
                        use base64::Engine;
                        let data = i["data"].as_str().unwrap_or("");
                        ValidImage { data: data.into(), media_type: i["mediaType"].as_str().unwrap_or("").into(), bytes: base64::engine::general_purpose::STANDARD.decode(data).unwrap_or_default() }
                    })
                    .collect()
            })
            .unwrap_or_default();
        How {
            actor,
            ok: h["ok"] == true,
            choice: h["choice"].as_object().map(|c| (c["id"].as_str().unwrap_or("").into(), c["label"].as_str().unwrap_or("").into())),
            draft_sha256: h["draftSha256"].as_str().map(str::to_owned),
            draft_to: h["draftTo"].as_str().map(str::to_owned),
            supersede: h["supersede"] == true,
            follow_up: None,
            images,
            voice: h.get("voice").filter(|v| v.is_object()).cloned(),
            files: h.get("files").and_then(|f| serde_json::from_value(f.clone()).ok()).unwrap_or_default(),
        }
    }

    fn result_json(f: &Forwarded) -> Value {
        match f {
            Forwarded::Manager { project_name, session_id, delivered, client_message_id } => {
                let mut v = json!({"ok":true,"to":"manager","projectName":project_name,"sessionId":session_id});
                if let Some(d) = delivered {
                    v["delivered"] = json!(d);
                }
                if let Some(id) = client_message_id {
                    v["clientMessageId"] = json!(id);
                }
                v
            }
            Forwarded::Assistant => json!({"ok":true,"to":"assistant"}),
            Forwarded::Failed(e) => json!({"ok":false,"error":e}),
        }
    }

    #[tokio::test]
    async fn the_forward_matches_the_pinned_one() {
        let cases = resolve(serde_json::from_str(include_str!("../../../tests/contracts/forward-traces/forward.json")).unwrap());
        let want: Vec<Value> = serde_json::from_str(include_str!("../../../tests/contracts/forward-traces/forward.golden.json")).unwrap();
        assert_eq!(cases.as_array().unwrap().len(), want.len());
        for (case, want) in cases.as_array().unwrap().iter().zip(&want) {
            let fake = Fake { case: case.clone(), calls: Mutex::new(vec![]), tracker: None };
            let result = forward_user_words(&case["card"], case["text"].as_str().unwrap(), how_of(case), &fake).await;
            let calls = fake.calls.lock().unwrap().clone();
            // The pinned one lets a throwing send escape (a rejected promise) after discarding the images; the port
            // reports it as a failed delivery, which is the same for the caller's `Not sent: …` answer.
            let mut got = json!({"name":case["name"],"result":result_json(&result),"calls":calls});
            let text = got.to_string();
            let re = regex::Regex::new(r"card-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap();
            got = serde_json::from_str(&re.replace_all(&text, "card-<id>")).unwrap();
            let mut want = want.clone();
            if case["env"]["deliverThrows"].is_string() {
                want["result"] = json!({"ok":false,"error":case["env"]["deliverThrows"]});
            }
            assert_eq!(got, want, "{}", case["name"]);
        }
    }

    /// A tracker whose chat is idle, clock fixed and timers inert; what it delivers is kept.
    struct Tracked(Mutex<Vec<Value>>);
    impl FollowDeps for Tracked {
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
            7
        }
        fn set_timer(&self, _: Box<dyn FnOnce() + Send>, _: i64) -> Cancel {
            Box::new(|| {})
        }
        fn deliver(&self, r: FollowupResult) {
            self.0.lock().unwrap().push(r.to_value());
        }
    }

    async fn forward_following(case_at: usize, follow_up: Option<Value>) -> (FollowupTracker, Arc<Tracked>, Forwarded, Vec<Value>) {
        let cases = resolve(serde_json::from_str(include_str!("../../../tests/contracts/forward-traces/forward.json")).unwrap());
        let case = cases[case_at].clone();
        let deps = Arc::new(Tracked(Mutex::new(vec![])));
        let tracker = FollowupTracker::new(deps.clone(), FollowConfig::default());
        let fake = Fake { case: case.clone(), calls: Mutex::new(vec![]), tracker: Some(tracker.clone()) };
        let mut how = how_of(&case);
        how.follow_up = follow_up;
        let result = forward_user_words(&case["card"], case["text"].as_str().unwrap(), how, &fake).await;
        let calls = fake.calls.lock().unwrap().clone();
        (tracker, deps, result, calls)
    }

    #[tokio::test]
    async fn a_reply_with_a_return_address_is_followed_under_the_id_its_words_went_in_with() {
        let origin = json!({"channel": "telegram", "chatId": "5", "replyTo": 7});
        let (tracker, deps, result, calls) = forward_following(0, Some(origin.clone())).await;
        assert!(matches!(result, Forwarded::Manager { .. }));
        assert_eq!(tracker.size(), 1);
        // The words went in with `inserted` (the Fake's default): the reply is gathering the running turn.
        let answering = tracker.answering(Some("mgr-1"));
        assert_eq!(answering.len(), 1);
        assert_eq!(answering[0].origin.to_value(), origin);
        // The turn that names the id the words were sent under is theirs.
        let id = calls.iter().find_map(|c| c["deliver"]["clientMessageId"].as_str()).unwrap().to_owned();
        tracker.on_stream("mgr-1", &json!({"type": "turn_started", "clientMessageId": id}));
        tracker.on_stream("mgr-1", &json!({"type": "text", "content": "Fine."}));
        tracker.on_turn_ended("mgr-1", TurnEnd::default());
        let delivered = deps.0.lock().unwrap().clone();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0]["text"], "Fine.");
        assert_eq!(delivered[0]["reply"], "Please wait.", "the words go along");
        assert_eq!(delivered[0]["cardId"], "3f2c8a10-1b2c-4d3e-8f90-123456789abc");
    }

    #[tokio::test]
    async fn a_reply_with_no_return_address_a_refused_send_or_a_gone_chat_follows_nothing() {
        let (none, ..) = forward_following(0, None).await;
        assert_eq!(none.size(), 0, "an OK has no return address");
        // Case 5: the chat refuses (the images are discarded).
        let (refused, _, result, _) = forward_following(5, Some(json!({"channel": "ppm"}))).await;
        assert!(matches!(result, Forwarded::Failed(_)));
        assert_eq!(refused.size(), 0, "a reply left followed would wait 12 hours for a turn");
        // Case 4: the manager chat is gone, so nothing was sent and nothing is followed.
        let (gone, _, result, _) = forward_following(4, Some(json!({"channel": "ppm"}))).await;
        assert!(matches!(result, Forwarded::Failed(_)));
        assert_eq!(gone.size(), 0);
    }

    /// The checker's card as the checker posts it (`child_check::findings::card_text`), as the card store renders it.
    fn checker_card() -> Value {
        json!({"id":"9890e988-7843-4ab1-ba98-f4078a430b36","kind":"needs_decision","projectName":"ppm","projectKey":"/p/ppm","sessionId":"mgr",
            "title":"2 handed-off tasks need a look",
            "body":"ppm/96 \"Chat chéo P4\" — chat \"ppm/96 chat\" (f432dfef): finished without a result (went idle)\nppm/102 \"E2E bản Tailscale\" — chat \"ppm/102 chat\" (0bd52e03): stalled, no new output for 40 min\n\nPPM did not wake the manager: its send budget is used up for now.",
            "payload":{"detected":true,"tasks":[
                {"taskId":"0f1e2d3c-4b5a-4968-8776-655443322110","sessionId":"f432dfef","ref":"ppm/96","title":"Chat chéo P4"},
                {"taskId":"1f1e2d3c-4b5a-4968-8776-655443322111","sessionId":"0bd52e03","ref":"ppm/102","title":"E2E bản Tailscale"}]}})
    }

    #[tokio::test]
    async fn an_ok_on_a_checker_card_wakes_the_manager_with_its_findings_and_records_the_press() {
        let fake = Fake { case: json!({"env":{"target":{"providerId":"codex"}}}), calls: Mutex::new(vec![]), tracker: None };
        let phone = Actor { channel: "telegram".into(), telegram_chat_id: Some("42".into()), ..Actor::default() };
        let result = wake_for_checker_card(&checker_card(), &phone, &fake).await;
        let calls = fake.calls.lock().unwrap().clone();
        let wake = &calls[0]["checkerWake"];
        let id = wake["clientMessageId"].as_str().unwrap().to_owned();
        // Sent under a card- id, so a queued wake stays pending until a turn opens with it.
        assert!(id.starts_with("card-") && id.len() == 41, "{id}");
        assert_eq!(result, Forwarded::Manager { project_name: "ppm".into(), session_id: "mgr".into(), delivered: Some("queued".into()), client_message_id: Some(id) });
        assert_eq!(wake["projectKey"], "/p/ppm");
        let lines: Vec<&str> = wake["lines"].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).collect();
        assert!(lines[0].contains("pressed OK on Telegram on PPM's card 9890e988-7843-4ab1-ba98-f4078a430b36"));
        assert_eq!(lines[1], "- ppm/96 \"Chat chéo P4\" — chat \"ppm/96 chat\" (f432dfef): finished without a result (went idle)");
        assert!(!lines.join("\n").contains("send budget"));
        // The same bookkeeping as any answer forwarded to the manager: pair counts reset, the press traced.
        assert_eq!(calls[1], json!({"userWrote":"mgr"}));
        assert_eq!(
            calls[3],
            json!({"trace":{"session":"mgr","provider":"codex","payload":{"cardId":"9890e988-7843-4ab1-ba98-f4078a430b36","channel":"telegram","ok":true,"wake":true,"telegramChatId":"42"}}})
        );
    }

    #[tokio::test]
    async fn a_refused_wake_says_why_and_records_nothing() {
        let web = Actor { channel: "ppm".into(), device_id: Some("dev-1".into()), ..Actor::default() };
        let fake = Fake { case: json!({"env":{"checkerWake":{"reason":"no_session"}}}), calls: Mutex::new(vec![]), tracker: None };
        assert_eq!(wake_for_checker_card(&checker_card(), &web, &fake).await, Forwarded::Failed("this project has no manager chat any more".into()));
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
        let fake = Fake { case: json!({"env":{"checkerWake":{"reason":"budget","error":"used"}}}), calls: Mutex::new(vec![]), tracker: None };
        assert_eq!(
            wake_for_checker_card(&checker_card(), &web, &fake).await,
            Forwarded::Failed("PPM has sent this project's manager its most wakes for the hour or the day (used)".into())
        );
        let mut nameless = checker_card();
        nameless["projectKey"] = Value::Null;
        assert_eq!(wake_for_checker_card(&nameless, &web, &fake).await, Forwarded::Failed("This card names no project".into()));
    }

    #[tokio::test]
    async fn chat_filed_cards_carry_title_only_card_context_while_ppm_raised_cards_keep_body_and_tasks() {
        let card_id = "3f2c8a10-1b2c-4d3e-8f90-123456789abc";

        // Regular manager-filed card (choice / reply / OK): title only, empty body, filedBy = "chat".
        let manager_card = json!({
            "id": card_id,
            "kind": "needs_decision",
            "sessionId": "mgr-1",
            "projectKey": "/work/ppm",
            "projectName": "ppm",
            "title": "Chọn cách sửa ppm/200?",
            "body": "Body must not be duplicated into chat-filed card context.",
            "payload": {"options": [{"id": "all", "label": "Sửa cả (a)(b)(c)"}]}
        });
        let mgr_ctx = forwarded_card_context(&manager_card).expect("chat-filed card gets card context");
        assert_eq!(mgr_ctx.title, "Chọn cách sửa ppm/200?");
        assert_eq!(mgr_ctx.body, "");
        assert!(mgr_ctx.tasks.is_empty());
        assert_eq!(mgr_ctx.filed_by.as_deref(), Some("chat"));

        // Mirrored chat question card (`mirror_card_input` shape: no `detected`, `chat` is `{title, providerId}`).
        let mirrored_question = json!({
            "id": card_id,
            "kind": "question",
            "sessionId": "mgr-1",
            "projectKey": "/work/ppm",
            "projectName": "ppm",
            "title": "Which branch?",
            "body": "",
            "payload": {
                "requestId": "q1",
                "questions": [{"question": "Which branch?", "header": "Branch", "options": []}],
                "chat": {"title": "Worker chat", "providerId": "claude"}
            }
        });
        let mir_q_ctx = forwarded_card_context(&mirrored_question).expect("mirrored question card gets card context");
        assert_eq!(mir_q_ctx.title, "Which branch?");
        assert_eq!(mir_q_ctx.body, "");
        assert!(mir_q_ctx.tasks.is_empty());
        assert_eq!(mir_q_ctx.filed_by.as_deref(), Some("chat"));

        // Mirrored chat approval card (`mirror_card_input` shape: no `detected`, `deciding`, `chat` object).
        let mirrored_approval = json!({
            "id": card_id,
            "kind": "approval",
            "sessionId": "mgr-1",
            "projectKey": "/work/ppm",
            "projectName": "ppm",
            "title": "Run git status",
            "body": "",
            "payload": {
                "requestId": "a1",
                "deciding": {"title": "Run git status", "tool": "Bash"},
                "chat": {"title": "Worker chat", "providerId": "codex"}
            }
        });
        let mir_a_ctx = forwarded_card_context(&mirrored_approval).expect("mirrored approval card gets card context");
        assert_eq!(mir_a_ctx.title, "Run git status");
        assert_eq!(mir_a_ctx.body, "");
        assert!(mir_a_ctx.tasks.is_empty());
        assert_eq!(mir_a_ctx.filed_by.as_deref(), Some("chat"));

        // Blank title on a chat-filed card emits no card-context block.
        let blank_card = json!({
            "id": card_id,
            "kind": "needs_decision",
            "title": "   \n ",
            "body": "Body",
            "payload": {}
        });
        assert!(forwarded_card_context(&blank_card).is_none());

        // PPM-raised checker card (detected && !chat) keeps full body, tasks, and filed_by = None.
        let detected_ctx = forwarded_card_context(&checker_card()).expect("checker card keeps full context");
        assert_eq!(detected_ctx.filed_by, None);
        assert!(!detected_ctx.body.is_empty());
        assert_eq!(detected_ctx.tasks.len(), 2);

        // End-to-end forward_user_words: Telegram typed reply carries chat-filed card_context and untouched userWords.
        let delivered_ctx: Mutex<Option<CardContext>> = Mutex::new(None);
        struct CaptureCtx<'a>(&'a Mutex<Option<CardContext>>);
        impl ForwardEnv for CaptureCtx<'_> {
            fn now(&self) -> i64 { 1_796_119_200_000 }
            fn manager_target(&self, _: &Value) -> BoxFut<Option<ForwardTarget>> {
                Box::pin(async {
                    Some(ForwardTarget {
                        session_id: "mgr-1".into(),
                        provider_id: "claude".into(),
                        project_name: "ppm".into(),
                        project_path: "/work/ppm".into(),
                    })
                })
            }
            fn deliver(&self, w: DeliverWords) -> BoxFut<Result<Delivered, String>> {
                *self.0.lock().unwrap() = w.card_context;
                Box::pin(async move {
                    Ok(Delivered {
                        session_id: "mgr-1".into(),
                        delivered: "inserted".into(),
                        client_message_id: w.client_message_id,
                    })
                })
            }
            fn send_to_assistant(&self, _: String, _: Value, _: Vec<Image>, _: Vec<PathBuf>) -> BoxFut<Result<(), String>> {
                Box::pin(async { Ok(()) })
            }
            fn user_wrote(&self, _: &str) {}
            fn main_session(&self) -> BoxFut<Option<String>> { Box::pin(async { None }) }
            fn note(&self, _: &str, _: CardAnswerNote) {}
            fn trace(&self, _: &str, _: &str, _: Value) {}
            fn write_images(&self, _: &[ValidImage]) -> std::io::Result<Vec<WrittenImage>> { Ok(Vec::new()) }
            fn discard_images(&self, _: &[PathBuf]) {}
        }
        let env = CaptureCtx(&delivered_ctx);
        let how = How { actor: Actor::telegram("42"), ..How::default() };
        let res = forward_user_words(&manager_card, "Làm đi em", how, &env).await;
        assert!(matches!(res, Forwarded::Manager { .. }));
        let got = delivered_ctx.lock().unwrap().clone().expect("telegram reply delivers card_context");
        assert_eq!(got, mgr_ctx);
    }
}
