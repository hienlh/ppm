//! How full a Claude chat's context is: the `contextWindowPct` of its `done` event (TS `claude-agent-sdk.ts`).
//!
//! The figure is the last top-level API call's own input side (cache reads and writes included: a cached prefix
//! occupies the window like a fresh one) over the window of that call's model, capped at 100. Never `modelUsage`'s
//! token counts, which are summed over every call of the turn (ten tool calls on a 270k context would read 100%).
//! The window is the CLI's own when it told us (what its `/context` uses, which `CLAUDE_CODE_AUTO_COMPACT_WINDOW`
//! can set below the model's), else the one `modelUsage` reports for the model.

use serde_json::Value;

/// `messageContextTokens`: a call's input side, cache reads and writes included; zero is no figure.
pub(crate) fn context_tokens(usage: &Value) -> Option<f64> {
    let n = |k: &str| usage[k].as_f64().filter(|v| v.is_finite()).unwrap_or(0.0);
    let total = n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens");
    (total > 0.0).then_some(total)
}

/// `contextWindowOf`: the window `modelUsage` reports for the model, else the largest one reported.
pub(crate) fn context_window(model_usage: &Value, model: Option<&str>) -> f64 {
    let entries: Vec<(&String, f64)> = model_usage
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(id, u)| u["contextWindow"].as_f64().filter(|w| *w > 0.0).map(|w| (id, w)))
        .collect();
    let mine = model.and_then(|m| entries.iter().find(|(id, _)| id.as_str() == m).or_else(|| entries.iter().find(|(id, _)| id.starts_with(m))));
    mine.map(|(_, w)| *w).unwrap_or_else(|| entries.iter().fold(0.0, |max, (_, w)| f64::max(max, *w)))
}

/// One chat's measurements. Kept across turns, as TS keeps them across a session's turns: a context does not shrink
/// between turns, so the last measurement stays true until a new call replaces it.
#[derive(Default)]
pub(crate) struct ContextMeter {
    tokens: Option<f64>,
    model: Option<String>,
    /// The window the CLI itself measures against (`get_context_usage`'s `maxTokens`), whatever the model.
    cli_window: Option<f64>,
    /// The model the CLI was last asked about; `Some(None)` is an `init` that named none.
    asked: Option<Option<String>>,
}

impl ContextMeter {
    /// A top-level assistant frame. With partial messages on, one API call emits several frames carrying the same
    /// input side, so overwriting is right: it is the call being measured, not the frame.
    pub(crate) fn saw_call(&mut self, frame: &Value) {
        let Some(tokens) = context_tokens(&frame["message"]["usage"]) else { return };
        self.tokens = Some(tokens);
        if let Some(model) = frame["message"]["model"].as_str() {
            self.model = Some(model.to_owned());
        }
    }

    /// The last measured context, whole tokens (`lastContextTokens`).
    pub(crate) fn tokens(&self) -> Option<i64> {
        self.tokens.map(|t| t as i64)
    }

    /// The CLI's `init` names its model: true once per CLI and model, when its window should be asked for.
    pub(crate) fn should_ask(&mut self, model: Option<&str>) -> bool {
        if self.asked.as_ref().is_some_and(|m| m.as_deref() == model) {
            return false;
        }
        self.asked = Some(model.map(str::to_owned));
        true
    }

    /// The CLI's answer for `model`: kept unless a newer question replaced it; no answer means ask again next time.
    pub(crate) fn learned(&mut self, model: Option<&str>, max_tokens: Option<f64>) {
        match max_tokens {
            Some(w) if w > 0.0 => {
                if self.asked.as_ref().is_some_and(|m| m.as_deref() == model) {
                    self.cli_window = Some(w);
                }
            }
            Some(_) => {}
            None => self.asked = None,
        }
    }

