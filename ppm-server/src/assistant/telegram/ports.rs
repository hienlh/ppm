//! What the Telegram bridge needs from the rest of the server, as injected ports. The chat engine owns the lifecycle
//! bus, the control entry points and the card transitions; the bridge only consumes them through this file, so a test
//! injects a fake and the engine integrates at its own sites (turn completion, session migration, approval raised and
//! resolved). There is no second bus and no parallel card transition here.
//!
//! Events the bridge consumes (TS `ChatLifecycleEvents`, the subset the Telegram side reads), with the fields it reads:
//! - `UserMessage`  { session_id, text, origin, image_count, project_name, provider_id }  a message entered the chat
//! - `Stream`       { session_id, event }   every event the chat sends a browser, in order (text deltas, tool calls)
//! - `TurnEnded`    { session_id, outcome, final_text, error, cancelled_by, turn_still_running, origin, project_name, provider_id }
//! - `Migrated`     { old_session_id, new_session_id }   the provider renamed the session (Codex, on its first turn)
//! - `ApprovalShown`/`ApprovalResolved`   a card appeared / left; `session_id`, `request_id`, `card` (as the browser sees it)
//! Entry points: `send_user_message` (origin `telegram`, attributed to the Assistant project), `cancel_turn`, `is_running`.
use serde_json::Value;
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, RwLock},
};
use tokio::sync::broadcast;

pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Where a message went in the chat (`inserted` into a running turn, `queued` behind it, or `started` a new one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Inserted,
    Queued,
    Started,
}

pub struct SendRequest {
    pub session_id: String,
    pub text: String,
    /// Always `telegram` from this bridge; a schedule or a watch uses its own.
    pub origin: &'static str,
    pub provider_id: String,
    pub images: Vec<Image>,
    /// Quoted historical message or card attached as a `<ppm-reply-v1>` block.
    pub reply_to: Option<crate::assistant::provenance::DecodedReply>,
    /// Files the bridge saved that this message names: the session it reaches may read them unasked
    /// (`sent_file_grants.rs`), granted just before the send and taken back if it fails.
    pub files: Vec<std::path::PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub data: String,
    pub media_type: String,
}

pub trait ChatControl: Send + Sync {
    fn send_user_message(&self, request: SendRequest) -> BoxFut<Result<Delivery, String>>;
    /// Stop the running turn on behalf of `by` (`telegram`); false when none ran.
    fn cancel_turn(&self, session_id: &str, by: &'static str) -> BoxFut<bool>;
    fn is_running(&self, session_id: &str) -> bool;
    /// Who started the session's running turn (`telegram`, `ws`, `watch`, `schedule`, `session`…), when one runs.
    fn turn_origin(&self, _session_id: &str) -> Option<String> {
        None
    }
    /// What the chat is doing now; `None` when the session is not live or the engine cannot say.
    fn live_state(&self, _session_id: &str) -> Option<Live> {
        None
    }
    /// Starts a turn PPM chose to start on its own (origin `watch`): a fixed opener, the news in `watch_events` and
    /// `wake_news`. Answers the session's id now (a provider may have renamed it), or `Busy` when a turn or a card is
    /// in the way: its end brings the queue back.
    fn send_wake(&self, _request: WakeSend) -> BoxFut<Result<String, WakeError>> {
        Box::pin(async { Err(WakeError::Other("PPM's chat service is not running".into())) })
    }
    /// The user's own words forwarded from a card into a manager chat (TS `deliverUserWords`): the engine checks the
    /// target, builds the message with `forward_blocks::encode_forwarded` after neutralising the text, and submits it with
    /// origin `session`, priority `next` and the given client id.
    fn deliver_user_words(&self, _words: DeliverWords) -> BoxFut<Result<Delivered, String>> {
        Box::pin(async { Err("PPM's chat service is not running".into()) })
    }
    /// An answer to an approval or question a chat waits on, for a card that mirrors it:
    /// `Some("answered")` once the provider actually received it, `Some("stale")` when nothing waits
    /// on that request any more, `Some("failed")` when delivery failed (broken write, actor exit, or
    /// session deleted mid-handoff), or `None` when this process has no chats.
    fn answer_approval(&self, _session_id: &str, _request_id: &str, _answer: &Value, _by: &'static str) -> BoxFut<Option<String>> {
        Box::pin(async { None })
    }
    /// The user wrote to this chat: its pair counts and send guards start again.
    fn user_wrote(&self, _session_id: &str) {}
    /// Where the user's words or answer came from (`deviceOfActor`: a PPM tab's `clientId`, or a Telegram chat), so a
    /// manager's `open_for_user` opens on that device; an actor naming neither leaves no device standing in.
    fn note_device(&self, _session_id: &str, _actor: &Value) {}
    /// Records an event PPM itself caused in a session's trace (TS `traceServerEvent`).
    fn server_trace(&self, _session_id: &str, _provider_id: &str, _kind: &str, _payload: &Value) {}
}

/// What `deliver_user_words` sends.
#[derive(Clone, Debug)]
pub struct DeliverWords {
    pub target_session_id: String,
    pub provider_id: String,
    pub project_name: String,
    pub project_path: String,
    /// What the user typed, exactly; may be empty when `images` carries the reply.
    pub text: String,
    pub images: Vec<super::super::card_images::WrittenImage>,
    /// Spoken: `{path, durationSec}`; `text` is its transcript.
    pub voice: Option<Value>,
    /// Files the user sent from Telegram with the words, each already saved by the bridge in PPM's uploads folder
    /// (`documents.rs`): named in the composer's file marker, with a note that their contents are data, before the
    /// words. Refused unless every path is one the bridge saved.
    pub files: Vec<super::documents::SentFile>,
    pub user_words: super::super::forward_blocks::UserWords,
    pub card_context: Option<super::super::forward_blocks::CardContext>,
    pub task_refs: Vec<super::super::forward_blocks::TaskReference>,
    pub supersede: bool,
    /// Chosen by the caller so it can follow the turn the words open: `card-<uuid>`.
    pub client_message_id: String,
}

/// How the words went in: `inserted` into the running turn, `queued` behind it, or a turn `started` with them.
#[derive(Clone, Debug)]
pub struct Delivered {
    pub session_id: String,
    pub delivered: String,
    pub client_message_id: String,
}

/// The part of a session's live state the wake queue reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Live {
    pub running: bool,
    /// An approval card is up.
    pub card: bool,
    pub provider_id: Option<String>,
    /// The id of the latest turn the session opened, kept past its end; `None` when unknown.
    pub turn_id: Option<String>,
}

