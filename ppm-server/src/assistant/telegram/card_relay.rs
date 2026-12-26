//! The Assistant's cards on Telegram (`assistant-telegram-manager-cards.ts`): every connected chat gets each card the
//! outbound gate lets through (`card_outbound.rs`), formatted at the project's detail level, its buttons behind codes and
//! its message ids recorded as (chat, message) pairs, which is how a reply to it is found. When a card stops waiting,
//! every copy loses its buttons and says how it ended. Includes approval/question card relay, attachments, Open in PPM
//! links, pinned card desk, silent-send reminders, reply threading, and Approve/Revert buttons for rules changes.
//! `Live*` are the production pieces on the server's database.
use super::{
    approval_cards::Relayed,
    buttons::Codes,
    card_followups::CARD_FOLLOWUP_LOUD_MS,
    card_format::{card_end_line_with, card_icon, EndLineOptions, format_file_size, format_manager_card, CardView, Detail, Op},
    card_reminders::{CardReminders, ReminderRequest},
    card_replies::{Actions, CardPress},
    cards_desk::{CardsDesk, DeskEntry},
    client::{Client, SendOptions},
    followup_format::{format_new_card_pointer, place_link, OPEN_IN_PPM},
    inbound::Action,
    ports::BoxFut,
    send_queue::{
        edit_message_task, outcome_of, send_built_message_task, send_message_task, Message,
        Outcome, SendQueue, SendTaskOptions, Task, MAYBE_SENT_RESEND,
    },
};
use crate::{
    api,
    assistant::{
        card_actions::{self, Actor, Fail, Sent},
        card_followup_tracker::{is_answer_card, AnsweredReply, CardCandidate, Origin},
        card_live::Live,
        card_outbound::{Deps, Listener, Sink},
        card_store,
        digest::{Cancel, Clock},
        quiet_hours::{window_end, Quiet},
    },
    card_files::stage::TELEGRAM_UPLOAD_MAX_BYTES,
    assistant::telegram::client::GroupItem,
    assistant::telegram::media::{group_media, telegram_audio, MediaAs},
    notifications::escape_html,
    vault::scrubber::TurnSecretScrubber,
    Server,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// Copies of one card the store keeps, oldest dropped first; follow-up messages are kept apart (a handful).
const MAX_REFS: usize = 20;
const MAX_FOLLOWUP_REFS: usize = 5;
/// A card's pictures and files kept per card: an album holds ten, and a card has a few groups.
const MAX_MEDIA_REFS: usize = 60;

/// The card's copies, its old messages after moves, its pictures and files, and the manager's
/// answers, each capped on its own (TS `capRefs`), so a move never pushes an answer out.
fn cap_refs(refs: Vec<Value>) -> Vec<Value> {
    let keep = |v: Vec<Value>, max: usize| -> Vec<Value> {
        let extra = v.len().saturating_sub(max);
        v.into_iter().skip(extra).collect()
    };
    let follow = |r: &Value| r["followUp"] == true;
    let (mut copies, mut moved, mut media, mut answers) = (vec![], vec![], vec![], vec![]);
    for r in refs {
        if !follow(&r) {
            copies.push(r);
        } else if r["movedFrom"] == true {
            moved.push(r);
        } else if r["media"] == true {
            media.push(r);
        } else {
            answers.push(r);
        }
    }
    [keep(copies, MAX_REFS), keep(moved, MAX_REFS), keep(media, MAX_MEDIA_REFS), keep(answers, MAX_FOLLOWUP_REFS)].concat()
}

fn same_message(r: &Value, chat: &str, message_id: i64) -> bool {
    r["chatId"] == chat && r["messageId"] == message_id
}

pub const WAITING_CARD_KINDS: &[&str] = &[
    "needs_decision",
    "urgent",
    "approval",
    "question",
    "rules_change",
    "budget",
];

pub fn mcard_desk_key(card_id: &str) -> String {
    format!("mcard:{card_id}")
}

/// Open and waiting on the user: a decision, or a done/failed report not dismissed yet (listed after the decisions,
/// as in PPM's "Waiting on you").
fn waits_on_user(card: &Value) -> bool {
    let kind = card["kind"].as_str().unwrap_or_default();
    card["status"] == "open" && (WAITING_CARD_KINDS.contains(&kind) || crate::assistant::cards::is_report_kind(kind))
}

/// A card listed on the desk without its message: approvals and questions are listed by the relay that
/// shows them (their request lives in the chat), and a card answered only in PPM has its own notice.
fn desk_listable(card: &Value) -> bool {
    let kind = card["kind"].as_str().unwrap_or_default();
    let answer_in_ppm = card["payload"].get("answerInPpm").is_some_and(|v| !v.is_null() && *v != Value::Bool(false) && v.as_str() != Some(""));
    waits_on_user(card) && kind != "approval" && kind != "question" && !answer_in_ppm
}

/// Kinds whose card, sent silently, rings once more if it is still open later.
const REMINDED_KINDS: &[&str] = &["needs_decision", "rules_change"];

/// Whether the card is sent as a notice rather than relayed with buttons (`isLinkOnlyCard`).
pub fn is_link_only_card(card: &Value) -> bool {
    matches!(
        card["payload"]["answerInPpm"].as_str(),
        Some("design" | "mcp_sign_in" | "review_in_ppm")
    )
}

fn notice_clock_time(ms: i64, zone: Option<&str>) -> String {
    let ts = jiff::Timestamp::from_millisecond(ms).unwrap_or_default();
    let tz = zone
        .and_then(|z| jiff::tz::TimeZone::get(z).ok())
        .unwrap_or_else(jiff::tz::TimeZone::system);
    let dt = ts.to_zoned(tz);
    format!("{:02}:{:02}", dt.hour(), dt.minute())
}

fn notice_asker(card: &Value) -> String {
    let project = escape_html(
        card["projectName"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("a project"),
    );
    if let Some(chat) = card["payload"].get("chat").filter(|v| v.is_object()) {
        let title = escape_html(chat["title"].as_str().unwrap_or(""));
        format!("Chat “{title}” in {project}")
    } else {
        format!("The {project} manager chat")
    }
}

/// Waiting notice HTML without link (TS `assistant-telegram-waiting-notices.ts`).
pub fn waiting_notice_html(card: &Value, kind: &str, zone: Option<&str>) -> String {
    let title = escape_html(card["title"].as_str().unwrap_or(""));
    if kind == "design" {
        return format!(
            "🎨 <b>A Design chat waits for you</b>\n{}: <b>{title}</b>\nAnswer it in the design in PPM.",
            notice_asker(card)
        );
    }
    if kind == "review_in_ppm" {
        // Said first, before anything else: this one cannot be allowed from the phone, and the chat is not stopped by it.
        return format!(
            "🖥 <b>Only in PPM: a script schedule waits for your approval</b>\n{}: <b>{title}</b>\nIt runs code unattended, so it is allowed only in PPM, where the whole script is shown. The chat goes on meanwhile; PPM tells it your answer.",
            notice_asker(card)
        );
    }
    if kind == "mcp_sign_in" {
        let server = escape_html(
            card["payload"]["mcpServer"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("an MCP server"),
        );
        return format!(
            "🔑 <b>{server} needs a sign-in</b>\n{} can no longer use it. Sign in from the chat in PPM.",
            notice_asker(card)
        );
    }
    let since = card["payload"]["waitingSince"]
        .as_i64()
        .or_else(|| card["createdAt"].as_i64())
        .unwrap_or(0);
    let who = if card["payload"]["scheduledTurn"] == true {
        format!("{} (a scheduled run)", notice_asker(card))
    } else {
        notice_asker(card)
    };
    format!(
        "⏰ <b>Still waiting for you since {}</b>\n{who} has done nothing since: <b>{title}</b>",
        escape_html(&notice_clock_time(since, zone))
    )
}

/// Where a card's Telegram copies are recorded, and why one never arrived.
pub trait RelayStore: Send + Sync {
    fn add_ref(&self, card_id: &str, chat: &str, message_id: i64);
    /// The card's own copies (not follow-ups), as (chat, message id).
    fn refs(&self, card_id: &str) -> Vec<(String, i64)>;
    /// Telegram refused the card for good: on record, not assumed sent.
    fn failed(&self, card_id: &str, why: &str);
    /// The pinned desk sent the card again at the bottom of `chat` as `new_id`: `new_id` becomes one of
    /// its copies, and `old_id` is kept as a follow-up (`movedFrom`), so a reply to the old message
    /// still reaches the card, across a restart too, while it is never rewritten as the card.
    fn move_ref(&self, _card_id: &str, _chat: &str, _old_id: i64, _new_id: i64) {}
    /// The message is gone from the chat (deleted after the card moved): nothing can reply to it any more.
    fn drop_ref(&self, _card_id: &str, _chat: &str, _message_id: i64) {}
    /// The card's pictures and files in `chat` are now `message_ids` (sent, or copied under the card
    /// after a move), in the order they show; `replace` drops the chat's earlier ones.
    fn set_media_refs(&self, _card_id: &str, _chat: &str, _message_ids: &[i64], _replace: bool) {}
    /// The card's pictures and files in `chat`, oldest first.
    fn media_refs(&self, _card_id: &str, _chat: &str) -> Vec<i64> {
        vec![]
    }
}

pub struct Relay {
    pub queue: SendQueue,
    pub codes: Arc<Codes<Action>>,
    /// The chats a card may go to now.
    pub recipients: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    pub detail_of: Arc<dyn Fn(&Value) -> Detail + Send + Sync>,
    /// Whether the user is at PPM, so a card goes out without a sound.
    pub silent: Arc<dyn Fn() -> bool + Send + Sync>,
    pub store: Arc<dyn RelayStore>,
    /// Server home dir for reading stored card files (`<home>/card-files/<id>.bin`).
    pub home: Option<PathBuf>,
    /// Link that opens this card's chat (or main Assistant session) in PPM.
    pub chat_link: Option<Arc<dyn Fn(&Value) -> Option<String> + Send + Sync>>,
    /// Base URL for `/card-file/<id>` links (`http://localhost:<port>`).
    pub file_link_base: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    /// Replies currently being answered by a manager session (for threading a new card under the user's reply).
    pub answering: Option<Arc<dyn Fn(Option<&str>) -> Vec<AnsweredReply> + Send + Sync>>,
    /// Cards sent threaded under a user's Telegram reply (`"card\nchat"` -> asked).
    pub threaded: Arc<Mutex<HashMap<String, bool>>>,
    /// Relays a live approval or question card with buttons (`ApprovalCards::relayed`).
    pub relay_card: Option<Arc<dyn Fn(&str, Relayed) + Send + Sync>>,
    /// Whether a request card is already shown in a chat (`ApprovalCards::is_showing`).
    pub is_showing: Option<Arc<dyn Fn(&str, &str) -> bool + Send + Sync>>,
    /// Looks up a live approval/question card for `(session_id, request_id)` when it is still in front of the chat.
    pub live_card: Option<Arc<dyn Fn(&str, &str) -> Option<Value> + Send + Sync>>,
    /// Title of a chat session (for relayed manager approval cards).
    pub session_title: Option<Arc<dyn Fn(&str) -> Option<String> + Send + Sync>>,
    /// Provider of a chat session (for relayed manager approval cards).
    pub session_provider: Option<Arc<dyn Fn(&str) -> Option<String> + Send + Sync>>,
    /// The pinned card desk, where open waiting cards are listed.
    pub desk: Option<Arc<CardsDesk>>,
    /// One reminder with a sound when a `needs_decision` card sent silently is left unanswered.
    pub reminders: Option<Arc<CardReminders>>,
    /// Checks whether a card is still open in storage (`stillWaiting` for the card desk).
    pub is_open: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>,
    /// Lists currently open waiting cards for restoring the card desk after restart.
    pub open_cards: Option<Arc<dyn Fn() -> Vec<Value> + Send + Sync>>,
    /// Secret scrubber for titles placed on the card desk.
    pub scrubber: Option<TurnSecretScrubber>,
    /// User's timezone for notice timestamps.
    pub zone: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    /// The assistant's clock (`assistantClock`): what "today" means when an end line places an answer in time.
    pub clock: Arc<dyn Clock>,
    /// Rewrites a task-changes card's body per project detail (`task_card_extras::card_for_telegram`).
    pub rewrite_card: Option<Arc<dyn Fn(&Value) -> Value + Send + Sync>>,
    /// Extra `Open chat` links and `Undo` buttons PPM Tasks adds under a card (`task_card_extras::task_card_extras`).
    pub task_extras: Option<Arc<dyn Fn(&Value) -> Option<super::task_card_extras::TaskCardExtras> + Send + Sync>>,
    /// Checks absolute paths in card titles and bodies before formatting so they become `/files?path=` links.
    pub prime_paths: Option<Arc<dyn Fn(String) -> BoxFut<()> + Send + Sync>>,
}

type BatchPrime = (
    Arc<tokio::sync::OnceCell<()>>,
    Arc<dyn Fn(String) -> BoxFut<()> + Send + Sync>,
    Arc<Vec<String>>,
);

fn group_of(card_id: &str, chat: &str) -> String {
    format!("mcard:{card_id}:{chat}")
}

/// The caption under a card file: its number, name and size (TS `cardFileCaption`). The card's own
/// message is the one place with a link to PPM.
pub fn card_file_caption(file: &Value, index: usize, total: usize) -> String {
    let number = if total > 1 {
        format!("<b>{}/{total}.</b> ", index + 1)
    } else {
        String::new()
    };
    let size = format_file_size(file["size"].as_u64().unwrap_or(0));
    format!("📎 {number}{} · {size}", escape_html(file["name"].as_str().unwrap_or("")))
}

/// The one message naming the files Telegram cannot take, and why (TS `tooLargeHtml`).
pub fn too_large_html(files: &[(&Value, &str)], linked: bool) -> String {
    // No link of its own: the card's message above carries the one link to PPM.
    let where_ = if linked {
        "Tap its name on the card above to watch or download the original in PPM."
    } else {
        "Open the card in PPM to get it (PPM Assistant → the card)."
    };
    let head = if files.len() == 1 {
        "⚠️ This file is too large to send here:".to_owned()
    } else {
        format!("⚠️ These {} files are too large to send here:", files.len())
    };
    let mut lines = vec![head];
    for (file, why) in files {
        lines.push(format!(
            "• <b>{}</b> ({}): {}",
            escape_html(file["name"].as_str().unwrap_or("")),
            format_file_size(file["size"].as_u64().unwrap_or(0)),
            escape_html(why)
        ));
    }
    lines.push(where_.to_owned());
    lines.join("\n")
}

const TOO_LARGE: &str = "it is over Telegram's 50 MB limit for bots";
const NO_FFMPEG: &str = "it is over Telegram's 50 MB limit for bots, and ffmpeg is not installed on the PPM host to make it smaller";

/// One file of a group; its bytes are read only when the group is sent.
#[derive(Clone)]
struct BatchItem {
    as_: MediaAs,
    filename: String,
    mime: String,
    caption: String,
    size: u64,
    path: std::path::PathBuf,
}

/// What one message carries: a group of files (one or more), or a line of text.
#[derive(Clone)]
enum Batch {
    Media(Vec<BatchItem>),
    Text(String),
}

/// The first bytes of a file: enough to tell audio from anything else.
fn file_head(path: &std::path::Path) -> Vec<u8> {
    use std::io::Read;
    let mut buf = vec![0u8; 64];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut buf)).unwrap_or(0);
    buf.truncate(n);
    buf
}

/// The task sending one batch (TS `mediaBatchTask`). A batch whose upload may have arrived is sent
/// once more and never a third time; an audio group Telegram refuses outright (400) goes again at
/// once as documents; anything else is retried as any message is. A file no longer readable is left out.
/// The messages a card's pictures or files became in a chat, as each group is sent.
type OnMediaSent = Option<Arc<dyn Fn(&[i64]) + Send + Sync>>;

type MovedHook = Arc<dyn Fn(i64, i64) + Send + Sync>;
type RetiredHook = Arc<dyn Fn(i64, bool) + Send + Sync>;

/// Records the files a card's message came with in a chat, so they can follow it when it moves.
fn note_media(store: Arc<dyn RelayStore>, card_id: String, chat: String) -> OnMediaSent {
    Some(Arc::new(move |ids: &[i64]| store.set_media_refs(&card_id, &chat, ids, false)))
}

/// What follows a manager card when the pinned desk moves it to the bottom of the chat: the new
/// message is a copy of the card (rewritten when it ends), the old one a follow-up until it is gone so
/// a reply to it still reaches the card, its reminder replies to the new one, and its files are copied
/// under it. The old message leaves the refs once Telegram has deleted it.
fn manager_card_move_hooks(
    store: Arc<dyn RelayStore>,
    reminders: Option<Arc<CardReminders>>,
    queue: SendQueue,
    card_id: &str,
    chat: &str,
) -> (MovedHook, RetiredHook) {
    let (store_m, id_m, chat_m) = (store.clone(), card_id.to_owned(), chat.to_owned());
    let moved: MovedHook = Arc::new(move |old_id, new_id| {
        store_m.move_ref(&id_m, &chat_m, old_id, new_id);
        if let Some(rem) = &reminders {
            rem.moved(&chat_m, old_id, new_id);
        }
        move_media(&queue, store_m.clone(), &id_m, &chat_m);
    });
    let (id_r, chat_r) = (card_id.to_owned(), chat.to_owned());
    let retired: RetiredHook = Arc::new(move |old_id, deleted| {
        if deleted {
            store.drop_ref(&id_r, &chat_r, old_id);
        }
    });
    (moved, retired)
}

/// The card moved to the bottom of the chat: its files are copied under it (no new upload; an album
/// stays an album), recorded in their place, and the old ones deleted once the copies are there.
fn move_media(queue: &SendQueue, store: Arc<dyn RelayStore>, card_id: &str, chat: &str) {
    // Telegram copies a batch only in increasing order (the order they show in the chat).
    let mut old = store.media_refs(card_id, chat);
    old.sort_unstable();
    if old.is_empty() {
        return;
    }
    let attempts = Arc::new(Mutex::new(0u32));
    let (card_id, chat_t) = (card_id.to_owned(), chat.to_owned());
    let run: super::send_queue::Run = Arc::new(move |client: Arc<Client>| {
        let (store, card_id, chat, old, attempts) = (store.clone(), card_id.clone(), chat_t.clone(), old.clone(), attempts.clone());
        Box::pin(async move {
            let copies = match client.copy_messages(&chat, &old, true).await {
                Ok(c) => c,
                Err(f) => {
                    let n = {
                        let mut a = attempts.lock().unwrap();
                        *a += 1;
                        *a
                    };
                    let outcome = outcome_of(&Err(f), n);
                    if let Outcome::Failed(why) = &outcome {
                        log_warn!("telegram", "card {card_id} in chat {chat}: pictures and files not moved ({why}); they stay where they were");
                    }
                    return outcome;
                }
            };
            store.set_media_refs(&card_id, &chat, &copies, true);
            for id in old {
                if let Err(f) = client.delete_message(&chat, id).await {
                    log_info!("telegram", "card {card_id} in chat {chat}: old picture/file {id} not deleted ({})", f.description);
                }
            }
            Outcome::Done
        })
    });
    queue.enqueue(chat, Task { key: None, final_: true, label: "card move: pictures and files".into(), run, on_dropped: None });
}

fn media_batch_task(chat: &str, batch: Batch, label: String, reply_slot: Arc<Mutex<Option<i64>>>, on_sent: OnMediaSent) -> Task {
    // (attempts, maybe delivered once, audio sent as documents)
    let state = Arc::new(Mutex::new((0u32, false, false)));
    let chat = chat.to_owned();
    let log_label = label.clone();
    Task {
        key: None,
        final_: true,
        label,
        run: Arc::new(move |client: Arc<Client>| {
            let (chat, batch, reply_slot, state, label, on_sent) = (chat.clone(), batch.clone(), reply_slot.clone(), state.clone(), log_label.clone(), on_sent.clone());
            Box::pin(async move {
                loop {
                    let (attempts, as_documents) = {
                        let mut st = state.lock().unwrap();
                        st.0 += 1;
                        (st.0, st.2)
                    };
                    let reply_to = *reply_slot.lock().unwrap();
                    let opts = SendOptions { reply_markup: None, reply_to, silent: true };
                    let mut had_audio = false;
                    let res = match &batch {
                        Batch::Text(html) => client.send_message(&chat, html, &opts).await,
                        Batch::Media(items) => {
                            let mut uploads = Vec::new();
                            for item in items {
                                match tokio::fs::read(&item.path).await {
                                    Ok(bytes) if !bytes.is_empty() => {
                                        let as_ = if as_documents { MediaAs::Document } else { item.as_ };
                                        // `sendMediaGroup` has no voice notes: in a group an Ogg/Opus clip is a document.
                                        let as_ = if as_ == MediaAs::Voice && items.len() > 1 { MediaAs::Document } else { as_ };
                                        had_audio |= matches!(as_, MediaAs::Audio | MediaAs::Voice);
                                        uploads.push(GroupItem { as_, filename: item.filename.clone(), mime: item.mime.clone(), bytes, caption: Some(item.caption.clone()) });
                                    }
                                    _ => log_info!("telegram", "{label}: a file of a card could not be read any more; left out"),
                                }
                            }
                            match uploads.len() {
                                0 => return Outcome::Done,
                                1 => {
                                    let u = uploads.pop().unwrap();
                                    match u.as_ {
                                        MediaAs::Audio => client.send_audio(&chat, u.bytes, &u.filename, &u.mime, u.caption.as_deref(), &opts).await,
                                        MediaAs::Voice => client.send_voice(&chat, u.bytes, &u.filename, None, u.caption.as_deref(), &opts).await,
                                        _ => client.send_document(&chat, u.bytes, &u.filename, &u.mime, u.caption.as_deref(), &opts).await,
                                    }
                                }
                                _ => client.send_media_group(&chat, uploads, &opts).await,
                            }
                        }
                    };
                    match res {
                        Ok(sent) => {
                            // An album answers with every message it became, one file with its own.
                            let ids: Vec<i64> = match sent.as_array() {
                                Some(all) => all.iter().filter_map(|m| m["message_id"].as_i64()).collect(),
                                None => sent["message_id"].as_i64().into_iter().collect(),
                            };
                            if let (Some(f), false) = (&on_sent, ids.is_empty()) {
                                f(&ids);
                            }
                            return Outcome::Done;
                        }
                        Err(f) if f.maybe_sent => {
                            let again = std::mem::replace(&mut state.lock().unwrap().1, true);
                            if again {
                                return Outcome::Failed(format!("Telegram did not answer ({}); it may have arrived, so it is not sent again", f.description));
                            }
                            log_info!("telegram", "{label}: Telegram did not answer ({}); sending it once more in {}s, it may arrive twice", f.description, MAYBE_SENT_RESEND.as_secs());
                            return Outcome::Retry { after: MAYBE_SENT_RESEND, why: f.description.clone() };
                        }
                        Err(f) if f.error_code == Some(400) && had_audio => {
                            log_info!("telegram", "{label}: Telegram refused audio ({}); sending it as documents", f.description);
                            state.lock().unwrap().2 = true;
                        }
                        Err(f) => return outcome_of(&Err(f), attempts),
                    }
                }
            })
        }),
        on_dropped: None,
    }
}

/// A card's file tasks, in the order they are queued (TS `cardFileSends`): one per group of the files
/// that can go (`media::group_media`: audio together, everything else as documents, which reach the
/// phone byte for byte; a lone Ogg/Opus clip as a voice note), then one message naming those too large. A copy already pruned is left out.
fn card_file_tasks(chat: &str, home: &std::path::Path, kind: &str, files: &[Value], reply_slot: Arc<Mutex<Option<i64>>>, linked: bool, on_sent: OnMediaSent) -> Vec<Task> {
    let total = files.len();
    let mut items = Vec::new();
    let mut refused: Vec<(&Value, &str)> = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let file_id = file["id"].as_str().unwrap_or_default();
        if !crate::card_files::valid_id(file_id) {
            continue;
        }
        let path = home.join("card-files").join(format!("{file_id}.bin"));
        if !std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() > 0) {
            continue;
        }
        let size = file["size"].as_u64().unwrap_or(0);
        if size > TELEGRAM_UPLOAD_MAX_BYTES {
            refused.push((file, if file["kind"] == "video" { NO_FFMPEG } else { TOO_LARGE }));
            continue;
        }
        let audio = telegram_audio(&file_head(&path));
        items.push(BatchItem {
            as_: audio.map_or(MediaAs::Document, |(as_, _)| as_),
            filename: file["name"].as_str().unwrap_or("file").to_owned(),
            mime: audio.map(|(_, mime)| mime.to_owned()).unwrap_or_else(|| file["mime"].as_str().unwrap_or("application/octet-stream").to_owned()),
            caption: card_file_caption(file, index, total),
            size,
            path,
        });
    }
    let label = format!("{kind} card files");
    let mut tasks: Vec<Task> = group_media(items, |i| (i.as_, i.size))
        .into_iter()
        .map(|group| media_batch_task(chat, Batch::Media(group), label.clone(), reply_slot.clone(), on_sent.clone()))
        .collect();
    if !refused.is_empty() {
        tasks.push(media_batch_task(chat, Batch::Text(too_large_html(&refused, linked)), label, reply_slot, on_sent));
    }
    tasks
}