    /// The `done` event's `contextWindowPct` for a turn whose `result` frame is given; None when it cannot be measured.
    pub(crate) fn pct(&self, result: &Value) -> Option<u64> {
        let tokens = self.tokens?;
        let usage = if result["modelUsage"].is_null() { &result["model_usage"] } else { &result["modelUsage"] };
        let window = self.cli_window.unwrap_or_else(|| context_window(usage, self.model.as_deref()));
        (window > 0.0).then(|| (tokens / window * 100.0).round().min(100.0) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(model: &str, input: u64, read: u64, write: u64) -> Value {
        json!({"type":"assistant","message":{"model":model,"usage":{"input_tokens":input,"cache_read_input_tokens":read,"cache_creation_input_tokens":write,"output_tokens":999}}})
    }

    #[test]
    fn the_figure_is_the_last_calls_input_side_with_cache_over_the_models_window() {
        let mut m = ContextMeter::default();
        m.saw_call(&call("claude-a", 10, 1_000, 0));
        m.saw_call(&call("claude-a", 5, 120_000, 5_000));
        // modelUsage sums every call of the turn: ten calls on this context would read far over 100%.
        let result = json!({"modelUsage":{"claude-a":{"inputTokens":9_000_000,"cacheReadInputTokens":9_000_000,"contextWindow":200_000}}});
        assert_eq!(m.pct(&result), Some(63)); // (5 + 120000 + 5000) / 200000 = 62.5025%
    }

    #[test]
    fn the_cli_window_wins_over_the_models_and_a_full_context_is_capped() {
        let mut m = ContextMeter::default();
        m.saw_call(&call("claude-a", 0, 150_000, 0));
        let result = json!({"modelUsage":{"claude-a":{"contextWindow":1_000_000}}});
        assert_eq!(m.pct(&result), Some(15));
        assert!(m.should_ask(Some("claude-a")));
        m.learned(Some("claude-a"), Some(100_000.0)); // CLAUDE_CODE_AUTO_COMPACT_WINDOW below the model's
        assert_eq!(m.pct(&result), Some(100));
    }

    #[test]
    fn the_window_falls_back_to_the_largest_reported_and_snake_case_usage() {
        let mut m = ContextMeter::default();
        m.saw_call(&call("claude-unlisted", 50_000, 0, 0));
        let result = json!({"model_usage":{"x":{"contextWindow":100_000},"y":{"contextWindow":200_000}}});
        assert_eq!(m.pct(&result), Some(25));
    }

    #[test]
    fn nothing_to_measure_means_no_figure() {
        let mut m = ContextMeter::default();
        let result = json!({"modelUsage":{"claude-a":{"contextWindow":200_000}}});
        assert_eq!(m.pct(&result), None); // no call seen
        m.saw_call(&json!({"message":{"usage":{"output_tokens":7}}})); // a frame with no input side is no measurement
        assert_eq!(m.pct(&result), None);
        m.saw_call(&call("claude-a", 1_000, 0, 0));
        assert_eq!(m.pct(&json!({})), None); // no window anywhere
    }

    #[test]
    fn the_measurement_survives_into_the_next_turn() {
        let mut m = ContextMeter::default();
        m.saw_call(&call("claude-a", 40_000, 0, 0));
        let result = json!({"modelUsage":{"claude-a":{"contextWindow":200_000}}});
        assert_eq!(m.pct(&result), Some(20));
        assert_eq!(m.pct(&result), Some(20)); // a turn that errors before its first call still reports it
    }

    #[test]
    fn the_cli_is_asked_once_per_model_and_again_after_no_answer() {
        let mut m = ContextMeter::default();
        assert!(m.should_ask(Some("a")));
        assert!(!m.should_ask(Some("a")));
        assert!(m.should_ask(Some("b")));
        m.learned(Some("a"), Some(1.0)); // a late answer for a model no longer asked about is dropped
        assert_eq!(m.cli_window, None);
        m.learned(Some("b"), None);
        assert!(m.should_ask(Some("b")));
    }
}