pub struct WakeSend {
    pub session_id: String,
    pub opener: &'static str,
    pub provider_id: String,
    pub watch_events: Vec<Value>,
    pub wake_news: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WakeError {
    Busy,
    Other(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Done,
    Stopped,
    Failed,
}

/// What woke a chat (`Lifecycle::Woken`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WokenKind {
    Memory,
    Background,
}

#[derive(Clone, Debug)]
pub enum Lifecycle {
    UserMessage { session_id: String, project_name: String, text: String, origin: String, trace_origin: Option<String>, image_count: usize },
    Stream { session_id: String, event: Value },
    TurnEnded {
        session_id: String,
        outcome: Outcome,
        final_text: Option<String>,
        error: Option<String>,
        cancelled_by: Option<String>,
        turn_still_running: bool,
        /// Who started the turn, as `UserMessage.origin` says; `None` for a turn that began without a message of its own.
        origin: Option<String>,
        /// How an error ended the turn (`TurnStop`: `message`, `subtype`, `at`), when it did.
        stop: Option<Value>,
    },
    Migrated { old_session_id: String, new_session_id: String },
    /// The chat was handed news it should answer with a turn, with nobody at it: the memory guard's wake reached it
    /// (`Memory`), or a background task it started ended (`Background`; the task's notification goes to the CLI, which
    /// opens a turn for it). `detail` says which, in a few words. `queued`: the news waits behind a running turn, so that
    /// turn's end does not answer it. `sent_at`: when the message was handed to the chat; a turn that ended after it,
    /// before this event, was the one it queued behind.
    Woken {
        session_id: String,
        kind: WokenKind,
        detail: String,
        queued: bool,
        sent_at: Option<i64>,
        project_name: String,
        provider_id: String,
    },
    ApprovalShown { session_id: String, request_id: String, card: Value },
    /// A card waits behind another of its chat (a provider card, or a session tool's card held in its broker).
    ApprovalQueued { session_id: String, card: Value },
    /// A `db_execute` or vault card reached the front: answered with a password typed into PPM, so listeners only hear
    /// that the chat waits (`ppm_only_card_shown`); never an `ApprovalShown`. Also a deferred card (`review_in_ppm`: a
    /// script schedule, read whole and allowed only in PPM; the chat does not wait on it), whose `title` is the server's
    /// own headline, never the request itself.
    PpmOnlyCardShown { session_id: String, request_id: String, kind: &'static str, title: Option<String> },
    /// The chat called a tool of these MCP servers and was refused for want of a sign-in (`mcp_sign_in_needed`, ppm/259):
    /// the server reported `needs-auth`, or the call came back unauthorized and the CLI confirmed it. A server that is only
    /// configured, and never called, is not told: it is the chat's sign-in bar's to show. Told once per server per chat
    /// while PPM runs.
    McpSignInNeeded { session_id: String, servers: Vec<String> },
    /// `by`: who answered (`telegram`, `assistant`, `ws`…); `answers`: a question card's answers, in question order.
    ApprovalResolved { session_id: String, request_id: String, approved: bool, reason: String, by: Option<String>, answers: Option<Value> },
}

#[derive(Clone)]
pub struct Ports {
    pub control: Arc<dyn ChatControl>,
    pub lifecycle: broadcast::Sender<Lifecycle>,
}

static PORTS: RwLock<Option<Ports>> = RwLock::new(None);

/// The chat engine installs its ports once at startup (and a test installs its fake). Until then the bridge answers
/// "PPM's chat service is not running", as TS does when `chatControl()` is unset.
pub fn install(ports: Ports) {
    *PORTS.write().unwrap() = Some(ports);
}

pub fn get() -> Option<Ports> {
    PORTS.read().unwrap().clone()
}
