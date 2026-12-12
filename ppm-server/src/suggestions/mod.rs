//! Next-message suggestions (TS `src/services/next-message-suggestions/`, ppm/195): after a turn the person typed, PPM
//! offers the message it expects them to send next, to the chat's browsers and as a button on the PPM Assistant's
//! Telegram. One file per reference file; `runtime.rs` wires the service to the running server.
pub mod budget;
pub mod context_buffer;
pub mod filter;
pub mod gate;
pub mod pricing;
pub mod prompt;
pub mod runtime;
pub mod service;
pub mod settings;
pub mod target;
#[cfg(test)]
mod service_tests;

use crate::assistant::telegram::ports::BoxFut;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

pub use runtime::{routes, start};
pub use service::{News, Service, Shown};

/// What the service reads of a live chat (TS `liveState` with `hasBackgroundWork` and `entry.liveMode`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveFacts {
    pub running: bool,
    /// An approval card is up.
    pub card: bool,
    /// Cards waiting behind the one on screen.
    pub queued_cards: usize,
    /// The latest turn the chat opened, kept past its end.
    pub turn_id: Option<String>,
    pub provider_id: String,
    /// A background task, a follow-up of one, or a background shell still runs.
    pub background_work: bool,
    /// The permission mode the chat's turns run in, when known.
    pub live_mode: Option<String>,
}

#[derive(Clone, Debug)]
pub struct OneShotRequest {
    pub prompt: String,
    pub system: String,
    pub model: String,
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct OneShotResult {
    pub text: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// What the call cost, when the provider says (Claude); otherwise its tokens are priced.
    pub cost_usd: Option<f64>,
}

/// TS `OneShotError`'s codes, as far as the suggestions act on them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    NoAccount,
    RateLimited,
    ProviderUnavailable,
    Aborted,
    Other,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::NoAccount => "NO_ACCOUNT",
            ErrorCode::RateLimited => "RATE_LIMITED",
            ErrorCode::ProviderUnavailable => "PROVIDER_UNAVAILABLE",
            ErrorCode::Aborted => "ABORTED",
            ErrorCode::Other => "PROVIDER_ERROR",
        }
    }
}

#[derive(Clone, Debug)]
pub struct OneShotError {
    pub code: ErrorCode,
    pub message: String,
}

/// A provider that can answer one prompt with no chat (TS `completeOnce`).
pub trait OneShot: Send + Sync {
    fn id(&self) -> &str;
    fn complete(&self, request: OneShotRequest) -> BoxFut<Result<OneShotResult, OneShotError>>;
    /// The provider's models as `{value, isDefault}` rows, for the fallback's cheapest pick.
    fn list_models(&self) -> BoxFut<Vec<Value>>;
}

/// What the service needs from the rest of the server (TS `SuggestionDeps`); a test injects a fake.
pub trait Port: Send + Sync {
    fn settings(&self) -> settings::Settings;
    fn live(&self, session_id: &str) -> Option<LiveFacts>;
    /// (plan mode, design session).
    fn session_facts(&self, session_id: &str) -> (bool, bool);
    fn publish(&self, session_id: &str, event: Value);
    fn scrub(&self, text: &str, session_id: &str) -> String;
    fn held_secret_in(&self, text: &str, session_id: &str) -> bool;
    /// Under PPM's block threshold for free memory: a one-shot starts a process, so none then.
    fn memory_short(&self) -> BoxFut<bool>;
    fn one_shot(&self, provider_id: &str) -> Option<Arc<dyn OneShot>>;
}

/// A service on a port that knows no chat and keeps everything in memory, for tests of what reaches it.
#[cfg(test)]
pub(crate) fn test_service() -> Arc<Service> {
    struct Quiet;
    impl Port for Quiet {
        fn settings(&self) -> settings::Settings {
            settings::Settings::default()
        }
        fn live(&self, _: &str) -> Option<LiveFacts> {
            None
        }
        fn session_facts(&self, _: &str) -> (bool, bool) {
            (false, false)
        }
        fn publish(&self, _: &str, _: Value) {}
        fn scrub(&self, text: &str, _: &str) -> String {
            text.to_owned()
        }
        fn held_secret_in(&self, _: &str, _: &str) -> bool {
            false
        }
        fn memory_short(&self) -> BoxFut<bool> {
            Box::pin(async { false })
        }
        fn one_shot(&self, _: &str) -> Option<Arc<dyn OneShot>> {
            None
        }
    }
    let now: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(|| jiff::Timestamp::now().as_millisecond());
    Service::new(Arc::new(Quiet), budget::Budget::new(Arc::new(budget::MemoryStore::default()), now.clone()), now, Arc::new(|| uuid::Uuid::new_v4().to_string()))
}

/// The server's handle on the running service: empty until `start` (and in tests that never start one).
#[derive(Clone, Default)]
pub struct Suggestions(Arc<OnceLock<Arc<Service>>>);

impl Suggestions {
    pub fn get(&self) -> Option<&Arc<Service>> {
        self.0.get()
    }

    pub fn set(&self, service: Arc<Service>) {
        let _ = self.0.set(service);
    }

    /// The suggestion a (re)connecting browser should show, only while the chat is idle (`suggestionForGreeting`).
    pub fn greeting(&self, session_id: &str, idle: bool) -> Value {
        let Some(s) = self.get().filter(|_| idle).and_then(|svc| svc.current(session_id)) else { return Value::Null };
        let mut out = json!({"id": s.id, "text": s.text});
        if let Some(turn_id) = s.turn_id {
            out["turnId"] = json!(turn_id);
        }
        out
    }

    /// A `suggestion_feedback` from a browser: `used` or `dismissed`, anything else ignored.
    pub fn feedback(&self, id: &str, action: &str) {
        if matches!(action, "used" | "dismissed") {
            if let Some(svc) = self.get() {
                svc.feedback(id, action);
            }
        }
    }

    /// Claude's own suggestion, as the CLI wrote it after its turn's `result`.
    pub fn native(&self, session_id: &str, text: &str) {
        if let Some(svc) = self.get() {
            svc.native_suggestion(session_id, text);
        }
    }
}
