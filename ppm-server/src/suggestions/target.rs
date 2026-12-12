//! Which provider and model a suggestion one-shot runs on (TS `suggestion-target.ts`). The configured one first (Claude
//! Haiku 5.5 unless changed); when that provider cannot answer (no account, a usage limit, an outage) it is benched for a
//! while and the chat's own provider answers on its cheapest model; when neither can, there is no suggestion. Only
//! Claude and Codex have a one-shot here, so Cursor and Antigravity chats only ever use the configured provider.
use super::pricing::cheap_model_of;
use super::OneShot;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// How long a provider that could not answer is left out.
pub const BENCH_MS: i64 = 10 * 60_000;

#[derive(Clone)]
pub struct Target {
    pub provider: Arc<dyn OneShot>,
    pub model: String,
}

pub struct Targets {
    benched_until: Mutex<HashMap<String, i64>>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Targets {
    pub fn new(now: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self { benched_until: Mutex::default(), now }
    }

    pub fn bench(&self, provider_id: &str) {
        self.benched_until.lock().unwrap().insert(provider_id.to_owned(), (self.now)() + BENCH_MS);
    }

    fn usable(&self, provider_id: &str) -> bool {
        self.benched_until.lock().unwrap().get(provider_id).is_none_or(|until| *until <= (self.now)())
    }

    /// The targets to try, in order: the configured one, then the chat's own provider on its cheapest model.
    pub async fn pick(&self, lookup: &(dyn Fn(&str) -> Option<Arc<dyn OneShot>> + Send + Sync), provider: &str, model: &str, chat_provider: &str) -> Vec<Target> {
        let mut out = Vec::new();
        if let Some(primary) = lookup(provider).filter(|_| self.usable(provider)) {
            out.push(Target { provider: primary, model: model.to_owned() });
        }
        if chat_provider != provider {
            if let Some(own) = lookup(chat_provider).filter(|_| self.usable(chat_provider)) {
                if let Some(model) = cheap_model_of(&own.list_models().await) {
                    out.push(Target { provider: own, model });
                }
            }
        }
        out
    }
}