impl Relay {
    pub fn threaded_in(&self, card_id: &str, chat_id: &str) -> bool {
        let mut map = self.threaded.lock().unwrap();
        let key = format!("{card_id}\n{chat_id}");
        if let Some(asked) = map.get_mut(&key) {
            *asked = true;
            true
        } else {
            false
        }
    }

    fn base_for(&self, card: &Value) -> Option<String> {
        let has_files = card["payload"]["files"]
            .as_array()
            .is_some_and(|f| !f.is_empty());
        if !has_files && card["kind"] != "rules_change" {
            return None;
        }
        self.file_link_base
            .as_ref()
            .and_then(|f| f())
            .map(|b| b.trim_end_matches('/').to_owned())
    }

    fn view<'a>(card: &'a Value, file_link_base: Option<&'a str>) -> CardView<'a> {
        // `okOffered` is PPM's rule, where a card shows whole; a press on Telegram also needs the decision to fit one message.
        CardView { card, ok_offered: card["okOffered"] == true && crate::assistant::card_ok::card_ok_offered(card), file_link_base, no_manager: !crate::assistant::card_actions::replies_to_manager(card) && !crate::assistant::card_actions::overnight_pressable(card) }
    }

    fn superseded_thread(&self, card: &Value, chat: &str) -> Option<(i64, bool)> {
        let arr = card["payload"]["supersedes"].as_array()?;
        for old in arr {
            let Some(old_id) = old["id"].as_str() else { continue };
            if let Some((_, msg_id)) = self.store.refs(old_id).into_iter().find(|(c, _)| c == chat) {
                return Some((msg_id, false));
            }
        }
        None
    }

    fn reply_threads(&self, card: &Value) -> HashMap<String, (i64, bool)> {
        let mut out = HashMap::new();
        let kind = card["kind"].as_str().unwrap_or_default();
        if kind == "approval" || kind == "question" {
            return out;
        }
        if let (Some(ask), true) = (self.answering.as_ref(), is_answer_card(&CardCandidate::from_card(card))) {
            let now = now_ms();
            let created_at = card["createdAt"].as_i64().unwrap_or(now);
            for a in ask(card["sessionId"].as_str()) {
                let Origin::Telegram { chat_id, reply_to, message_id } = a.origin else { continue };
                if out.contains_key(&chat_id) || created_at < a.replied_at {
                    continue;
                }
                if let Some(target) = message_id.or(reply_to) {
                    out.insert(chat_id, (target, now - a.replied_at <= CARD_FOLLOWUP_LOUD_MS));
                }
            }
        }
        self.replied_threads(card, &mut out);
        out
    }

    /// A card that answers a reply the user typed on an older card goes under that card's message in every chat that has it
    /// (a chat already threaded under the user's own reply keeps that). It rings only for the chat the reply came from,
    /// and only while the user is still waiting there.
    fn replied_threads(&self, card: &Value, out: &mut HashMap<String, (i64, bool)>) {
        let link = &card["payload"]["replyTo"];
        let Some(old) = link["cardId"].as_str() else { return };
        let now = now_ms();
        for (chat, message) in self.store.refs(old) {
            if out.contains_key(&chat) {
                continue;
            }
            let loud = link["channel"] == "telegram"
                && link["chatId"].as_str() == Some(chat.as_str())
                && link["at"].as_i64().is_some_and(|at| now - at <= CARD_FOLLOWUP_LOUD_MS);
            out.insert(chat, (message, loud));
        }
    }

    /// For a chat that has no message of the older card to thread under: the card says which card it answers, with a link.
    /// A card that took the place of an earlier one (`supersedes`) names that card the same way, so the conversation can
    /// still be followed back from a chat that never got the earlier message.
    fn name_replied_card(&self, card: &mut Value) {
        let link = &card["payload"]["replyTo"];
        let replaced = &card["payload"]["supersedes"][0];
        let (id, title) = match (link["cardId"].as_str(), link["title"].as_str()) {
            (Some(id), Some(title)) => (id.to_owned(), title.to_owned()),
            _ => match (replaced["id"].as_str(), replaced["title"].as_str()) {
                (Some(id), Some(title)) => (id.to_owned(), title.to_owned()),
                _ => return,
            },
        };
        let url = self.file_link_base.as_ref().and_then(|f| f()).map(|base| format!("{}/waiting?card={id}", base.trim_end_matches('/')));
        card["payload"]["replyingTo"] = json!({"title": title, "url": url});
    }

    /// A card's text and buttons for one chat, its codes minted in the card's group there.
    fn message(
        &self,
        chat: &str,
        card: &Value,
        detail: Detail,
        url: Option<&str>,
        file_link_base: Option<&str>,
        extras: Option<&super::task_card_extras::TaskCardExtras>,
    ) -> (String, Vec<Value>, Option<String>) {
        Self::build_message(&self.codes, chat, card, detail, url, file_link_base, extras)
    }

    fn build_message(
        codes: &Codes<Action>,
        chat: &str,
        card: &Value,
        detail: Detail,
        url: Option<&str>,
        file_link_base: Option<&str>,
        extras: Option<&super::task_card_extras::TaskCardExtras>,
    ) -> (String, Vec<Value>, Option<String>) {
        let formatted = format_manager_card(Self::view(card, file_link_base), detail);
        let id = card["id"].as_str().unwrap_or_default();
        let group = group_of(id, chat);
        let mut choices = vec![];
        let mut others = vec![];
        for b in &formatted.buttons {
            let press = match b.op {
                Op::Ok => CardPress {
                    card_id: id.into(),
                    op: "ok".into(),
                    draft_sha256: card["payload"]["draft"]["sha256"].as_str().map(str::to_owned),
                    rev: Some(card["payload"]["rev"].as_i64().unwrap_or(0)),
                    ..CardPress::default()
                },
                Op::Choose => CardPress {
                    card_id: id.into(),
                    op: "choose".into(),
                    option_id: b.option_id.clone(),
                    rev: Some(card["payload"]["rev"].as_i64().unwrap_or(0)),
                    ..CardPress::default()
                },
                Op::ResumePair => CardPress { card_id: id.into(), op: "resume_pair".into(), ..CardPress::default() },
                Op::Toggle | Op::SendChoices => CardPress {
                    card_id: id.into(),
                    op: if b.op == Op::Toggle { "toggle".into() } else { "send_choices".into() },
                    option_id: b.option_id.clone(),
                    rev: Some(card["payload"]["rev"].as_i64().unwrap_or(0)),
                    ..CardPress::default()
                },
                Op::Approve | Op::Revert => {
                    let rules_hash = card["payload"]["rulesHash"]
                        .as_str()
                        .filter(|h| !h.is_empty())
                        .map(str::to_owned);
                    let rules_scope = card["payload"].get("rulesScope").and_then(|s| {
                        Some((s["kind"].as_str()?.to_owned(), s["id"].as_str()?.to_owned()))
                    });
                    let project_name = rules_hash.as_ref().map(|_| {
                        card["projectName"]
                            .as_str()
                            .or_else(|| card["payload"]["projectName"].as_str())
                            .unwrap_or("")
                            .to_owned()
                    });
                    CardPress {
                        card_id: id.into(),
                        op: if b.op == Op::Approve { "approve".into() } else { "revert".into() },
                        rules_hash,
                        project_name,
                        rules_scope,
                        ..CardPress::default()
                    }
                }
                // The day's card: no lesson of its own, `daily` names it.
                Op::LessonsSaveAll | Op::LessonsReviewEach => CardPress {
                    card_id: id.into(),
                    op: if b.op == Op::LessonsSaveAll { "lesson_save_all" } else { "lesson_review_each" }.into(),
                    lesson: Some(("daily".to_owned(), String::new())),
                    ..CardPress::default()
                },
                Op::LessonSave | Op::LessonReject | Op::LessonRemove | Op::LessonKeep | Op::LessonLock => CardPress {
                    card_id: id.into(),
                    op: match b.op {
                        Op::LessonSave => "lesson_save",
                        Op::LessonReject => "lesson_reject",
                        Op::LessonRemove => "lesson_remove",
                        Op::LessonKeep => "lesson_keep",
                        _ => "lesson_lock",
                    }
                    .into(),
                    lesson: card["payload"]["learnItem"].as_str().map(|item| {
                        (item.to_owned(), card["payload"]["learn"]["target"].as_str().unwrap_or("memory").to_owned())
                    }),
                    ..CardPress::default()
                },
            };
            let key = json!({"text": b.text, "callback_data": codes.mint(chat, &group, Action::Card(press))});
            // The Send button of a multi-select card sits on a row of its own, under the options.
            match b.op {
                Op::Choose | Op::Toggle | Op::SendChoices => choices.push(json!([key])),
                _ => others.push(key),
            }
        }
        // Reading a report decides nothing: reuse the report read route, never the decision OK route.
        if detail == Detail::Full && card["status"] == "open" && matches!(card["kind"].as_str(), Some("needs_decision" | "urgent")) {
            others.push(json!({"text":"Dismiss","callback_data":codes.mint(chat, &group, Action::Card(CardPress {
                card_id:id.into(), op:"dismiss".into(), rev:Some(card["payload"]["rev"].as_i64().unwrap_or(0)), ..CardPress::default()
            }))}));
        }
        if card["status"] == "open" && matches!(card["kind"].as_str(), Some("done" | "failed")) {
            others.push(json!({"text":"OK (read)","callback_data":codes.mint(chat, &group, Action::Report {
                project: card["projectName"].as_str().map(str::to_owned), page: 0, dismiss: Some(id.to_owned()),
            })}));
        }
        // Snooze: the times replace these buttons in place (`card_snooze_buttons.rs`); a snoozed card shows none of them,
        // and a title-only copy (a project that sends titles only) shows no buttons at all.
        if detail == Detail::Full && card["status"] == "open" && !card["snoozedUntil"].is_number() && crate::assistant::card_snooze::snoozable(card) {
            others.push(json!({"text":super::card_snooze_buttons::LATER,"callback_data":codes.mint(chat, &group, Action::Card(CardPress {
                card_id:id.into(), op:"snooze_menu".into(), rev:Some(card["payload"]["rev"].as_i64().unwrap_or(0)), ..CardPress::default()
            }))}));
        }
        // One choice per row, so a long label is read whole; any other buttons share a row.
        let mut rows = choices;
        if !others.is_empty() {
            rows.push(Value::Array(others));
        }
        let mut html = formatted.html;
        if let Some(extras) = extras {
            let (extra_rows, inline) =
                super::task_card_extras::task_card_rows(extras, id, chat, &html, codes);
            if !inline.is_empty() {
                html = format!("{html}\n\n{}", inline.join("\n"));
            }
            rows.extend(extra_rows);
        }
        let mut fallback_html = None;
        if let Some(url) = url.filter(|u| !u.is_empty()) {
            let link = place_link(url, OPEN_IN_PPM);
            if let Some(inline) = link.inline {
                html = format!("{html}\n\n{inline}");
            } else if let Some((text, addr)) = link.button {
                fallback_html = Some(format!("{html}\n\n{}: {}", escape_html(&text), escape_html(&addr)));
                rows.push(json!([{"text": text, "url": addr}]));
            }
        }
        (html, rows, fallback_html)
    }

