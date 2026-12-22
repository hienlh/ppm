//! List prices for charging a suggestion against the daily cap when the provider does not report what a call cost
//! (Codex reports tokens only), TS `suggestion-pricing.ts`. Claude's one-shot reports `costUsd` and is charged that
//! instead. An unknown model is priced high on purpose: overcounting stops suggestions early, undercounting would let
//! them spend past the cap.
use regex::Regex;
use std::sync::LazyLock;

/// US dollars per million tokens: (input, output).
fn price(model: &str) -> (f64, f64) {
    match model {
        "claude-haiku-5-5" => (0.1, 0.5),
        "claude-haiku-4-5" => (1.0, 5.0),
        "claude-sonnet-5-6" | "claude-sonnet-5-5" | "claude-sonnet-5" => (2.0, 10.0),
        "claude-opus-5-6" | "claude-opus-5-5" => (4.0, 20.0),
        "claude-opus-5" => (5.0, 25.0),
        _ => (2.5, 15.0),
    }
}

pub(crate) fn estimate_usd(model: &str, input_tokens: f64, output_tokens: f64) -> f64 {
    let (inp, out) = price(model);
    (input_tokens.max(0.0) * inp + output_tokens.max(0.0) * out) / 1_000_000.0
}

/// A model of a provider's list: its id and whether the provider marks it its default.
#[derive(Clone, Debug)]
pub(crate) struct ModelOption {
    pub value: String,
    pub is_default: bool,
}

/// The cheapest-looking model of a provider's list, for the fallback when no Claude account can answer: names that say
/// "nano", then "mini", then "lite/flash/small/spark/haiku", else the provider's own default. `None` when the list is
/// empty.
pub(crate) fn cheap_model_of(models: &[ModelOption]) -> Option<String> {
    static RULES: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [Regex::new("(?i)nano").unwrap(), Regex::new("(?i)mini").unwrap(), Regex::new("(?i)lite|flash|small|spark|haiku").unwrap()]
    });
    let first = models.first()?;
    for re in RULES.iter() {
        if let Some(hit) = models.iter().find(|m| re.is_match(&m.value)) {
            return Some(hit.value.clone());
        }
    }
    Some(models.iter().find(|m| m.is_default).unwrap_or(first).value.clone())
}
