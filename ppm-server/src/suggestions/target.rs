//! Which provider and model a suggestion one-shot runs on (TS `suggestion-target.ts`). The configured one first (Claude
//! Haiku 5.5 unless changed); when that provider cannot answer (no account, a usage limit, an outage) it is benched for a
//! while and the chat's own provider answers on its cheapest model; when neither can, there is no suggestion. Cursor and
//! Antigravity have no one-shot, so they only ever use the configured provider.
use super::pricing::{cheap_model_of, ModelOption};
use crate::assistant::telegram::ports::BoxFut;
use std::collections::HashMap;
use std::sync::Arc;

/// TS `OneShotInput`, the fields a suggestion sends.
#[derive(Clone, Debug)]
pub(crate) struct OneShotInput {
    pub prompt: String,
    pub system_prompt: String,
    pub model: String,
    pub effort: &'static str,
    pub no_thinking: bool,
    pub timeout_ms: u64,
}

/// TS `OneShotResult`, the fields a suggestion reads.
#[derive(Clone, Debug, Default)]
pub(crate) struct OneShotResult {
    pub text: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
}

/// TS `OneShotError`: a machine-readable code (`NO_ACCOUNT`, `RATE_LIMITED`, `PROVIDER_UNAVAILABLE`, `TIMEOUT`,
/// `PROVIDER_ERROR`…), the message, and the tokens a failed call had already spent when known.
#[derive(Clone, Debug)]
pub(crate) struct OneShotError {
    pub code: &'static str,
    pub message: String,
    pub usage: Option<(u64, u64)>,
}

impl OneShotError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        OneShotError { code, message: message.into(), usage: None }
    }
}

/// A provider as the suggestions see it (TS `SuggestionProvider`).
pub(crate) trait Provider: Send + Sync {
    fn id(&self) -> &str;
    /// Whether it has a one-shot (`completeOnce`) at all.
    fn has_one_shot(&self) -> bool;
    fn complete_once(&self, input: OneShotInput) -> BoxFut<Result<OneShotResult, OneShotError>>;
    fn list_models(&self) -> BoxFut<Result<Vec<ModelOption>, String>>;
}

/// How long a provider that could not answer is left out.
pub(crate) const BENCH_MS: i64 = 10 * 60_000;

#[derive(Clone)]
pub(crate) struct Target {
    pub provider: Arc<dyn Provider>,
    pub model: String,
}

#[derive(Default)]
pub(crate) struct Targets {
    benched_until: HashMap<String, i64>,
}

impl Targets {
    pub(crate) fn bench(&mut self, provider_id: &str, now: i64) {
        self.benched_until.insert(provider_id.to_owned(), now + BENCH_MS);
    }

    pub(crate) fn usable(&self, p: Option<&Arc<dyn Provider>>, now: i64) -> bool {
        let Some(p) = p.filter(|p| p.has_one_shot()) else { return false };
        self.benched_until.get(p.id()).is_none_or(|until| *until <= now)
    }
}

/// The targets to try, in order: the configured one, then the chat's own provider on its cheapest model. `usable` is
/// [`Targets::usable`] as it stood when the pick began.
pub(crate) async fn pick(
    lookup: &(dyn Fn(&str) -> Option<Arc<dyn Provider>> + Sync),
    usable: &(dyn Fn(Option<&Arc<dyn Provider>>) -> bool + Sync),
    provider: &str,
    model: &str,
    chat_provider_id: &str,
) -> Vec<Target> {
    let mut out = Vec::new();
    let primary = lookup(provider);
    if usable(primary.as_ref()) {
        out.push(Target { provider: primary.unwrap(), model: model.to_owned() });
    }
    if chat_provider_id != provider {
        let own = lookup(chat_provider_id);
        if usable(own.as_ref()) {
            let own = own.unwrap();
            if let Some(model) = own.list_models().await.ok().and_then(|m| cheap_model_of(&m)) {
                out.push(Target { provider: own, model });
            }
        }
    }
    out
}