    /// Sends a card once more with its real buttons, `head_html` above it, under `reply_to` when given: how a reply in
    /// words that only picked a button is answered (A4), and the Assistant's `card_offer`. The copy is recorded like any
    /// other, so when the card ends its buttons go too. False (nothing sent) when the card shows no button on this chat
    /// (a title-only project, a decision too long for the phone, a card that no longer waits).
    pub fn offer(&self, chat: &str, card: &Value, head_html: &str, reply_to: Option<i64>, extra_row: Option<Value>) -> bool {
        if card["status"] != "open" || !(self.recipients)().iter().any(|c| c == chat) {
            return false;
        }
        let detail = (self.detail_of)(card);
        let base = self.base_for(card);
        let presses = format_manager_card(Self::view(card, base.as_deref()), detail).buttons.iter().any(|b| matches!(b.op, Op::Ok | Op::Choose | Op::Toggle | Op::SendChoices));
        if !presses {
            return false;
        }
        let url = self.chat_link.as_ref().and_then(|f| f(card));
        let extras = self.task_extras.as_ref().and_then(|f| f(card));
        let (html, mut rows, _) = self.message(chat, card, detail, url.as_deref(), base.as_deref(), extras.as_ref());
        if let Some(row) = extra_row {
            rows.push(row);
        }
        let id = card["id"].as_str().unwrap_or_default().to_owned();
        let (store, chat_s) = (self.store.clone(), chat.to_owned());
        let mut opts = SendTaskOptions::new("card offered again");
        opts.resend_once = false;
        opts.on_sent = Some(Arc::new(move |message_id, _| store.add_ref(&id, &chat_s, message_id)));
        let message = Message { html: format!("{head_html}

{html}"), markup: Some(json!({"inline_keyboard": rows})), fallback_html: None, reply_to };
        self.queue.enqueue(chat, send_message_task(&self.queue, chat, message, opts));
        true
    }

    fn put_on_desk(
        &self,
        chat: &str,
        card: &Value,
        message_id: Option<i64>,
        html: String,
        rows: Vec<Value>,
        group: Option<String>,
    ) {
        let Some(ref desk) = self.desk else { return };
        let id = card["id"].as_str().unwrap_or_default().to_owned();
        let kind = card["kind"].as_str().unwrap_or_default();
        let raw_title = card["title"].as_str().unwrap_or("");
        let title = match &self.scrubber {
            Some(sc) if sc.any() => sc.scrub(raw_title, None),
            _ => raw_title.to_owned(),
        };
        let is_open = self.is_open.clone();
        let id_check = id.clone();
        let still_waiting: Arc<dyn Fn() -> bool + Send + Sync> = match is_open {
            Some(f) => Arc::new(move || f(&id_check)),
            None => Arc::new(|| true),
        };
        let answers: Vec<String> = card["payload"]["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o["label"].as_str().map(str::to_owned))
            .collect();
        let view_html = html;
        let view_rows = rows;
        let (moved, retired) = manager_card_move_hooks(self.store.clone(), self.reminders.clone(), self.queue.clone(), &id, chat);
        desk.put(
            chat,
            DeskEntry {
                key: mcard_desk_key(&id),
                icon: card_icon(kind).to_owned(),
                project: card["projectName"].as_str().map(str::to_owned),
                title,
                since: card["createdAt"].as_i64().unwrap_or_else(now_ms),
                urgent: kind == "urgent",
                report: crate::assistant::cards::is_report_kind(kind),
                message_id,
                still_waiting,
                view: Arc::new(move || Some((view_html.clone(), view_rows.clone()))),
                groups: group.into_iter().collect(),
                answers,
                moved: Some(moved),
                retired: Some(retired),
            },
        );
    }

    /// Restores open non-approval waiting cards shown in `chat` onto its pinned card desk with fresh buttons.
    pub fn restore_desk(&self, chat: &str) {
        let (Some(ref desk), Some(ref open_cards)) = (&self.desk, &self.open_cards) else {
            return;
        };
        for card in open_cards() {
            let id = card["id"].as_str().unwrap_or_default();
            if !desk_listable(&card) || desk.has(chat, &mcard_desk_key(id)) {
                continue;
            }
            // A card held for the end of quiet hours has no message yet, and is listed all the same.
            let message_id = self.store.refs(id).into_iter().find(|(c, _)| c == chat).map(|(_, m)| m);
            if message_id.is_none() && card["outbound"] != "held" {
                continue;
            }
            let detail = (self.detail_of)(&card);
            let base = self.base_for(&card);
            let url = self.chat_link.as_ref().and_then(|f| f(&card));
            let rewritten = self.rewrite_card.as_ref().map(|f| f(&card));
            let shown = rewritten.as_ref().unwrap_or(&card);
            let extras = self.task_extras.as_ref().and_then(|f| f(&card));
            let (html, rows, _) = self.message(chat, shown, detail, url.as_deref(), base.as_deref(), extras.as_ref());
            self.put_on_desk(chat, &card, message_id, html, rows, Some(group_of(id, chat)));
        }
    }

    fn send_notice(&self, chat: &str, card: &Value, url: Option<&str>, kind: &str, loud: bool) {
        let id = card["id"].as_str().unwrap_or_default().to_owned();
        let zone = self.zone.as_ref().and_then(|f| f());
        let mut html = waiting_notice_html(card, kind, zone.as_deref());
        let mut rows = vec![];
        let mut fallback_html = None;
        if let Some(u) = url.filter(|u| !u.is_empty()) {
            let link = place_link(u, OPEN_IN_PPM);
            if let Some(inline) = link.inline {
                html = format!("{html}\n\n{inline}");
            } else if let Some((text, addr)) = link.button {
                fallback_html = Some(format!("{html}\n\n{}: {}", escape_html(&text), escape_html(&addr)));
                rows.push(json!([{"text": text, "url": addr}]));
            }
        }
        let mut opts = SendTaskOptions::new(&format!("{kind} notice"));
        let silent = self.silent.clone();
        opts.silent = Some(Arc::new(move || !loud && silent()));
        if kind != "overdue" {
            let store = self.store.clone();
            let chat_s = chat.to_owned();
            let id_s = id.clone();
            let desk = self.desk.clone();
            let is_open = self.is_open.clone();
            let scrubber = self.scrubber.clone();
            let card_c = card.clone();
            let html_d = html.clone();
            let rows_d = rows.clone();
            let (reminders_m, queue_m) = (self.reminders.clone(), self.queue.clone());
            opts.on_sent = Some(Arc::new(move |message_id, _| {
                store.add_ref(&id_s, &chat_s, message_id);
                if waits_on_user(&card_c) {
                    if let Some(ref desk) = desk {
                        let raw_title = card_c["title"].as_str().unwrap_or("");
                        let title = match &scrubber {
                            Some(sc) if sc.any() => sc.scrub(raw_title, None),
                            _ => raw_title.to_owned(),
                        };
                        let id_check = id_s.clone();
                        let still_waiting: Arc<dyn Fn() -> bool + Send + Sync> = match &is_open {
                            Some(f) => {
                                let f = f.clone();
                                Arc::new(move || f(&id_check))
                            }
                            None => Arc::new(|| true),
                        };
                        let (vh, vr) = (html_d.clone(), rows_d.clone());
                        let (moved, retired) = manager_card_move_hooks(store.clone(), reminders_m.clone(), queue_m.clone(), &id_s, &chat_s);
                        desk.put(
                            &chat_s,
                            DeskEntry {
                                key: mcard_desk_key(&id_s),
                                icon: card_icon(card_c["kind"].as_str().unwrap_or_default()).to_owned(),
                                project: card_c["projectName"].as_str().map(str::to_owned),
                                title,
                                since: card_c["createdAt"].as_i64().unwrap_or_else(now_ms),
                                urgent: card_c["kind"] == "urgent",
                                report: crate::assistant::cards::is_report_kind(card_c["kind"].as_str().unwrap_or_default()),
                                message_id: Some(message_id),
                                still_waiting,
                                view: Arc::new(move || Some((vh.clone(), vr.clone()))),
                                groups: vec![],
                                answers: vec![],
                                moved: Some(moved),
                                retired: Some(retired),
                            },
                        );
                    }
                }
            }));
        }
        let message = Message {
            html,
            markup: (!rows.is_empty()).then(|| json!({"inline_keyboard": rows})),
            fallback_html,
            reply_to: None,
        };
        self.queue.enqueue(chat, send_message_task(&self.queue, chat, message, opts));
    }

    fn send_one(&self, chat: &str, card: &Value, reply_thread: Option<(i64, bool)>, batch_prime: Option<&BatchPrime>) {
        let id = card["id"].as_str().unwrap_or_default().to_owned();
        let kind = card["kind"].as_str().unwrap_or_default().to_owned();
        let detail = (self.detail_of)(card);
        let url = self.chat_link.as_ref().and_then(|f| f(card));
        if kind == "approval" || kind == "question" {
            // A Design chat's card and an MCP sign-in are told with a link and nothing to press.
            if is_link_only_card(card) {
                let nkind = card["payload"]["answerInPpm"].as_str().unwrap_or("design");
                self.send_notice(chat, card, url.as_deref(), nkind, false);
                return;
            }
            // A `db_execute` or vault card already has its own notice on Telegram, with no buttons.
            if card["payload"].get("answerInPpm").is_some_and(|v| {
                !v.is_null() && *v != Value::Bool(false) && v.as_str() != Some("")
            }) {
                return;
            }
            let session_id = card["sessionId"].as_str().unwrap_or_default();
            let request_id = card["payload"]["requestId"].as_str().unwrap_or_default();
            let live = if !session_id.is_empty() && !request_id.is_empty() {
                self.live_card.as_ref().and_then(|f| f(session_id, request_id))
            } else {
                None
            };
            let Some(live) = live else {
                log_info!("telegram", "card {id}: not relayed to Telegram, its request is no longer in front of the chat");
                return;
            };
            let live_req = live["requestId"].as_str().unwrap_or(request_id);
            if self.is_showing.as_ref().is_some_and(|f| f(chat, live_req)) {
                log_info!("telegram", "card {id}: already on Telegram chat {chat} through the relay");
                return;
            }
            let Some(ref relay_card) = self.relay_card else {
                return;
            };
            let chat_obj = card["payload"].get("chat").filter(|v| v.is_object());
            let target_provider = chat_obj
                .and_then(|c| c["providerId"].as_str())
                .map(str::to_owned)
                .or_else(|| self.session_provider.as_ref().and_then(|f| f(session_id)))
                .or_else(|| Some("claude".into()));
            let target_title = chat_obj
                .and_then(|c| c["title"].as_str())
                .map(str::to_owned)
                .or_else(|| self.session_title.as_ref().and_then(|f| f(session_id)))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "Manager".into());
            let store = self.store.clone();
            let id_rec = id.clone();
            let chat_rec = chat.to_owned();
            let on_sent: Arc<dyn Fn(i64) + Send + Sync> = Arc::new(move |message_id| {
                store.add_ref(&id_rec, &chat_rec, message_id);
            });
            // Sent again at the bottom by the pinned desk: replies to it are matched by the new message.
            let (store_m, id_m, chat_m) = (self.store.clone(), id.clone(), chat.to_owned());
            let on_moved: Arc<dyn Fn(i64, i64) + Send + Sync> = Arc::new(move |old_id, new_id| store_m.move_ref(&id_m, &chat_m, old_id, new_id));
            let (store_r, id_r, chat_r) = (self.store.clone(), id.clone(), chat.to_owned());
            let on_retired: Arc<dyn Fn(i64, bool) + Send + Sync> = Arc::new(move |old_id, deleted| {
                if deleted {
                    store_r.drop_ref(&id_r, &chat_r, old_id);
                }
            });
            relay_card(
                chat,
                Relayed {
                    target_session_id: session_id.to_owned(),
                    target_project: card["projectName"].as_str().unwrap_or("project").to_owned(),
                    target_provider,
                    target_title,
                    card: live,
                    title_only: (detail == Detail::Title)
                        .then(|| card["title"].as_str().unwrap_or("").to_owned()),
                    on_sent: Some(on_sent),
                    on_moved: Some(on_moved),
                    on_retired: Some(on_retired),
                    manager: chat_obj.is_none(),
                    asked_on_phone: false,
                },
            );
            return;
        }
        let base = self.base_for(card);
        let rewritten = self.rewrite_card.as_ref().map(|f| f(card));
        let shown = rewritten.unwrap_or_else(|| card.clone());
        let extras = self.task_extras.as_ref().and_then(|f| f(card));
        let thread = reply_thread.or_else(|| self.superseded_thread(card, chat));
        let mut shown = shown;
        if thread.is_none() {
            self.name_replied_card(&mut shown);
        }
        let loud_thread = thread.is_some_and(|(_, loud)| loud);
        let card_msg_id: Arc<Mutex<Option<i64>>> = Arc::default();
        let desk_rendered: Arc<Mutex<Option<(String, Vec<Value>)>>> = Arc::default();
        let (store, chat_s, silent) = (self.store.clone(), chat.to_owned(), self.silent.clone());
        let (codes, group, store_f, id_f) = (self.codes.clone(), group_of(&id, chat), self.store.clone(), id.clone());
        let mut opts = SendTaskOptions::new(&format!("{kind} card"));
        // An urgent card rings even while the user is at PPM: it is the one kind that asked to be heard.
        let kind_for_silent = kind.clone();
        opts.silent = Some(Arc::new(move || kind_for_silent != "urgent" && !loud_thread && silent()));
        let id_sent = id.clone();
        let msg_slot = card_msg_id.clone();
        let desk_sent = self.desk.clone();
        let reminders_sent = self.reminders.clone();
        let is_open_sent = self.is_open.clone();
        let scrubber_sent = self.scrubber.clone();
        let card_sent = card.clone();
        let url_sent = url.clone();
        let rendered_for_desk = desk_rendered.clone();
        let group_desk = group.clone();
        let queue_sent = self.queue.clone();
        opts.on_sent = Some(Arc::new(move |message_id, was_silent| {
            *msg_slot.lock().unwrap() = Some(message_id);
            store.add_ref(&id_sent, &chat_s, message_id);
            if waits_on_user(&card_sent) {
                if let Some(ref desk) = desk_sent {
                    let raw_title = card_sent["title"].as_str().unwrap_or("");
                    let title = match &scrubber_sent {
                        Some(sc) if sc.any() => sc.scrub(raw_title, None),
                        _ => raw_title.to_owned(),
                    };
                    let id_check = id_sent.clone();
                    let still_waiting: Arc<dyn Fn() -> bool + Send + Sync> = match &is_open_sent {
                        Some(f) => {
                            let f = f.clone();
                            Arc::new(move || f(&id_check))
                        }
                        None => Arc::new(|| true),
                    };
                    let answers: Vec<String> = card_sent["payload"]["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|o| o["label"].as_str().map(str::to_owned))
                        .collect();
                    let (vh, vr) = rendered_for_desk
                        .lock()
                        .unwrap()
                        .clone()
                        .unwrap_or_default();
                    let (moved, retired) = manager_card_move_hooks(store.clone(), reminders_sent.clone(), queue_sent.clone(), &id_sent, &chat_s);
                    desk.put(
                        &chat_s,
                        DeskEntry {
                            key: mcard_desk_key(&id_sent),
                            icon: card_icon(card_sent["kind"].as_str().unwrap_or_default()).to_owned(),
                            project: card_sent["projectName"].as_str().map(str::to_owned),
                            title,
                            since: card_sent["createdAt"].as_i64().unwrap_or_else(now_ms),
                            urgent: card_sent["kind"] == "urgent",
                            report: crate::assistant::cards::is_report_kind(card_sent["kind"].as_str().unwrap_or_default()),
                            message_id: Some(message_id),
                            still_waiting,
                            view: Arc::new(move || Some((vh.clone(), vr.clone()))),
                            groups: vec![group_desk.clone()],
                            answers,
                            moved: Some(moved),
                            retired: Some(retired),
                        },
                    );
                }
            }
            // A decision sent silently gets one reminder if it is still open later.
            if was_silent && REMINDED_KINDS.contains(&card_sent["kind"].as_str().unwrap_or_default()) {
                if let Some(ref rem) = reminders_sent {
                    let raw_title = card_sent["title"].as_str().unwrap_or("");
                    let title = match &scrubber_sent {
                        Some(sc) if sc.any() => sc.scrub(raw_title, None),
                        _ => raw_title.to_owned(),
                    };
                    let id_rem = id_sent.clone();
                    let still_waiting: Arc<dyn Fn() -> bool + Send + Sync> = match &is_open_sent {
                        Some(f) => {
                            let f = f.clone();
                            Arc::new(move || f(&id_rem))
                        }
                        None => Arc::new(|| true),
                    };
                    rem.schedule(ReminderRequest {
                        chat_id: chat_s.clone(),
                        message_id,
                        still_waiting,
                        label: format!("{} card", card_sent["kind"].as_str().unwrap_or("needs_decision")),
                        project: card_sent["projectName"].as_str().map(str::to_owned),
                        title: Some(title),
                        url: url_sent.clone(),
                    });
                }
            }
        }));
        // Refused (a 400 is never retried), past its deadline or its chat gone: on record, not assumed sent.
        let threaded_drop = self.threaded.clone();
        let chat_drop = chat.to_owned();
        let codes_drop = codes.clone();
        let queue_drop = self.queue.clone();
        let silent_drop = self.silent.clone();
        let scrubber_drop = self.scrubber.clone();
        let card_drop = card.clone();
        let url_drop = url.clone();
        opts.on_dropped = Some(Arc::new(move |why| {
            codes_drop.drop_group(&group);
            // Not on the phone after all. A follow-up still to come names it instead; one that already
            // counted on it sent nothing, so the line naming it goes now, under the user's reply.
            let asked = threaded_drop.lock().unwrap().remove(&format!("{id_f}\n{chat_drop}"));
            if asked == Some(true) {
                if let Some((reply_to, loud)) = thread {
                    let raw_title = card_drop["title"].as_str().unwrap_or("");
                    let title = match &scrubber_drop {
                        Some(sc) if sc.any() => sc.scrub(raw_title, None),
                        _ => raw_title.to_owned(),
                    };
                    let formatted = format_new_card_pointer(
                        card_drop["projectName"].as_str(),
                        &[title],
                        url_drop.as_deref(),
                    );
                    let mut p_opts = SendTaskOptions::new("card pointer");
                    let silent_p = silent_drop.clone();
                    p_opts.silent = Some(Arc::new(move || !loud && silent_p()));
                    let message = Message {
                        html: formatted.html,
                        markup: formatted.markup,
                        fallback_html: formatted.fallback_html,
                        reply_to: Some(reply_to),
                    };
                    queue_drop.enqueue(&chat_drop, send_message_task(&queue_drop, &chat_drop, message, p_opts));
                }
            }
            store_f.failed(&id_f, why);
        }));
        let reply_to = thread.map(|(m, _)| m);
        if let Some((primed, prime_fn, batch_texts)) = batch_prime {
            let primed = primed.clone();
            let prime_fn = prime_fn.clone();
            let batch_texts = batch_texts.clone();
            let codes_b = codes.clone();
            let chat_b = chat.to_owned();
            let shown_b = shown.clone();
            let url_b = url.clone();
            let base_b = base.clone();
            let extras_b = extras.clone();
            let desk_slot = desk_rendered.clone();
            let task = send_built_message_task(
                &self.queue,
                chat,
                Arc::new(move || {
                    let (primed, prime_fn, batch_texts, codes_b, chat_b, shown_b, url_b, base_b, extras_b, desk_slot) = (
                        primed.clone(),
                        prime_fn.clone(),
                        batch_texts.clone(),
                        codes_b.clone(),
                        chat_b.clone(),
                        shown_b.clone(),
                        url_b.clone(),
                        base_b.clone(),
                        extras_b.clone(),
                        desk_slot.clone(),
                    );
                    Box::pin(async move {
                        let _ = primed
                            .get_or_init(|| async move {
                                let futs = batch_texts.iter().map(|t| prime_fn(t.clone()));
                                futures_util::future::join_all(futs).await;
                            })
                            .await;
                        let (html, rows, fallback_html) = Self::build_message(
                            &codes_b,
                            &chat_b,
                            &shown_b,
                            detail,
                            url_b.as_deref(),
                            base_b.as_deref(),
                            extras_b.as_ref(),
                        );
                        *desk_slot.lock().unwrap() = Some((html.clone(), rows.clone()));
                        Arc::new(Message {
                            html,
                            markup: (!rows.is_empty()).then(|| json!({"inline_keyboard": rows})),
                            fallback_html,
                            reply_to,
                        })
                    })
                }),
                opts,
            );
            self.queue.enqueue(chat, task);
        } else {
            let (html, rows, fallback_html) =
                Self::build_message(&codes, chat, &shown, detail, url.as_deref(), base.as_deref(), extras.as_ref());
            *desk_rendered.lock().unwrap() = Some((html.clone(), rows.clone()));
            let message = Message {
                html,
                markup: (!rows.is_empty()).then(|| json!({"inline_keyboard": rows})),
                fallback_html,
                reply_to,
            };
            self.queue.enqueue(chat, send_message_task(&self.queue, chat, message, opts));
        }

        // Files follow the card silently, replying to its message, only at Full detail.
        if detail == Detail::Full {
            if let (Some(home), Some(files)) = (
                self.home.as_ref(),
                card["payload"]["files"].as_array().filter(|f| !f.is_empty()),
            ) {
                let keep_media = note_media(self.store.clone(), id.clone(), chat.to_owned());
                for task in card_file_tasks(chat, home, &kind, files, card_msg_id.clone(), base.is_some(), keep_media) {
                    self.queue.enqueue(chat, task);
                }
            }
        }
    }
}

impl Sink for Relay {
    fn ready(&self) -> bool {
        !(self.recipients)().is_empty()
    }

    /// A card waiting on the user that quiet hours hold back: listed on every reachable chat's desk now,
    /// with its own buttons but no message of its own yet. An edit of the desk rings nothing; when the
    /// window ends its message goes out and that entry replaces this one (same key).
    fn list_held(&self, card: &Value) {
        let Some(ref desk) = self.desk else { return };
        if !desk_listable(card) {
            return;
        }
        let id = card["id"].as_str().unwrap_or_default();
        let detail = (self.detail_of)(card);
        let base = self.base_for(card);
        let url = self.chat_link.as_ref().and_then(|f| f(card));
        let rewritten = self.rewrite_card.as_ref().map(|f| f(card));
        let shown = rewritten.as_ref().unwrap_or(card);
        let extras = self.task_extras.as_ref().and_then(|f| f(card));
        for chat in (self.recipients)() {
            // Already there: sent meanwhile (the window ended), or listed by a restore.
            if desk.has(&chat, &mcard_desk_key(id)) || self.is_open.as_ref().is_some_and(|f| !f(id)) {
                continue;
            }
            let (html, rows, _) = self.message(&chat, shown, detail, url.as_deref(), base.as_deref(), extras.as_ref());
            self.put_on_desk(&chat, card, None, html, rows, Some(group_of(id, &chat)));
        }
    }

    fn send(&self, cards: &[Value], header: Option<&str>) {
        let chats = (self.recipients)();
        if chats.is_empty() {
            return;
        }
        let threads: Vec<HashMap<String, (i64, bool)>> = cards.iter().map(|c| self.reply_threads(c)).collect();
        {
            let mut map = self.threaded.lock().unwrap();
            for (card, tmap) in cards.iter().zip(&threads) {
                let cid = card["id"].as_str().unwrap_or_default();
                for chat_id in tmap.keys() {
                    if chats.contains(chat_id) {
                        map.insert(format!("{cid}\n{chat_id}"), false);
                    }
                }
            }
            if map.len() > 500 {
                map.clear();
            }
        }
        let batch_prime: Option<BatchPrime> = self.prime_paths.as_ref().map(|prime| {
            let texts: Vec<String> = cards
                .iter()
                .map(|c| {
                    let rewritten = self.rewrite_card.as_ref().map(|f| f(c));
                    let shown = rewritten.as_ref().unwrap_or(c);
                    format!(
                        "{}\n{}",
                        shown["title"].as_str().unwrap_or(""),
                        shown["body"].as_str().unwrap_or("")
                    )
                })
                .collect();
            (Arc::new(tokio::sync::OnceCell::new()), prime.clone(), Arc::new(texts))
        });
        for chat in &chats {
            if let Some(header) = header {
                let mut opts = SendTaskOptions::new("away header");
                let silent = self.silent.clone();
                opts.silent = Some(Arc::new(move || silent()));
                let message = Message { html: format!("<b>{}</b>", escape_html(header)), markup: None, fallback_html: None, reply_to: None };
                self.queue.enqueue(chat, send_message_task(&self.queue, chat, message, opts));
            }
            for (card, tmap) in cards.iter().zip(&threads) {
                self.send_one(chat, card, tmap.get(chat).copied(), batch_prime.as_ref());
            }
        }
    }

    fn changed(&self, card: &Value) {
        let id = card["id"].as_str().unwrap_or_default();
        if let Some(ref desk) = self.desk {
            desk.remove_everywhere(&mcard_desk_key(id));
        }
        let kind = card["kind"].as_str().unwrap_or_default();
        // The relay's own cards end themselves when their request does; a notice is rewritten below.
        if (kind == "approval" || kind == "question") && !is_link_only_card(card) {
            return;
        }
        let base = self.base_for(card);
        let rewritten = self.rewrite_card.as_ref().map(|f| f(card));
        let shown = rewritten.as_ref().unwrap_or(card);
        let body = if is_link_only_card(card) {
            let zone = self.zone.as_ref().and_then(|f| f());
            waiting_notice_html(
                card,
                card["payload"]["answerInPpm"].as_str().unwrap_or("design"),
                zone.as_deref(),
            )
        } else {
            format_manager_card(Self::view(shown, base.as_deref()), (self.detail_of)(card)).html
        };
        let zone = self.zone.as_ref().and_then(|f| f());
        let end = card_end_line_with(card, &EndLineOptions { detail: (self.detail_of)(card), zone: zone.as_deref(), now: Some(self.clock.now()) });
        let html = format!("{body}\n\n{end}");
        let reachable = (self.recipients)();
        for (chat, message_id) in self.store.refs(id) {
            self.codes.drop_group(&group_of(id, &chat));
            if !reachable.contains(&chat) {
                continue;
            }
            let mut opts = SendTaskOptions::new("card ended");
            opts.final_ = true;
            self.queue.enqueue(&chat, edit_message_task(&chat, message_id, html.clone(), None, opts, true));
        }
    }

    /// A manager rewrote its open card (`report_update`): every copy is edited in place with fresh buttons for the new
    /// version (the old ones are spent, so a press on what the user no longer sees cannot land), and one short line under
    /// each copy says so, ringing as the card itself would.
    fn updated(&self, card: &Value) {
        let id = card["id"].as_str().unwrap_or_default().to_owned();
        let reachable = (self.recipients)();
        let detail = (self.detail_of)(card);
        let base = self.base_for(card);
        let url = self.chat_link.as_ref().and_then(|f| f(card));
        let rewritten = self.rewrite_card.as_ref().map(|f| f(card));
        let shown = rewritten.as_ref().unwrap_or(card);
        let extras = self.task_extras.as_ref().and_then(|f| f(card));
        let line = updated_line_html(card);
        let kind = card["kind"].as_str().unwrap_or_default().to_owned();
        let refs = self.store.refs(&id);
        // The old version's codes go once per chat, before any copy is drawn again: a chat can hold several copies (the
        // card, and one sent back under a reply), and dropping per copy would spend the codes the previous copy just got.
        let chats: std::collections::BTreeSet<&String> = refs.iter().map(|(chat, _)| chat).collect();
        for chat in chats {
            self.codes.drop_group(&group_of(&id, chat));
        }
        for (chat, message_id) in refs.iter().cloned() {
            if !reachable.contains(&chat) {
                continue;
            }
            let (html, rows, _) = self.message(&chat, shown, detail, url.as_deref(), base.as_deref(), extras.as_ref());
            let markup = (!rows.is_empty()).then(|| json!({"inline_keyboard": rows}));
            self.queue.enqueue(&chat, edit_message_task(&chat, message_id, html, markup, SendTaskOptions::new("card updated"), false));
            let mut opts = SendTaskOptions::new("card updated line");
            let (silent, kind) = (self.silent.clone(), kind.clone());
            opts.silent = Some(Arc::new(move || kind != "urgent" && silent()));
            let msg = Message { html: line.clone(), markup: None, fallback_html: None, reply_to: Some(message_id) };
            self.queue.enqueue(&chat, send_message_task(&self.queue, &chat, msg, opts));
        }
    }

    /// The user snoozed the card: every copy keeps its text, loses the buttons that answer, says until when, and gets one
    /// Show now button; it leaves the pinned desk. Edited silently. The relay's own approval and question copies are left
    /// as they are (they are answered there, and snoozed from PPM).
    fn snoozed(&self, card: &Value) {
        let id = card["id"].as_str().unwrap_or_default().to_owned();
        if let Some(ref desk) = self.desk {
            desk.remove_everywhere(&mcard_desk_key(&id));
        }
        let kind = card["kind"].as_str().unwrap_or_default();
        if (kind == "approval" || kind == "question") && !is_link_only_card(card) {
            return;
        }
        let Some(until) = card["snoozedUntil"].as_i64() else { return };
        let base = self.base_for(card);
        let rewritten = self.rewrite_card.as_ref().map(|f| f(card));
        let shown = rewritten.as_ref().unwrap_or(card);
        let body = format_manager_card(Self::view(shown, base.as_deref()), (self.detail_of)(card)).html;
        let zone = self.zone.as_ref().and_then(|f| f());
        let html = format!("{body}\n\n{}", super::card_snooze_buttons::snoozed_line(until, self.clock.now(), zone.as_deref()));
        let reachable = (self.recipients)();
        let refs = self.store.refs(&id);
        let chats: std::collections::BTreeSet<&String> = refs.iter().map(|(chat, _)| chat).collect();
        for chat in chats {
            self.codes.drop_group(&group_of(&id, chat));
        }
        for (chat, message_id) in refs.iter().cloned() {
            if !reachable.contains(&chat) {
                continue;
            }
            let show = self.codes.mint(&chat, &group_of(&id, &chat), Action::Card(CardPress { card_id: id.clone(), op: "unsnooze".into(), ..CardPress::default() }));
            let markup = json!({"inline_keyboard": [[{"text": super::card_snooze_buttons::SHOW_NOW, "callback_data": show}]]});
            self.queue.enqueue(&chat, edit_message_task(&chat, message_id, html.clone(), Some(markup), SendTaskOptions::new("card snoozed"), false));
        }
    }

    /// The user brought a snoozed card back with Show now: every copy gets its answer buttons back, edited in place with
    /// no line under it and no sound (unlike a manager's rewrite, nothing new is said).
    fn unsnoozed(&self, card: &Value) {
        let id = card["id"].as_str().unwrap_or_default().to_owned();
        let kind = card["kind"].as_str().unwrap_or_default();
        if (kind == "approval" || kind == "question") && !is_link_only_card(card) {
            return;
        }
        let reachable = (self.recipients)();
        let detail = (self.detail_of)(card);
        let base = self.base_for(card);
        let url = self.chat_link.as_ref().and_then(|f| f(card));
        let rewritten = self.rewrite_card.as_ref().map(|f| f(card));
        let shown = rewritten.as_ref().unwrap_or(card);
        let extras = self.task_extras.as_ref().and_then(|f| f(card));
        let refs = self.store.refs(&id);
        let chats: std::collections::BTreeSet<&String> = refs.iter().map(|(chat, _)| chat).collect();
        for chat in chats {
            self.codes.drop_group(&group_of(&id, chat));
        }
        for (chat, message_id) in refs.iter().cloned() {
            if !reachable.contains(&chat) {
                continue;
            }
            let (html, rows, _) = self.message(&chat, shown, detail, url.as_deref(), base.as_deref(), extras.as_ref());
            let markup = (!rows.is_empty()).then(|| json!({"inline_keyboard": rows}));
            self.queue.enqueue(&chat, edit_message_task(&chat, message_id, html, markup, SendTaskOptions::new("card back"), false));
        }
    }

    /// A snoozed card is back: its old copies point at the new message about to ring, with no buttons left.
    fn resurfaced(&self, card: &Value) {
        let id = card["id"].as_str().unwrap_or_default().to_owned();
        let kind = card["kind"].as_str().unwrap_or_default();
        if (kind == "approval" || kind == "question") && !is_link_only_card(card) {
            return;
        }
        let base = self.base_for(card);
        let rewritten = self.rewrite_card.as_ref().map(|f| f(card));
        let shown = rewritten.as_ref().unwrap_or(card);
        let body = format_manager_card(Self::view(shown, base.as_deref()), (self.detail_of)(card)).html;
        let html = format!("{body}\n\n{}", super::card_snooze_buttons::REMINDED_BELOW);
        let reachable = (self.recipients)();
        let refs = self.store.refs(&id);
        let chats: std::collections::BTreeSet<&String> = refs.iter().map(|(chat, _)| chat).collect();
        for chat in chats {
            self.codes.drop_group(&group_of(&id, chat));
        }
        for (chat, message_id) in refs.iter().cloned() {
            if reachable.contains(&chat) {
                self.queue.enqueue(&chat, edit_message_task(&chat, message_id, html.clone(), None, SendTaskOptions::new("card back"), false));
            }
        }
    }

    fn overdue(&self, card: &Value) {
        let chats = (self.recipients)();
        if chats.is_empty() {
            return;
        }
        let url = self.chat_link.as_ref().and_then(|f| f(card));
        for chat in &chats {
            self.send_notice(chat, card, url.as_deref(), "overdue", true);
        }
    }
}

// ---- the server's own pieces -------------------------------------------------------------------------------------

/// The one line under a card its manager rewrote: which card, and the reason the manager gave.
pub fn updated_line_html(card: &Value) -> String {
    let id = card["id"].as_str().unwrap_or_default();
    let short: String = id.chars().take(8).collect();
    let title = super::card_format::one_line(card["title"].as_str().unwrap_or(""));
    let reason = card["payload"]["updateNote"].as_str().filter(|r| !r.trim().is_empty());
    let mut html = format!("🔄 <b>Card {} updated</b>: {}", escape_html(&short), escape_html(&title));
    if let Some(reason) = reason {
        html.push_str(&format!("
<i>{}</i>", escape_html(&super::card_format::one_line(reason))));
    }
    html.push_str("
<i>The card above shows the new version; its old buttons no longer work.</i>");
    html
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The wall clock, with timers on tokio.
pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> i64 {
        now_ms()
    }
    fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel {
        let task = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(ms.max(0) as u64)).await;
            f();
        });
        Box::new(move || task.abort())
    }
}

fn open(s: &Server) -> Result<crate::storage::Db, String> {
    crate::storage::open_known(&s.home, Some(s.db_id)).map_err(|e| e.to_string())
}

fn assistant_settings(db: &Connection) -> rusqlite::Result<Value> {
    let stored: Option<String> = db.query_row("SELECT value FROM settings WHERE key='assistant'", [], |r| r.get(0)).optional()?;
    Ok(stored.and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or(Value::Null))
}

fn cards_where(db: &Connection, clause: &str) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare(&crate::chat::remembered_approvals::key_join(&format!("SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key WHERE {clause}")))?;
    let rows = stmt.query_map([], crate::assistant::cards::render)?.collect();
    rows
}

/// The card store behind the relay, on the server's database.
pub struct LiveStore(pub Server);

impl RelayStore for LiveStore {
    fn add_ref(&self, card_id: &str, chat: &str, message_id: i64) {
        self.record(card_id, chat, message_id, false);
    }

    fn refs(&self, card_id: &str) -> Vec<(String, i64)> {
        self.stored_refs(card_id).iter().filter(|r| r["followUp"] != true).filter_map(|r| Some((r["chatId"].as_str()?.to_owned(), r["messageId"].as_i64()?))).collect()
    }

    fn move_ref(&self, card_id: &str, chat: &str, old_id: i64, new_id: i64) {
        super::recent_sent::moved(chat, old_id, new_id);
        super::recent_sent::record_card(chat, new_id, card_id, false);
        self.edit_refs(card_id, "record where it moved", true, |refs| {
            refs.retain(|r| !same_message(r, chat, old_id) && !same_message(r, chat, new_id));
            refs.push(json!({"chatId": chat, "messageId": new_id}));
            refs.push(json!({"chatId": chat, "messageId": old_id, "followUp": true, "movedFrom": true}));
        });
    }

    fn drop_ref(&self, card_id: &str, chat: &str, message_id: i64) {
        super::recent_sent::forget(chat, message_id);
        self.edit_refs(card_id, "forget a deleted message", false, |refs| refs.retain(|r| !same_message(r, chat, message_id)));
    }

    fn set_media_refs(&self, card_id: &str, chat: &str, message_ids: &[i64], replace: bool) {
        self.edit_refs(card_id, "record its pictures and files", true, |refs| {
            refs.retain(|r| {
                !(r["chatId"] == chat && (message_ids.iter().any(|id| r["messageId"] == *id) || (replace && r["media"] == true)))
            });
            refs.extend(message_ids.iter().map(|id| json!({"chatId": chat, "messageId": id, "followUp": true, "media": true})));
        });
    }

    fn media_refs(&self, card_id: &str, chat: &str) -> Vec<i64> {
        self.stored_refs(card_id).iter().filter(|r| r["chatId"] == chat && r["media"] == true).filter_map(|r| r["messageId"].as_i64()).collect()
    }

    fn failed(&self, card_id: &str, why: &str) {
        let cut = slice_utf16(why, 300);
        let at = now_ms();
        let done = open(&self.0).and_then(|db| {
            db.execute(
                "UPDATE assistant_cards SET outbound_error=?, updated_at=? WHERE id=?",
                params![cut, at, card_id],
            )
            .map_err(|e| e.to_string())
        });
        if let Err(e) = done {
            log_warn!("telegram", "card {card_id}: could not record the failed send: {e}");
        }
    }
}

fn slice_utf16(s: &str, max_units: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    if units.len() <= max_units {
        return s.to_owned();
    }
    String::from_utf16_lossy(&units[..max_units])
}

impl LiveStore {
    /// Records a message of the card; `follow_up` marks the manager's answer to a reply, which is kept apart from the
    /// card's own copies and is never one to answer under.
    pub fn record(&self, card_id: &str, chat: &str, message_id: i64, follow_up: bool) {
        super::recent_sent::record_card(chat, message_id, card_id, follow_up);
        self.edit_refs(card_id, "record its message", true, |refs| {
            refs.retain(|r| !same_message(r, chat, message_id));
            refs.push(if follow_up { json!({"chatId": chat, "messageId": message_id, "followUp": true}) } else { json!({"chatId": chat, "messageId": message_id}) });
        });
    }

    /// The card's stored refs, rewritten by `edit` in one transaction (capped per kind when `cap`).
    fn edit_refs(&self, card_id: &str, what: &str, cap: bool, edit: impl FnOnce(&mut Vec<Value>)) {
        let result = open(&self.0).and_then(|mut db| {
            // A write transaction from the start: a deferred one reads first, and its upgrade to a write is refused at once
            // ("database is locked", which no busy timeout waits out) when another write landed in between. A copy left
            // unrecorded that way could not be found again: a reply to it went to the Assistant, not to its card.
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
            let stored: Option<Option<String>> = tx.query_row("SELECT telegram_refs_json FROM assistant_cards WHERE id=?", [card_id], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
            let Some(stored) = stored else { return Ok(()) };
            let mut refs: Vec<Value> = stored.and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default();
            edit(&mut refs);
            let all = if cap { cap_refs(refs) } else { refs };
            tx.execute("UPDATE assistant_cards SET telegram_refs_json=? WHERE id=?", params![Value::Array(all).to_string(), card_id]).map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())
        });
        if let Err(e) = result {
            log_warn!("telegram", "card {card_id}: could not {what}: {e}");
        }
    }

    fn stored_refs(&self, card_id: &str) -> Vec<Value> {
        let stored = open(&self.0).ok().and_then(|db| db.query_row("SELECT telegram_refs_json FROM assistant_cards WHERE id=?", [card_id], |r| r.get::<_, Option<String>>(0)).optional().ok().flatten().flatten());
        stored.and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
    }
}

/// The detail a project's cards show on a phone: a project with no setting gets the title only (the safe side for
/// work whose details must not reach a phone); PPM's own cards with no project are shown in full.
pub fn live_detail(s: &Server, card: &Value) -> Detail {
    if card["projectKey"].as_str().is_none_or(str::is_empty) {
        return Detail::Full;
    }
    match open(s) {
        Ok(db) => detail_in(&db, card),
        Err(_) => Detail::Title,
    }
}

/// `live_detail` on a connection already open.
pub fn detail_in(db: &Connection, card: &Value) -> Detail {
    let Some(key) = card["projectKey"].as_str().filter(|k| !k.is_empty()) else { return Detail::Full };
    let found = db
        .query_row("SELECT telegram_detail FROM manager_chats WHERE project_key=?", [key], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .or_else(|| db.query_row("SELECT telegram_detail FROM manager_project_settings WHERE project_key=?", [key], |r| r.get::<_, String>(0)).optional().ok().flatten());
    match found.as_deref() {
        Some("full") => Detail::Full,
        _ => Detail::Title,
    }
}

/// The outbound gate on the server's database, clock and card changes.
pub struct LiveDeps {
    pub s: Server,
    pub clock: Arc<dyn Clock>,
}

impl Deps for LiveDeps {
    fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    fn on_change(&self, listener: Listener) -> Cancel {
        let mut rx = card_store::changes().subscribe();
        let task = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(change) => listener(&change.card, change.change),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                }
            }
        });
        Box::new(move || task.abort())
    }

    fn quiet_end(&self) -> Result<Option<i64>, String> {
        let db = open(&self.s)?;
        let settings = assistant_settings(&db).map_err(|e| e.to_string())?;
        Ok(window_end(self.clock.now(), &Quiet::from_settings(&settings), settings["timezone"].as_str()))
    }

    fn held(&self) -> Vec<Value> {
        open(&self.s).and_then(|db| cards_where(&db, "c.outbound='held' AND c.snoozed_until IS NULL ORDER BY c.created_at, c.rowid").map_err(|e| e.to_string())).unwrap_or_default()
    }

    fn unsent_waiting(&self) -> Option<Result<Vec<Value>, String>> {
        // A card back from a snooze is owed too, a done or failed report included: the user asked to be reminded. A card
        // still snoozed is not sent.
        let clause = "c.outbound IN ('pending','skipped') AND c.status='open' AND c.snoozed_until IS NULL AND (c.kind IN ('needs_decision','urgent','approval','question','rules_change','budget') OR (c.resurfaced_at IS NOT NULL AND c.kind IN ('done','failed'))) AND COALESCE(json_extract(CASE WHEN json_valid(c.payload_json) THEN c.payload_json END,'$.queued'),0)=0 ORDER BY c.created_at, c.rowid";
        Some(open(&self.s).and_then(|db| cards_where(&db, clause).map_err(|e| e.to_string())))
    }

    fn row(&self, id: &str) -> Option<Value> {
        open(&self.s).ok().and_then(|db| card_store::read(&db, id).ok().flatten())
    }

    fn set_outbound(&self, id: &str, outbound: &'static str, at: i64) {
        let done = open(&self.s).and_then(|db| db.execute("UPDATE assistant_cards SET outbound=?,updated_at=? WHERE id=?", params![outbound, at, id]).map_err(|e| e.to_string()));
        if let Err(e) = done {
            log_warn!("telegram", "card {id}: could not record that it was {outbound}: {e}");
        }
    }
}

