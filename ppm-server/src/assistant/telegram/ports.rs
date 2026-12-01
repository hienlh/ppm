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
}

/// The part of a session's live state the wake queue reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Live {
    pub running: bool,
    /// An approval card is up.
    pub card: bool,
    pub provider_id: Option<String>,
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

#[derive(Clone, Debug)]
pub enum Lifecycle {
    UserMessage { session_id: String, text: String, origin: String, image_count: usize, project_name: String, provider_id: String },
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
        project_name: String,
        provider_id: String,
    },
    Migrated { old_session_id: String, new_session_id: String },
    ApprovalShown { session_id: String, request_id: String, card: Value },
    ApprovalResolved { session_id: String, request_id: String, approved: bool, reason: String },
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
