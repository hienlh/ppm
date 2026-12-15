//! The one-shot call learning makes, in the shape its reviewer was written against, run on the suggestions' own Claude
//! one-shot (`suggestions::runtime::claude_one_shot`). That one always asks with effort low and no thinking, which is
//! what a review asks for, so the request's `effort` and `no_thinking` are carried for the tests and not sent again.

use crate::assistant::telegram::ports::BoxFut;
use crate::suggestions::{OneShot, OneShotRequest};
use crate::Server;
use std::sync::Arc;

/// What a review sends.
#[derive(Clone, Debug)]
pub(crate) struct OneShotInput {
    pub prompt: String,
    pub system_prompt: String,
    pub model: String,
    pub effort: &'static str,
    pub no_thinking: bool,
    pub timeout_ms: u64,
}

pub(crate) use crate::suggestions::OneShotResult;

/// A machine-readable code (`NO_ACCOUNT`, `RATE_LIMITED`, `PROVIDER_UNAVAILABLE`, `PROVIDER_ERROR`…), the message,
/// and the tokens a failed call had already spent when known.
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

/// A model a provider offers.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ModelOption {
    pub value: String,
    pub is_default: bool,
}

/// A provider that answers one prompt with no chat.
pub(crate) trait Provider: Send + Sync {
    fn id(&self) -> &str;
    /// Whether it has a one-shot at all.
    fn has_one_shot(&self) -> bool;
    fn complete_once(&self, input: OneShotInput) -> BoxFut<Result<OneShotResult, OneShotError>>;
    fn list_models(&self) -> BoxFut<Result<Vec<ModelOption>, String>>;
}

/// List-price estimate of a call, for a provider that does not say what it cost.
pub(crate) fn estimate_usd(model: &str, input_tokens: f64, output_tokens: f64) -> f64 {
    crate::suggestions::pricing::estimate_usd(model, input_tokens.max(0.0) as u64, output_tokens.max(0.0) as u64)
}

/// Claude's one-shot on the router's next account, the outcome recorded against that account.
pub(crate) fn claude_one_shot(s: Server) -> Arc<dyn Provider> {
    Arc::new(Claude(crate::suggestions::runtime::claude_one_shot(&s)))
}

struct Claude(Arc<dyn OneShot>);

impl Provider for Claude {
    fn id(&self) -> &str {
        "claude"
    }
    fn has_one_shot(&self) -> bool {
        true
    }
    fn complete_once(&self, input: OneShotInput) -> BoxFut<Result<OneShotResult, OneShotError>> {
        let request = OneShotRequest { prompt: input.prompt, system: input.system_prompt, model: input.model, timeout_ms: input.timeout_ms };
        let call = self.0.complete(request);
        Box::pin(async move { call.await.map_err(|e| OneShotError::new(e.code.as_str(), e.message)) })
    }
    fn list_models(&self) -> BoxFut<Result<Vec<ModelOption>, String>> {
        Box::pin(async {
            Ok(crate::chat::prepare::CLAUDE_MODELS.iter().map(|m| ModelOption { value: (*m).to_owned(), is_default: false }).collect())
        })
    }
}