/// The card actions the replies call, on the server.
pub struct LiveActions(pub Server);

impl Actions for LiveActions {
    fn resume_pair(&self, id: &str) -> BoxFut<Result<(), String>> {
        let (s, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move { crate::ai_messages::pairs::resume(&s, &id, "telegram").await.map(|_| ()) })
    }
    fn dismiss(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<(), Fail>> {
        let (s,id)=(self.0.clone(),id.to_owned());
        Box::pin(async move {
            let live=Live::open(s).await;
            card_actions::dismiss_card_as(&id,&body,actor,&live,&live).await.map(|_| ())
        })
    }
    fn find(&self, chat: &str, message_id: i64) -> BoxFut<Option<Value>> {
        let (s, chat) = (self.0.clone(), chat.to_owned());
        Box::pin(async move {
            api::db(s, move |db| {
                // The same message id in another chat is another message.
                let id: Option<String> = db
                    .query_row(
                        "SELECT id FROM assistant_cards WHERE telegram_refs_json IS NOT NULL AND EXISTS (SELECT 1 FROM json_each(assistant_cards.telegram_refs_json) AS r WHERE json_extract(r.value,'$.chatId')=?1 AND json_extract(r.value,'$.messageId')=?2) ORDER BY created_at DESC LIMIT 1",
                        params![chat, message_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(match id {
                    Some(id) => card_store::read(db, &id)?,
                    None => None,
                })
            })
            .await
            .ok()
            .flatten()
        })
    }

    fn get(&self, id: &str) -> BoxFut<Option<Value>> {
        let (s, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move { api::db(s, move |db| Ok(card_store::read(db, &id)?)).await.ok().flatten() })
    }

    fn ok(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
        let (s, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move {
            let live = Live::open(s).await;
            let forward = live.forward();
            card_actions::ok_card(&id, &body, actor, &live, &live, &forward).await
        })
    }

    fn choose(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
        let (s, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move {
            let live = Live::open(s).await;
            let forward = live.forward();
            card_actions::choose_card_option(&id, &body, actor, &live, &live, &forward).await
        })
    }

    fn reply(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
        let (s, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move {
            let live = Live::open(s).await;
            let forward = live.forward();
            card_actions::reply_to_card(&id, &body, actor, &live, &live, &forward).await
        })
    }

    fn decide_rules(&self, project: &str, action: &str, hash: &str) -> BoxFut<Result<(), String>> {
        let (s, project, action, hash) =
            (self.0.clone(), project.to_owned(), action.to_owned(), hash.to_owned());
        Box::pin(async move {
            crate::org::decide_manager_from_telegram(s, &project, &action, &hash).await
        })
    }

    fn decide_layer(&self, kind: &str, id: &str, action: &str, hash: &str) -> BoxFut<Result<(), String>> {
        let (s, kind, id, action, hash) =
            (self.0.clone(), kind.to_owned(), id.to_owned(), action.to_owned(), hash.to_owned());
        Box::pin(async move {
            // A held edit of a project file (the card glossary, the rules for child chats): decided by that file, not
            // by an org layer.
            if let Some(held) = crate::assistant::held_file::by_scope(&kind) {
                return held.decide(&s, &id, &action, &hash).await;
            }
            crate::org::decide_layer_from_telegram(s, &kind, &id, &action, &hash).await
        })
    }

    fn lesson(&self, item: &str, action: &str, target: &str) -> BoxFut<Result<String, String>> {
        let (s, item, action, target) = (self.0.clone(), item.to_owned(), action.to_owned(), target.to_owned());
        Box::pin(async move {
            let said = match action.as_str() {
                "save_all" => crate::learn::daily::save_all(&s, "telegram").await.map_err(|e| e.1),
                "review_each" => crate::learn::daily::review_each(&s).await.map(|n| n + " Decide them in PPM or here.").map_err(|e| e.1),
                "remove" | "keep" | "lock" => crate::learn::effects::answer_retire(&s, &item, &action, "telegram").await.map(|(said, _)| said).map_err(|e| e.1),
                _ => lesson_press(&s, &item, &action, &target).await,
            };
            // The day's card shows what still waits (ppm/154 phase D3).
            crate::learn::daily::refresh(&s).await;
            said
        })
    }
}

/// A lesson card's Save or Not useful, pressed on Telegram.
async fn lesson_press(s: &crate::Server, item: &str, action: &str, target: &str) -> Result<String, String> {
    let done = if action == "save" {
        crate::learn::adopt::save(s, item, target, None, "telegram").await
    } else {
        crate::learn::adopt::reject(s, item, "telegram").await
    };
    match done {
        Ok(it) if it["status"] == "adopted" && it["target"] == "skill" => Ok("Saved to the skill.".into()),
        Ok(it) if it["status"] == "adopted" => Ok("Saved to memory.".into()),
        Ok(it) if it["status"] == "proposed" => Ok("Saved: approve the rules change to put it in force.".into()),
        Ok(_) => Ok("Marked not useful.".into()),
        Err(e) => Err(e.1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::{
        client::fake::{client, Fake},
        send_queue::Options,
    };
    use std::{sync::Mutex, time::Duration};

    #[derive(Default)]
    struct Store {
        refs: Mutex<Vec<(String, String, i64)>>,
        failed: Mutex<Vec<String>>,
    }
    impl RelayStore for Store {
        fn add_ref(&self, card: &str, chat: &str, message_id: i64) {
            self.refs.lock().unwrap().push((card.into(), chat.into(), message_id));
        }
        fn refs(&self, card: &str) -> Vec<(String, i64)> {
            self.refs.lock().unwrap().iter().filter(|r| r.0 == card).map(|r| (r.1.clone(), r.2)).collect()
        }
        fn failed(&self, card: &str, why: &str) {
            self.failed.lock().unwrap().push(format!("{card}: {why}"));
        }
    }

    struct Rig {
        relay: Relay,
        fake: Arc<Fake>,
        store: Arc<Store>,
        codes: Arc<Codes<Action>>,
        silent: Arc<Mutex<bool>>,
    }

    fn rig(chats: Vec<&'static str>, detail: Detail) -> Rig {
        let fake = Fake::new();
        let c = Arc::new(client(&fake));
        let queue = SendQueue::new(c, Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let store = Arc::new(Store::default());
        let codes = Arc::new(Codes::system_clock());
        let silent = Arc::new(Mutex::new(false));
        let s = silent.clone();
        let relay = Relay {
            queue,
            codes: codes.clone(),
            recipients: Arc::new(move || chats.iter().map(|c| c.to_string()).collect()),
            detail_of: Arc::new(move |_| detail),
            silent: Arc::new(move || *s.lock().unwrap()),
            store: store.clone(),
            home: None,
            chat_link: None,
            file_link_base: None,
            answering: None,
            threaded: Arc::default(),
            relay_card: None,
            is_showing: None,
            live_card: None,
            session_title: None,
            session_provider: None,
            desk: None,
            reminders: None,
            is_open: None,
            open_cards: None,
            scrubber: None,
            zone: None,
            clock: Arc::new(SystemClock),
            rewrite_card: None,
            task_extras: None,
            prime_paths: None,
        };
        Rig { relay, fake, store, codes, silent }
    }

    fn decision(id: &str) -> Value {
        json!({"id":id,"kind":"needs_decision","projectName":"ppm","title":"Ship it?","body":"ready","payload":{},"status":"open","okOffered":true,"answer":null})
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_dismiss_checks_revision_and_records_telegram_channel() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let db = open(&server).unwrap();
        db.execute("INSERT INTO assistant_cards(id,kind,title,status,payload_json,created_at,updated_at) VALUES('dismiss-live','needs_decision','Choose','open',json_object('rev',2),10,10)", []).unwrap();
        crate::assistant::card_reply_requests::create(&db,"dismiss-live","reply","manager",&json!({"channel":"telegram"}),"Why?",10).unwrap();
        let replies = super::super::card_replies::CardReplies::new(Box::new(LiveActions(server)));
        let mut press = CardPress {card_id:"dismiss-live".into(),op:"dismiss".into(),rev:Some(1),..CardPress::default()};
        let old = replies.press("5",&press,&||{},&|_,_|String::new(),&|_|String::new(),&|_|{}).await;
        assert_eq!(old,card_actions::CARD_CHANGED);
        assert_eq!(card_store::read(&db,"dismiss-live").unwrap().unwrap()["status"],"open");
        press.rev=Some(2);
        assert_eq!(replies.press("5",&press,&||{},&|_,_|String::new(),&|_|String::new(),&|_|{}).await,"Dismissed.");
        let card=card_store::read(&db,"dismiss-live").unwrap().unwrap();
        assert_eq!(card["answer"]["channel"],"telegram");
        assert_eq!(card["replyRequests"][0]["state"],"closed");
        assert_eq!(replies.press("5",&press,&||{},&|_,_|String::new(),&|_|String::new(),&|_|{}).await,"Dismissed.");
    }

    #[tokio::test]
    async fn decision_dismiss_after_text_reply_is_chat_bound_and_keeps_choices() {
        let r=rig(vec!["5"],Detail::Full);
        let mut card=decision("text-reply");
        card["replyRequests"]=json!([{"state":"pending","reply":"Why?"}]);
        r.relay.send(&[card],None); r.relay.queue.when_idle().await;
        let sent=r.fake.sent("sendMessage");
        let buttons=sent[0]["reply_markup"]["inline_keyboard"].as_array().unwrap().iter().flat_map(|r|r.as_array().unwrap()).collect::<Vec<_>>();
        assert!(buttons.iter().any(|b| b["text"]=="OK"));
        let dismiss=buttons.iter().find(|b| b["text"]=="Dismiss").unwrap();
        let code=dismiss["callback_data"].as_str().unwrap();
        assert!(matches!(r.codes.peek(Some(code),"5"),super::super::buttons::Take::Ok{action:Action::Card(CardPress{op,..}),..} if op=="dismiss"));
        assert!(!matches!(r.codes.peek(Some(code),"other"),super::super::buttons::Take::Ok{..}));
    }

    #[tokio::test]
    async fn report_read_button_is_chat_bound_and_uses_report_route_not_decision_ok() {
        for kind in ["done", "failed"] {
            let r = rig(vec!["5"], Detail::Full);
            let mut card = decision("read-report");
            card["kind"] = json!(kind);
            r.relay.send(&[card], None);
            r.relay.queue.when_idle().await;
            let sent = r.fake.sent("sendMessage");
            let button = &sent[0]["reply_markup"]["inline_keyboard"][0][0];
            assert_eq!(button["text"], "OK (read)");
            let code = button["callback_data"].as_str().unwrap();
            assert!(matches!(r.codes.peek(Some(code), "5"), super::super::buttons::Take::Ok { action: Action::Report { dismiss: Some(id), .. }, .. } if id == "read-report"));
            assert!(matches!(r.codes.peek(Some(code), "6"), super::super::buttons::Take::No));
        }
    }

    #[tokio::test]
    async fn a_decision_goes_to_every_chat_with_an_ok_that_works_only_there_and_is_recorded() {
        let r = rig(vec!["5", "6"], Detail::Full);
        assert!(r.relay.ready());
        r.relay.send(&[decision("c1")], Some("While you were away: 1 item"));
        r.relay.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 4, "a header and a card in each chat");
        assert_eq!(sent[0]["text"], "<b>While you were away: 1 item</b>");
        let card = sent.iter().find(|m| m["chat_id"] == "5" && m["text"].as_str().unwrap().contains("Ship it?")).unwrap();
        let data = card["reply_markup"]["inline_keyboard"][0][0]["callback_data"].as_str().unwrap();
        assert!(matches!(r.codes.peek(Some(data), "5"), super::super::buttons::Take::Ok { action: Action::Card(p), .. } if p.op == "ok" && p.card_id == "c1"));
        assert!(matches!(r.codes.peek(Some(data), "6"), super::super::buttons::Take::No), "a code works in its own chat only");
        assert_eq!(r.store.refs("c1").len(), 2);
    }

    /// `report_update`: every copy of the card is edited with buttons for the new version that work, the old version's are
    /// spent, and one line goes under each copy. Two copies in one chat (the card, and one sent back under a reply) must
    /// both keep working buttons.
    #[tokio::test]
    async fn an_updated_card_is_edited_in_every_copy_with_fresh_buttons_and_one_line_under_each() {
        let r = rig(vec!["5"], Detail::Full);
        let mut card = decision("c1");
        r.relay.send(std::slice::from_ref(&card), None);
        r.relay.queue.when_idle().await;
        let old = r.fake.sent("sendMessage")[0]["reply_markup"]["inline_keyboard"][0][0]["callback_data"].as_str().unwrap().to_owned();
        assert!(r.relay.offer("5", &card, "👉 again", Some(1), None));
        r.relay.queue.when_idle().await;
        assert_eq!(r.store.refs("c1").len(), 2);
        card["title"] = json!("Ship it tonight?");
        card["payload"] = json!({"rev": 1, "updateNote": "19:10: CI green"});
        r.relay.updated(&card);
        r.relay.queue.when_idle().await;
        assert!(matches!(r.codes.peek(Some(&old), "5"), super::super::buttons::Take::No), "the old version's button is spent");
        let edits = r.fake.sent("editMessageText");
        assert_eq!(edits.len(), 2, "both copies edited");
        for e in &edits {
            assert!(e["text"].as_str().unwrap().contains("Ship it tonight?"));
            let data = e["reply_markup"]["inline_keyboard"][0][0]["callback_data"].as_str().unwrap();
            assert!(matches!(r.codes.peek(Some(data), "5"), super::super::buttons::Take::Ok { action: Action::Card(p), .. } if p.rev == Some(1)), "a working button for the new version");
        }
        let lines: Vec<Value> = r.fake.sent("sendMessage").into_iter().filter(|m| m["text"].as_str().unwrap().contains("Card c1 updated")).collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0]["text"].as_str().unwrap().contains("19:10: CI green"));
    }

    #[tokio::test]
    async fn choices_get_a_row_each_and_the_title_detail_has_no_buttons() {
        let r = rig(vec!["5"], Detail::Full);
        // A decision with choices shows each on its own row, and no OK.
        let mut card = decision("c2");
        card["payload"] = json!({"options":[{"id":"a","label":"Yes"},{"id":"b","label":"No"}]});
        r.relay.send(&[card.clone()], None);
        r.relay.queue.when_idle().await;
        let rows = r.fake.sent("sendMessage")[0]["reply_markup"]["inline_keyboard"].as_array().unwrap().clone();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0][0]["text"], "1. Yes");
        assert_eq!(rows[1][0]["text"], "2. No");
        assert_eq!(rows[2][0]["text"], "Dismiss");

        let t = rig(vec!["5"], Detail::Title);
        t.relay.send(&[decision("c3")], None);
        t.relay.queue.when_idle().await;
        let sent = t.fake.sent("sendMessage");
        assert!(sent[0].get("reply_markup").is_none_or(|m| m.is_null()));
        assert!(!sent[0]["text"].as_str().unwrap().contains("ready"), "the body stays off the phone");
    }

    #[tokio::test]
    async fn urgent_rings_while_the_user_is_at_ppm_and_others_do_not() {
        let r = rig(vec!["5"], Detail::Full);
        *r.silent.lock().unwrap() = true;
        let mut urgent = decision("u1");
        urgent["kind"] = json!("urgent");
        r.relay.send(&[urgent, decision("c4")], None);
        r.relay.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_ne!(sent[0]["disable_notification"], true);
        assert_eq!(sent[1]["disable_notification"], true);
    }

    #[tokio::test]
    async fn an_approval_is_left_to_the_chat_engine_and_a_card_that_ended_is_rewritten_without_buttons() {
        let r = rig(vec!["5"], Detail::Full);
        let mut approval = decision("a1");
        approval["kind"] = json!("approval");
        r.relay.send(&[approval, decision("c5")], None);
        r.relay.queue.when_idle().await;
        assert_eq!(r.fake.sent("sendMessage").len(), 1);

        let mut ended = decision("c5");
        ended["status"] = json!("answered");
        ended["answer"] = json!({"by":"user","note":"Sent to the ppm manager."});
        ended["okOffered"] = json!(false);
        r.relay.changed(&ended);
        r.relay.queue.when_idle().await;
        let edits = r.fake.sent("editMessageText");
        assert_eq!(edits.len(), 1);
        assert!(edits[0]["text"].as_str().unwrap().ends_with("<i>Sent to the ppm manager.</i>"));
        assert!(edits[0].get("reply_markup").is_none_or(|m| m.is_null()));
        // The card's codes are spent.
        assert_eq!(r.codes.len(), 0);
    }

    #[tokio::test]
    async fn no_chat_means_not_ready_and_nothing_is_sent() {
        let r = rig(vec![], Detail::Full);
        assert!(!r.relay.ready());
        r.relay.send(&[decision("c6")], Some("x"));
        r.relay.queue.when_idle().await;
        assert!(r.fake.sent("sendMessage").is_empty());
    }

    #[tokio::test]
    async fn card_files_follow_as_silent_documents_and_superseded_cards_thread_replies() {
        let dir = tempfile::tempdir().unwrap();
        let files_dir = dir.path().join("card-files");
        std::fs::create_dir_all(&files_dir).unwrap();
        let fid = "ab".repeat(16);
        let big = "cd".repeat(16);
        std::fs::write(files_dir.join(format!("{fid}.bin")), b"hello-attachment").unwrap();
        std::fs::write(files_dir.join(format!("{big}.bin")), b"x").unwrap();

        let mut r = rig(vec!["5"], Detail::Full);
        r.relay.home = Some(dir.path().to_path_buf());
        r.relay.file_link_base = Some(Arc::new(|| Some("http://localhost:8403".into())));
        r.store.add_ref("old-card", "5", 42);

        let mut card = decision("c7");
        card["payload"] = json!({
            "supersedes": [{"id": "old-card", "title": "Old"}],
            "files": [
                {"id": fid, "name": "notes.txt", "mime": "text/plain", "kind": "text", "size": 16, "sha256": "0".repeat(64)},
                {"id": big, "name": "huge.zip", "mime": "application/zip", "kind": "other", "size": 60 * 1024 * 1024, "sha256": "1".repeat(64)}
            ]
        });
        r.relay.send(&[card.clone()], None);
        r.relay.queue.when_idle().await;

        let msgs = r.fake.sent("sendMessage");
        assert_eq!(msgs.len(), 2, "card + too-large notice");
        assert_eq!(msgs[0]["reply_parameters"]["message_id"], 42, "replies under superseded card");
        let docs = r.fake.sent("sendDocument");
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0]["filename"], "notes.txt");
        assert_eq!(docs[0]["disable_notification"], true);
        assert!(docs[0]["reply_parameters"]["message_id"].as_i64().is_some());
        // The caption names the file only: the card's own message carries the one link to PPM.
        assert_eq!(docs[0]["caption"], "📎 <b>1/2.</b> notes.txt · 16 B");
        let notice = msgs[1]["text"].as_str().unwrap();
        assert!(notice.starts_with("⚠️ This file is too large to send here:\n• <b>huge.zip</b> (60.0 MB): it is over Telegram's 50 MB limit for bots"), "{notice}");
        assert!(notice.ends_with("Tap its name on the card above to watch or download the original in PPM."), "{notice}");
        assert_eq!(msgs[1]["disable_notification"], true);

        // Title-only projects omit card file attachments.
        let mut t = rig(vec!["5"], Detail::Title);
        t.relay.home = Some(dir.path().to_path_buf());
        t.relay.send(&[card], None);
        t.relay.queue.when_idle().await;
        assert!(t.fake.sent("sendDocument").is_empty());
    }

    #[tokio::test]
    async fn a_card_that_answers_a_reply_goes_under_the_older_cards_message_and_in_other_chats_names_it() {
        let mut r = rig(vec!["5", "6"], Detail::Full);
        r.relay.file_link_base = Some(Arc::new(|| Some("http://localhost:8403/".into())));
        r.store.add_ref("old-card", "5", 42);
        let mut card = decision("c9");
        card["kind"] = json!("done");
        card["payload"] = json!({"replyTo": {"cardId": "old-card", "replyId": "r1", "title": "Old <deploy>"}});
        r.relay.send(&[card], None);
        r.relay.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 2);
        let (under, elsewhere) = (sent.iter().find(|m| m["chat_id"] == "5").unwrap(), sent.iter().find(|m| m["chat_id"] == "6").unwrap());
        assert_eq!(under["reply_parameters"]["message_id"], 42, "under the card the user replied to");
        assert!(!under["text"].as_str().unwrap().contains("Replies to"), "the thread already says it");
        assert!(elsewhere.get("reply_parameters").is_none_or(Value::is_null), "no message of the older card in this chat");
        let line = elsewhere["text"].as_str().unwrap();
        assert!(line.contains("Replies to: <a href=\"http://localhost:8403/waiting?card=old-card\">Old &lt;deploy&gt;</a>"), "{line}");
    }

    #[tokio::test]
    async fn a_reply_typed_on_telegram_rings_for_its_answer_card_in_that_chat_while_the_user_waits() {
        let r = rig(vec!["5"], Detail::Full);
        *r.silent.lock().unwrap() = true;
        r.store.add_ref("old-card", "5", 42);
        let mut card = decision("c10");
        card["kind"] = json!("done");
        card["payload"] = json!({"replyTo": {"cardId": "old-card", "replyId": "r1", "title": "Old", "channel": "telegram", "chatId": "5", "at": now_ms()}});
        r.relay.send(&[card], None);
        r.relay.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_ne!(sent[0]["disable_notification"], true, "the user is holding the phone");
    }

    /// Three cards in a row, each answering what the user typed on the one before (or replacing it): every card goes under
    /// the message of the card before it, so the whole conversation is followed back by tapping the quoted message.
    #[tokio::test]
    async fn a_chain_of_three_cards_threads_each_under_the_one_before() {
        let r = rig(vec!["5"], Detail::Full);
        r.store.add_ref("a", "5", 41);
        let mut b = decision("b");
        b["payload"] = json!({"replyTo": {"cardId": "a", "replyId": "r1", "title": "First"}});
        r.relay.send(&[b], None);
        r.relay.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent[0]["reply_parameters"]["message_id"], 41, "the second card under the first");
        let b_msg = r.store.refs("b").into_iter().find(|(c, _)| c == "5").map(|(_, m)| m).expect("the second card's message is kept");
        let mut c = decision("c");
        c["payload"] = json!({"supersedes": [{"id": "b", "title": "Second"}]});
        r.relay.send(&[c], None);
        r.relay.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent[1]["reply_parameters"]["message_id"], b_msg, "the third card under the second");
    }

    #[tokio::test]
    async fn a_card_that_replaces_one_this_chat_never_got_names_it_with_a_link() {
        let mut r = rig(vec!["6"], Detail::Full);
        r.relay.file_link_base = Some(Arc::new(|| Some("http://localhost:8403".into())));
        let mut card = decision("c12");
        card["payload"] = json!({"supersedes": [{"id": "old-card", "title": "Old question"}]});
        r.relay.send(&[card], None);
        r.relay.queue.when_idle().await;
        let line = r.fake.sent("sendMessage")[0]["text"].as_str().unwrap().to_owned();
        assert!(line.contains("Replies to: <a href=\"http://localhost:8403/waiting?card=old-card\">Old question</a>"), "{line}");
    }

    /// PPM offers the OK on a long draft (it shows the card whole); Telegram keeps its one-message limit: the card goes
    /// there with no OK button, a preview of the draft and the line saying to open it in PPM.
    #[tokio::test]
    async fn a_draft_too_long_for_telegram_goes_without_ok_even_when_ppm_offers_it() {
        let r = rig(vec!["5"], Detail::Full);
        let mut card = decision("c13");
        card["sessionId"] = json!("mgr");
        card["payload"] = json!({"draft": {"to": "#releases", "text": "Line of the release notes.\n".repeat(140)}, "does": "Posts the notes."});
        assert_eq!(card["okOffered"], true, "PPM's rule offers it");
        r.relay.send(&[card], None);
        r.relay.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        let text = sent[0]["text"].as_str().unwrap();
        assert!(text.contains("open it in PPM to decide"), "{text}");
        assert!(!sent[0]["reply_markup"].to_string().contains("OK"), "no OK button on Telegram: {}", sent[0]["reply_markup"]);
    }

    #[tokio::test]
    async fn a_card_with_no_reply_link_is_sent_as_before() {
        let r = rig(vec!["5"], Detail::Full);
        r.store.add_ref("old-card", "5", 42);
        r.relay.send(&[decision("c11")], None);
        r.relay.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert!(sent[0].get("reply_parameters").is_none_or(Value::is_null));
        assert!(!sent[0]["text"].as_str().unwrap().contains("Replies to"));
    }

    #[tokio::test]
    async fn card_files_go_one_group_per_kind_and_refused_audio_goes_again_as_documents() {
        let dir = tempfile::tempdir().unwrap();
        let files_dir = dir.path().join("card-files");
        std::fs::create_dir_all(&files_dir).unwrap();
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
        png.extend(b"IHDR\0\0\x05\0\0\0\x0f\xa0");
        let files: Vec<(String, &str, &str, Vec<u8>)> = vec![
            ("01".repeat(16), "brief.pdf", "application/pdf", b"%PDF-1.7 brief".to_vec()),
            ("02".repeat(16), "take-1.mp3", "application/octet-stream", b"ID3\x04\0 one".to_vec()),
            ("03".repeat(16), "page.png", "image/png", png),
            ("04".repeat(16), "take-2.mp3", "audio/mpeg", b"ID3\x04\0 two".to_vec()),
        ];
        let mut payload = Vec::new();
        for (id, name, mime, bytes) in &files {
            std::fs::write(files_dir.join(format!("{id}.bin")), bytes).unwrap();
            payload.push(json!({"id": id, "name": name, "mime": mime, "kind": "other", "size": bytes.len(), "sha256": "0".repeat(64)}));
        }
        let mut r = rig(vec!["5"], Detail::Full);
        r.relay.home = Some(dir.path().to_path_buf());
        // The audio group is refused once (a format Telegram will not play): it goes again as documents.
        r.fake.script("sendMediaGroup", Ok(json!({"ok": true, "result": [{"message_id": 900}, {"message_id": 901}]})));
        r.fake.script("sendMediaGroup", crate::assistant::telegram::client::fake::refused(400, "Bad Request: wrong file type"));
        let mut card = decision("c9");
        card["payload"] = json!({"files": payload});
        r.relay.send(&[card], None);
        r.relay.queue.when_idle().await;

        let groups = r.fake.sent("sendMediaGroup");
        assert_eq!(groups.len(), 3, "documents, audio refused, audio again as documents");
        let names = |g: &Value| g["files"].as_array().unwrap().iter().map(|f| f["filename"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        let types = |g: &Value| g["media"].as_array().unwrap().iter().map(|m| m["type"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(names(&groups[0]), ["brief.pdf", "page.png"], "a picture goes as a document, byte for byte");
        assert_eq!(types(&groups[0]), ["document", "document"]);
        assert_eq!(groups[0]["media"][1]["caption"], "📎 <b>3/4.</b> page.png · 24 B");
        assert_eq!(names(&groups[1]), ["take-1.mp3", "take-2.mp3"]);
        assert_eq!(types(&groups[1]), ["audio", "audio"]);
        assert_eq!(groups[1]["files"][0]["mime"], "audio/mpeg", "the MIME type is read from the bytes");
        assert_eq!(types(&groups[2]), ["document", "document"]);
        for g in &groups {
            assert_eq!(g["disable_notification"], true);
            assert!(g["reply_parameters"]["message_id"].as_i64().is_some(), "the files answer the card's message");
        }
        assert!(r.fake.sent("sendDocument").is_empty() && r.fake.sent("sendAudio").is_empty());
    }

    #[tokio::test]
    async fn a_single_audio_file_plays_in_place() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("card-files")).unwrap();
        let id = "05".repeat(16);
        std::fs::write(dir.path().join("card-files").join(format!("{id}.bin")), b"ID3\x04\0...").unwrap();
        let mut r = rig(vec!["5"], Detail::Full);
        r.relay.home = Some(dir.path().to_path_buf());
        let mut card = decision("c10");
        card["payload"] = json!({"files": [{"id": id, "name": "memo.mp3", "mime": "application/octet-stream", "kind": "other", "size": 8, "sha256": "0".repeat(64)}]});
        r.relay.send(&[card], None);
        r.relay.queue.when_idle().await;
        let audio = r.fake.sent("sendAudio");
        assert_eq!(audio.len(), 1);
        assert_eq!((audio[0]["filename"].as_str(), audio[0]["mime"].as_str()), (Some("memo.mp3"), Some("audio/mpeg")));
        assert_eq!(audio[0]["caption"], "📎 memo.mp3 · 8 B");
    }

    /// ppm/187: a lone WAV goes with `sendAudio` and a lone Ogg/Opus clip as a voice note (`sendVoice`), so
    /// either plays with one tap; neither as a document.
    #[tokio::test]
    async fn a_single_wav_goes_as_audio_and_a_single_opus_clip_as_a_voice_note() {
        let dir = tempfile::tempdir().unwrap();
        let files_dir = dir.path().join("card-files");
        std::fs::create_dir_all(&files_dir).unwrap();
        let mut opus = b"OggS\0\x02".to_vec();
        opus.resize(26, 0);
        opus.extend([1, 19]);
        opus.extend(b"OpusHead\x01\x01\x38\x01\x80\xbb\0\0\0\0\0");
        let wav = b"RIFF\x24\0\0\0WAVEfmt ".to_vec();
        let mut r = rig(vec!["5"], Detail::Full);
        r.relay.home = Some(dir.path().to_path_buf());
        for (n, (name, bytes)) in [("take.wav", &wav), ("note.ogg", &opus)].into_iter().enumerate() {
            let id = format!("{:02}", n + 30).repeat(16);
            std::fs::write(files_dir.join(format!("{id}.bin")), bytes).unwrap();
            let mut card = decision(&format!("c2{n}"));
            card["payload"] = json!({"files": [{"id": id, "name": name, "mime": "application/octet-stream", "kind": "audio", "size": bytes.len(), "sha256": "0".repeat(64)}]});
            r.relay.send(&[card], None);
        }
        r.relay.queue.when_idle().await;
        let audio = r.fake.sent("sendAudio");
        assert_eq!(audio.len(), 1);
        assert_eq!((audio[0]["filename"].as_str(), audio[0]["mime"].as_str()), (Some("take.wav"), Some("audio/wav")));
        let voice = r.fake.sent("sendVoice");
        assert_eq!(voice.len(), 1);
        assert_eq!((voice[0]["filename"].as_str(), voice[0]["mime"].as_str()), (Some("note.ogg"), Some("audio/ogg")));
        assert_eq!(voice[0]["caption"], "📎 note.ogg · 47 B");
        assert!(voice[0]["reply_parameters"]["message_id"].as_i64().is_some(), "the clip answers the card's message");
        assert!(r.fake.sent("sendDocument").is_empty());
    }

    /// TS 1aad36382: a card of TTS clips (Ogg/Opus) goes as one document group from the start, never
    /// as an audio group Telegram refuses.
    #[tokio::test]
    async fn ogg_opus_clips_go_as_one_document_group() {
        let dir = tempfile::tempdir().unwrap();
        let files_dir = dir.path().join("card-files");
        std::fs::create_dir_all(&files_dir).unwrap();
        let mut opus = b"OggS\0\x02".to_vec();
        opus.resize(26, 0);
        opus.extend([1, 19]);
        opus.extend(b"OpusHead\x01\x01\x38\x01\x80\xbb\0\0\0\0\0");
        let mut payload = Vec::new();
        for (n, name) in ["07-long.ogg", "05-version-date.ogg"].iter().enumerate() {
            let id = format!("{:02}", n + 20).repeat(16);
            std::fs::write(files_dir.join(format!("{id}.bin")), &opus).unwrap();
            payload.push(json!({"id": id, "name": name, "mime": "audio/ogg", "kind": "other", "size": opus.len(), "sha256": "0".repeat(64)}));
        }
        let mut r = rig(vec!["5"], Detail::Full);
        r.relay.home = Some(dir.path().to_path_buf());
        let mut card = decision("c11");
        card["payload"] = json!({"files": payload});
        r.relay.send(&[card], None);
        r.relay.queue.when_idle().await;
        let groups = r.fake.sent("sendMediaGroup");
        assert_eq!(groups.len(), 1);
        let types: Vec<&str> = groups[0]["media"].as_array().unwrap().iter().map(|m| m["type"].as_str().unwrap()).collect();
        assert_eq!(types, ["document", "document"]);
        let names: Vec<&str> = groups[0]["files"].as_array().unwrap().iter().map(|f| f["filename"].as_str().unwrap()).collect();
        assert_eq!(names, ["07-long.ogg", "05-version-date.ogg"]);
        assert!(r.fake.sent("sendAudio").is_empty());
    }

    #[tokio::test]
    async fn approval_card_relays_with_dedupe_title_only_and_link_only_notices() {
        use crate::assistant::telegram::{
            approval_cards::ApprovalCards,
            inbound::tests::FakeBackend,
            state::{State, Store as BridgeStore},
        };
        let mut r = rig(vec!["5"], Detail::Full);
        let backend = Arc::new(FakeBackend::default());
        let approvals = ApprovalCards::for_backend(
            r.relay.queue.clone(),
            r.codes.clone(),
            BridgeStore::new(State::default(), Arc::new(|_| {})),
            backend,
            Arc::new(|| 1_000_000),
        );
        let live_card = json!({
            "requestId": "req-99",
            "tool": "Bash",
            "input": {"command": "echo ok"},
            "isQuestion": false
        });
        let a_relay = approvals.clone();
        let a_showing = approvals.clone();
        r.relay.relay_card = Some(Arc::new(move |chat, rel| a_relay.relayed(chat, rel)));
        r.relay.is_showing = Some(Arc::new(move |chat, req| a_showing.is_showing(chat, req)));
        r.relay.live_card = Some(Arc::new(move |sid, req| {
            (sid == "mgr-1" && req == "req-99").then(|| live_card.clone())
        }));
        r.relay.session_title = Some(Arc::new(|_| Some("Main Manager".into())));

        let approval = json!({
            "id": "card-a1",
            "kind": "approval",
            "projectName": "ppm",
            "sessionId": "mgr-1",
            "title": "Run echo ok",
            "body": "",
            "payload": {"requestId": "req-99"},
            "status": "open",
            "createdAt": 1000
        });
        r.relay.send(&[approval.clone()], None);
        r.relay.queue.when_idle().await;
        assert_eq!(r.fake.sent("sendMessage").len(), 1);
        assert!(r.fake.texts()[0].contains("Main Manager"));
        assert!(approvals.is_showing("5", "req-99"));
        assert_eq!(r.store.refs("card-a1").len(), 1, "on_sent records Telegram ref");

        // Second relay for the same live request is deduped via ApprovalCards::is_showing.
        r.relay.send(&[approval], None);
        r.relay.queue.when_idle().await;
        assert_eq!(r.fake.sent("sendMessage").len(), 1, "is_showing prevented duplicate relay");

        // Link-only waiting notice (design) goes out with notice HTML and no buttons, and edits on changed().
        let design = json!({
            "id": "card-d1",
            "kind": "approval",
            "projectName": "ppm",
            "sessionId": "des-1",
            "title": "Approve layout",
            "body": "",
            "payload": {"answerInPpm": "design"},
            "status": "open",
            "createdAt": 2000
        });
        r.relay.send(&[design.clone()], None);
        r.relay.queue.when_idle().await;
        assert_eq!(r.fake.sent("sendMessage").len(), 2);
        assert!(r.fake.texts()[1].contains("A Design chat waits for you"));
        let mut ended_design = design;
        ended_design["status"] = json!("answered");
        ended_design["answer"] = json!({"by": "user", "note": "Approved in PPM."});
        r.relay.changed(&ended_design);
        r.relay.queue.when_idle().await;
        assert_eq!(r.fake.sent("editMessageText").len(), 1);
        assert!(r.fake.sent("editMessageText")[0]["text"].as_str().unwrap().contains("Approved in PPM."));
    }

    #[tokio::test]
    async fn waiting_card_puts_on_desk_with_card_icon_restores_and_changed_removes() {
        use crate::assistant::telegram::cards_desk::{
            CardsDesk, CardsDeskDeps, DeskTiming, MemoryDeskStore,
        };
        let mut r = rig(vec!["5"], Detail::Full);
        let desk = CardsDesk::new(CardsDeskDeps {
            queue: r.relay.queue.clone(),
            codes: r.codes.clone(),
            store: Arc::new(MemoryDeskStore::default()),
            enabled: Arc::new(|| true),
            clock: Arc::new(SystemClock),
            restore: None,
            timing: DeskTiming { debounce_ms: 0, max_wait_ms: 0, remove_delay_ms: 0, min_gap_ms: 0 },
            scrubber: None,
        });
        r.relay.desk = Some(desk.clone());
        let mut urgent = decision("u-desk");
        urgent["kind"] = json!("urgent");
        urgent["createdAt"] = json!(1000);
        r.relay.send(&[urgent.clone()], None);
        r.relay.queue.when_idle().await;
        let waiting = desk.waiting("5");
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].key, mcard_desk_key("u-desk"));
        assert_eq!(waiting[0].icon, card_icon("urgent"));

        // changed() removes the card from the desk.
        let mut done = urgent.clone();
        done["status"] = json!("dismissed");
        r.relay.changed(&done);
        r.relay.queue.when_idle().await;
        assert!(desk.waiting("5").is_empty());

        // restore_desk puts open cards with existing refs back on the desk.
        r.relay.open_cards = Some(Arc::new(move || vec![urgent.clone()]));
        r.relay.restore_desk("5");
        assert!(desk.has("5", &mcard_desk_key("u-desk")));
    }

    #[tokio::test]
    async fn rules_change_card_mints_approve_and_revert_buttons_with_hash_and_scope() {
        let r = rig(vec!["5"], Detail::Full);
        let mgr_card = json!({
            "id": "rc1",
            "kind": "rules_change",
            "projectName": "ppm",
            "title": "The manager changed its rules",
            "body": "Proposed a change",
            "payload": {
                "rulesHash": "abcd1234",
                "rulesComplete": true,
                "changes": [{"op": "add", "line": "- Never force push"}]
            },
            "status": "open",
            "okOffered": false,
            "answer": null
        });
        let layer_card = json!({
            "id": "rc2",
            "kind": "rules_change",
            "projectName": null,
            "title": "Org layer changed",
            "body": "Proposed",
            "payload": {
                "rulesHash": "ef567890",
                "rulesComplete": true,
                "rulesScope": {"kind": "department", "id": "eng"},
                "changes": [{"op": "add", "line": "- Keep tests green"}]
            },
            "status": "open",
            "okOffered": false,
            "answer": null
        });
        r.relay.send(&[mgr_card, layer_card], None);
        r.relay.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 2);

        let row0 = sent[0]["reply_markup"]["inline_keyboard"][0].as_array().unwrap();
        // Approve, Revert, then "⏰ Later" (a held rules change can be snoozed like any card that waits).
        assert_eq!(row0.len(), 3);
        assert_eq!(row0[0]["text"], "Approve change");
        assert_eq!(row0[1]["text"], "Revert");
        assert_eq!(row0[2]["text"], super::super::card_snooze_buttons::LATER);
        let app_code = row0[0]["callback_data"].as_str().unwrap();
        let rev_code = row0[1]["callback_data"].as_str().unwrap();
        assert!(matches!(
            r.codes.peek(Some(app_code), "5"),
            super::super::buttons::Take::Ok { action: Action::Card(p), .. }
                if p.op == "approve" && p.rules_hash.as_deref() == Some("abcd1234") && p.project_name.as_deref() == Some("ppm") && p.rules_scope.is_none()
        ));
        assert!(matches!(
            r.codes.peek(Some(rev_code), "5"),
            super::super::buttons::Take::Ok { action: Action::Card(p), .. }
                if p.op == "revert" && p.rules_hash.as_deref() == Some("abcd1234") && p.project_name.as_deref() == Some("ppm")
        ));

        let row1 = sent[1]["reply_markup"]["inline_keyboard"][0].as_array().unwrap();
        let layer_code = row1[0]["callback_data"].as_str().unwrap();
        assert!(matches!(
            r.codes.peek(Some(layer_code), "5"),
            super::super::buttons::Take::Ok { action: Action::Card(p), .. }
                if p.op == "approve" && p.rules_hash.as_deref() == Some("ef567890") && p.rules_scope == Some(("department".into(), "eng".into()))
        ));
    }

    /// A change an AI proposed to a manager's rules is named `b:` + a SHA-256. Its card goes to Telegram through the fake
    /// Bot API with Approve and Revert, and pressing them decides it through the same path the bridge runs for a
    /// callback (`CardReplies::press` over `LiveActions`) — no "hash is required", and the rules card closes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn approve_and_revert_on_telegram_decide_a_proposed_manager_rules_change() {
        use crate::assistant::managers::rules_decision_tests::{card_status, open, proposed_hash, rig as rules_rig, stored, IN_FORCE, PROPOSED};
        for (button, op, accepted) in [("Approve change", "approve", PROPOSED), ("Revert", "revert", IN_FORCE)] {
            let held = rules_rig("pending");
            let hash = proposed_hash(&held.key);
            let db = open(&held.server);
            db.execute("UPDATE manager_chats SET rules_pending_hash=? WHERE project_key=?", params![hash, held.key]).unwrap();
            let changes = json!([{"op": "add", "line": "- Open a child chat for every fix"}]).to_string();
            db.execute(
                "UPDATE assistant_cards SET payload_json=json_set(payload_json,'$.rulesHash',?1,'$.changes',json(?2))",
                params![hash, changes],
            )
            .unwrap();
            let card = crate::assistant::card_store::list_with_id_prefix(&db, "c0ffee00", 1).unwrap().remove(0);

            let r = rig(vec!["5"], Detail::Full);
            r.relay.send(&[card], None);
            r.relay.queue.when_idle().await;
            let sent = r.fake.sent("sendMessage");
            assert_eq!(sent.len(), 1);
            let code = sent[0]["reply_markup"]["inline_keyboard"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_array)
                .flatten()
                .find(|b| b["text"] == button)
                .unwrap_or_else(|| panic!("no {button} button in {}", sent[0]["reply_markup"]))["callback_data"]
                .as_str()
                .unwrap()
                .to_owned();
            let press = match r.codes.peek(Some(&code), "5") {
                super::super::buttons::Take::Ok { action: Action::Card(p), .. } => p,
                _ => panic!("{button}: the code names no card press"),
            };
            assert_eq!((press.op.as_str(), press.rules_hash.as_deref()), (op, Some(hash.as_str())));

            let replies = super::super::card_replies::CardReplies::new(Box::new(LiveActions(held.server.clone())));
            let toast = replies.press("5", &press, &|| {}, &|_, _| String::new(), &|_| String::new(), &|_| {}).await;
            let want = if op == "approve" { "Change approved." } else { "Change reverted." };
            assert_eq!(toast, want, "{button}");
            assert_eq!(stored(&held), (Some(accepted.into()), None, None), "{button}");
            assert_eq!(card_status(&held), "answered", "{button}");
        }
    }

    /// The card glossary's and child rules' held edits: Approve and Revert on Telegram go to the held file
    /// (`decide_layer` hands their scope to `held_file::decide`), with the org chart on as on the user's PPM.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn approve_and_revert_on_telegram_decide_a_held_glossary_or_child_rules_edit() {
        use crate::assistant::managers::rules_decision_tests::{card_status, held_rig, held_state, open, HELD_APPROVED, HELD_EDITED, HELD_KINDS};
        for kind in &HELD_KINDS {
            for (button, op) in [("Approve change", "approve"), ("Revert", "revert")] {
                let what = format!("{} {button}", kind.held.scope);
                let (held, hash) = held_rig(kind, true);
                let card = crate::assistant::card_store::list_with_id_prefix(&open(&held.server), "c0ffee00", 1).unwrap().remove(0);
                let r = rig(vec!["5"], Detail::Full);
                r.relay.send(&[card], None);
                r.relay.queue.when_idle().await;
                let sent = r.fake.sent("sendMessage");
                let code = sent[0]["reply_markup"]["inline_keyboard"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_array)
                    .flatten()
                    .find(|b| b["text"] == button)
                    .unwrap_or_else(|| panic!("{what}: no button in {}", sent[0]["reply_markup"]))["callback_data"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let press = match r.codes.peek(Some(&code), "5") {
                    super::super::buttons::Take::Ok { action: Action::Card(p), .. } => p,
                    _ => panic!("{what}: the code names no card press"),
                };
                assert_eq!((press.op.as_str(), press.rules_hash.as_deref()), (op, Some(hash.as_str())), "{what}");
                assert_eq!(press.rules_scope.as_ref().map(|s| s.0.as_str()), Some(kind.held.scope), "{what}");
                let replies = super::super::card_replies::CardReplies::new(Box::new(LiveActions(held.server.clone())));
                let toast = replies.press("5", &press, &|| {}, &|_, _| String::new(), &|_| String::new(), &|_| {}).await;
                assert_eq!(toast, if op == "approve" { "Change approved." } else { "Change reverted." }, "{what}");
                let (approved, pending, file) = held_state(&held, kind);
                assert!(pending.is_null(), "{what}");
                assert_eq!(approved, if op == "approve" { HELD_EDITED } else { HELD_APPROVED }, "{what}");
                if op == "revert" {
                    assert_eq!(file, HELD_APPROVED, "{what}: the approved copy is back in the file");
                }
                assert_eq!(card_status(&held), "resolved", "{what}");
            }
        }
    }

    #[tokio::test]
    async fn card_relay_primes_path_links_once_per_batch_before_formatting() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.md");
        std::fs::write(&file, "hi").unwrap();
        let path = file.to_string_lossy().into_owned();
        let path_for_prime = path.clone();
        let primed_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count_ref = primed_count.clone();
        let mut r = rig(vec!["5", "6"], Detail::Full);
        r.relay.prime_paths = Some(Arc::new(move |_md| {
            let p = path_for_prime.clone();
            let c = count_ref.clone();
            Box::pin(async move {
                c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let href = super::super::path_links::file_browser_link("http://localhost:8303", &p);
                super::super::path_links::cache_set(p, Some(href), crate::notifications::now_ms());
            })
        }));
        let mut card = decision("c-path");
        card["body"] = json!(format!("Check `{path}` and {path}."));
        r.relay.send(&[card], None);
        r.relay.queue.when_idle().await;
        assert_eq!(primed_count.load(std::sync::atomic::Ordering::Relaxed), 1, "primed once across both chats");
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 2);
        let expected_href = super::super::path_links::file_browser_link("http://localhost:8303", &path);
        for msg in sent {
            let html = msg["text"].as_str().unwrap();
            assert!(html.contains(&format!("<a href=\"{expected_href}\">{path}</a>")), "{html}");
        }
    }

    #[tokio::test]
    async fn overdue_sends_loud_waiting_notice_without_recording_ref_or_desk() {
        use crate::assistant::telegram::cards_desk::{
            CardsDesk, CardsDeskDeps, DeskTiming, MemoryDeskStore,
        };
        let mut r = rig(vec!["5", "6"], Detail::Full);
        *r.silent.lock().unwrap() = true;
        r.relay.zone = Some(Arc::new(|| Some("UTC".into())));
        r.relay.chat_link = Some(Arc::new(|_| Some("https://ppm.example/chat/mgr-1".into())));
        let desk = CardsDesk::new(CardsDeskDeps {
            queue: r.relay.queue.clone(),
            codes: r.codes.clone(),
            store: Arc::new(MemoryDeskStore::default()),
            enabled: Arc::new(|| true),
            clock: Arc::new(SystemClock),
            restore: None,
            timing: DeskTiming { debounce_ms: 0, max_wait_ms: 0, remove_delay_ms: 0, min_gap_ms: 0 },
            scrubber: None,
        });
        r.relay.desk = Some(desk.clone());

        let card = json!({
            "id": "card-od1",
            "kind": "approval",
            "projectName": "ppm",
            "sessionId": "mgr-1",
            "title": "Run deploy script",
            "body": "",
            "payload": {"waitingSince": 3_900_000, "scheduledTurn": true},
            "status": "open",
            "createdAt": 1_000
        });
        r.relay.overdue(&card);
        r.relay.queue.when_idle().await;

        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 2, "every reachable chat gets the overdue notice");
        for msg in &sent {
            let text = msg["text"].as_str().unwrap();
            assert_eq!(
                text,
                "⏰ <b>Still waiting for you since 01:05</b>\nThe ppm manager chat (a scheduled run) has done nothing since: <b>Run deploy script</b>"
            );
            assert_ne!(msg["disable_notification"], true, "overdue always rings even while at PPM");
            assert_eq!(
                msg["reply_markup"]["inline_keyboard"][0][0]["url"],
                "https://ppm.example/chat/mgr-1"
            );
        }
        assert!(r.store.refs("card-od1").is_empty(), "overdue notice is not recorded as a card ref");
        assert!(desk.waiting("5").is_empty(), "overdue notice is not added to the desk");
    }

    #[tokio::test]
    async fn dropped_threaded_card_sends_pointer_only_when_followup_asked() {
        use crate::assistant::telegram::client::fake::refused;
        let mut r = rig(vec!["5"], Detail::Full);
        *r.silent.lock().unwrap() = true;
        let now = now_ms();
        r.relay.chat_link = Some(Arc::new(|_| Some("https://ppm.example/chat/mgr-1".into())));
        r.relay.answering = Some(Arc::new(move |_| {
            vec![AnsweredReply {
                origin: Origin::Telegram { chat_id: "5".into(), reply_to: Some(77), message_id: Some(88) },
                replied_at: now,
            }]
        }));
        let scrubber = crate::vault::scrubber::TurnSecretScrubber::default();
        scrubber.hold("mgr-1", &[("API key".into(), "top-secret-token-999".into())]);
        r.relay.scrubber = Some(scrubber);

        // Case 1: follow-up asked `threaded_in` before the card dropped -> send_pointer fires under reply_to (loud).
        r.fake.script("sendMessage", refused(400, "Bad Request: message is too long"));
        let mut card1 = decision("c-drop-asked");
        card1["sessionId"] = json!("mgr-1");
        card1["createdAt"] = json!(now + 10);
        card1["title"] = json!("Rotate top-secret-token-999 now");
        r.relay.send(&[card1], None);
        assert!(r.relay.threaded_in("c-drop-asked", "5"));
        r.relay.queue.when_idle().await;

        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 2, "failed card attempt + fallback card pointer");
        assert_eq!(sent[1]["reply_parameters"]["message_id"], 88);
        assert_ne!(sent[1]["disable_notification"], true, "loud reply thread stays loud on pointer");
        let ptr_text = sent[1]["text"].as_str().unwrap();
        assert!(ptr_text.contains("↩ The manager answered with a new card:"), "{ptr_text}");
        assert!(ptr_text.contains("[vault:API key]"), "vault value scrubbed in pointer: {ptr_text}");
        assert!(!ptr_text.contains("top-secret-token-999"));
        assert_eq!(sent[1]["reply_markup"]["inline_keyboard"][0][0]["url"], "https://ppm.example/chat/mgr-1");
        assert_eq!(r.store.failed.lock().unwrap().as_slice(), &["c-drop-asked: 400 Bad Request: message is too long"]);

        // Case 2: follow-up did NOT ask `threaded_in` yet -> no pointer sent; failure still recorded.
        r.fake.script("sendMessage", refused(400, "Bad Request: dropped before ask"));
        let mut card2 = decision("c-drop-unasked");
        card2["sessionId"] = json!("mgr-1");
        card2["createdAt"] = json!(now + 20);
        r.relay.send(&[card2], None);
        r.relay.queue.when_idle().await;

        assert_eq!(r.fake.sent("sendMessage").len(), 3, "no pointer enqueued when threaded_in was not asked");
        assert_eq!(
            r.store.failed.lock().unwrap().last().map(String::as_str),
            Some("c-drop-unasked: 400 Bad Request: dropped before ask")
        );
    }

    #[test]
    fn a_moved_card_keeps_its_old_message_as_a_follow_up_and_its_files_follow_it() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        open(&s)
            .unwrap()
            .execute("INSERT INTO assistant_cards(id,kind,title,status,created_at,updated_at) VALUES('c1','needs_decision','T','open',10,10)", [])
            .unwrap();
        let store = LiveStore(s.clone());
        store.add_ref("c1", "5", 70);
        store.record("c1", "5", 90, true);
        store.set_media_refs("c1", "5", &[71, 72], false);
        store.set_media_refs("c1", "5", &[73], false);
        assert_eq!(store.media_refs("c1", "5"), vec![71, 72, 73]);
        assert!(store.media_refs("c1", "6").is_empty());
        assert_eq!(store.refs("c1"), vec![("5".to_owned(), 70)], "files and follow-ups are never the card's copies");

        store.move_ref("c1", "5", 70, 120);
        assert_eq!(store.refs("c1"), vec![("5".to_owned(), 120)], "the new message is the card now");
        let raw = store.stored_refs("c1");
        assert!(raw.iter().any(|r| r["messageId"] == 70 && r["followUp"] == true && r["movedFrom"] == true), "{raw:?}");
        assert!(raw.iter().any(|r| r["messageId"] == 90 && r["followUp"] == true && r.get("movedFrom").is_none()), "the manager's answer stays");

        store.set_media_refs("c1", "5", &[121, 122, 123], true);
        assert_eq!(store.media_refs("c1", "5"), vec![121, 122, 123], "copies replace the old files");

        store.drop_ref("c1", "5", 70);
        assert!(!store.stored_refs("c1").iter().any(|r| r["messageId"] == 70));
    }

    #[test]
    fn cap_refs_caps_each_kind_on_its_own() {
        let mut refs = vec![];
        for i in 0..25 {
            refs.push(json!({"chatId": "5", "messageId": i}));
            refs.push(json!({"chatId": "5", "messageId": 100 + i, "followUp": true}));
            refs.push(json!({"chatId": "5", "messageId": 200 + i, "followUp": true, "movedFrom": true}));
        }
        for i in 0..70 {
            refs.push(json!({"chatId": "5", "messageId": 300 + i, "followUp": true, "media": true}));
        }
        let kept = cap_refs(refs);
        let count = |f: &dyn Fn(&Value) -> bool| kept.iter().filter(|r| f(r)).count();
        assert_eq!(count(&|r| r["followUp"] != true), MAX_REFS);
        assert_eq!(count(&|r| r["movedFrom"] == true), MAX_REFS);
        assert_eq!(count(&|r| r["media"] == true), MAX_MEDIA_REFS);
        assert_eq!(count(&|r| r["followUp"] == true && r.get("movedFrom").is_none() && r.get("media").is_none()), MAX_FOLLOWUP_REFS);
        assert_eq!(kept.iter().find(|r| r["media"] == true).unwrap()["messageId"], 310, "the oldest go first");
    }

    #[tokio::test]
    async fn a_moved_manager_cards_files_are_copied_under_it_then_the_old_ones_deleted() {
        #[derive(Default)]
        struct MediaStore {
            media: Mutex<Vec<i64>>,
            moved: Mutex<Vec<(i64, i64)>>,
        }
        impl RelayStore for MediaStore {
            fn add_ref(&self, _: &str, _: &str, _: i64) {}
            fn refs(&self, _: &str) -> Vec<(String, i64)> {
                vec![]
            }
            fn failed(&self, _: &str, _: &str) {}
            fn move_ref(&self, _: &str, _: &str, old_id: i64, new_id: i64) {
                self.moved.lock().unwrap().push((old_id, new_id));
            }
            fn set_media_refs(&self, _: &str, _: &str, ids: &[i64], replace: bool) {
                let mut m = self.media.lock().unwrap();
                if replace {
                    m.clear();
                }
                m.extend_from_slice(ids);
            }
            fn media_refs(&self, _: &str, _: &str) -> Vec<i64> {
                self.media.lock().unwrap().clone()
            }
        }
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(client(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let store = Arc::new(MediaStore::default());
        store.set_media_refs("c1", "5", &[42, 41], false);
        let (moved, _retired) = manager_card_move_hooks(store.clone(), None, queue.clone(), "c1", "5");
        moved(70, 120);
        queue.when_idle().await;
        assert_eq!(*store.moved.lock().unwrap(), vec![(70, 120)]);
        let copy = fake.sent("copyMessages");
        assert_eq!(copy.len(), 1);
        assert_eq!(copy[0]["message_ids"], json!([41, 42]), "copied in the order they show");
        assert_eq!(copy[0]["disable_notification"], true);
        let copies = store.media_refs("c1", "5");
        assert_eq!(copies.len(), 2);
        assert!(copies.iter().all(|id| *id > 100), "{copies:?}");
        let deleted: Vec<i64> = fake.sent("deleteMessage").iter().filter_map(|b| b["message_id"].as_i64()).collect();
        assert_eq!(deleted, vec![41, 42]);
    }

    #[test]
    fn live_store_failed_persists_outbound_error_sliced_to_300_utf16_units() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        {
            let db = open(&s).unwrap();
            db.execute(
                "INSERT INTO assistant_cards(id,kind,title,status,created_at,updated_at) VALUES('c-err','needs_decision','T','open',10,10)",
                [],
            )
            .unwrap();
        }
        let store = LiveStore(s.clone());
        let long_why = format!("400 Bad Request: {}", "a".repeat(350));
        store.failed("c-err", &long_why);

        let db = open(&s).unwrap();
        let (err, updated): (Option<String>, i64) = db
            .query_row("SELECT outbound_error, updated_at FROM assistant_cards WHERE id='c-err'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        let err = err.expect("outbound_error persisted");
        assert_eq!(err.encode_utf16().count(), 300);
        assert_eq!(err, long_why[..300]);
        assert!(updated > 10);
    }

    /// A clock the test moves.
    struct MovedClock(std::sync::atomic::AtomicI64);
    impl Clock for MovedClock {
        fn now(&self) -> i64 {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn set_timer(&self, _f: Box<dyn FnOnce() + Send>, _ms: i64) -> Cancel {
            Box::new(|| {})
        }
    }

    #[tokio::test]
    async fn the_end_line_places_the_answer_on_the_assistants_clock() {
        // 2026-12-01T13:33:12Z, answered on Telegram; the end line is written the same day, then two days on.
        const AT: i64 = 1_796_131_992_000;
        let mut r = rig(vec!["5"], Detail::Full);
        r.relay.zone = Some(Arc::new(|| Some("Asia/Saigon".into())));
        let clock = Arc::new(MovedClock(std::sync::atomic::AtomicI64::new(AT + 60_000)));
        r.relay.clock = clock.clone();
        let mut sent = decision("c9");
        sent["payload"] = json!({"options":[{"id":"a","label":"Red"},{"id":"b","label":"Blue"}]});
        r.relay.send(&[sent.clone()], None);
        r.relay.queue.when_idle().await;

        let mut pressed = sent;
        pressed["status"] = json!("answered");
        pressed["okOffered"] = json!(false);
        pressed["answer"] = json!({"by":"user","channel":"telegram","at":AT,"choice":{"id":"b","label":"Blue"}});
        r.relay.changed(&pressed);
        clock.0.store(AT + 2 * 86_400_000, std::sync::atomic::Ordering::SeqCst);
        r.relay.changed(&pressed);
        r.relay.queue.when_idle().await;
        let edits = r.fake.sent("editMessageText");
        assert_eq!(edits.len(), 2);
        assert!(edits[0]["text"].as_str().unwrap().ends_with("<i>on Telegram · 20:33</i>"), "{}", edits[0]["text"]);
        assert!(edits[1]["text"].as_str().unwrap().ends_with("<i>on Telegram · 1 Dec 20:33</i>"), "{}", edits[1]["text"]);
    }
}
