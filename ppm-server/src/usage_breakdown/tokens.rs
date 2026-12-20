//! Token counts and the relative weights that turn them into one comparable number.
//!
//! The weights are a relative estimate of what a token costs, not a price: a model's weight is how many Sonnet
//! tokens it counts as, and a token kind's weight is relative to a plain input token. Every answer states them.
use serde_json::{json, Value};

/// The four counts a Claude message reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    pub(crate) fn add(&mut self, o: &Tokens) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
    }

    pub(crate) fn all(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    pub(crate) fn to_json(self) -> Value {
        json!({"input": self.input, "output": self.output, "cache_read": self.cache_read, "cache_write": self.cache_write, "all": self.all()})
    }
}

/// Weight of one token kind, relative to an input token.
const OUTPUT: f64 = 5.0;
const CACHE_READ: f64 = 0.1;
const CACHE_WRITE: f64 = 1.25;

/// Opus counts as 5 Sonnet tokens and a Haiku token as a third of one (Opus : Sonnet : Haiku = 15 : 3 : 1).
const OPUS: f64 = 5.0;
const SONNET: f64 = 1.0;
const HAIKU: f64 = 1.0 / 3.0;
/// No price is known for Fable here: it is counted like Opus, and the answer says so.
const FABLE: f64 = 5.0;
/// A model this code does not know counts like Sonnet.
const OTHER: f64 = 1.0;

pub(crate) fn model_weight(model: &str) -> f64 {
    let m = model.to_ascii_lowercase();
    if m.contains("opus") {
        OPUS
    } else if m.contains("sonnet") {
        SONNET
    } else if m.contains("haiku") {
        HAIKU
    } else if m.contains("fable") {
        FABLE
    } else {
        OTHER
    }
}

/// The relative cost of `t` on `model`, in Sonnet-input-token equivalents.
pub(crate) fn weighted(model: &str, t: &Tokens) -> f64 {
    model_weight(model) * (t.input as f64 + t.output as f64 * OUTPUT + t.cache_read as f64 * CACHE_READ + t.cache_write as f64 * CACHE_WRITE)
}

/// The weights, for the answer.
pub(crate) fn describe() -> Value {
    json!({
        "unit": "Sonnet input-token equivalents (a relative estimate, not a price)",
        "model": {"opus": OPUS, "sonnet": SONNET, "haiku": HAIKU, "fable": format!("{FABLE} (assumed: counted like Opus)"), "unknown model": OTHER},
        "token_kind": {"input": 1.0, "output": OUTPUT, "cache_read": CACHE_READ, "cache_write": CACHE_WRITE},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_counts_by_its_family() {
        assert_eq!(model_weight("claude-opus-5-5"), 5.0);
        assert_eq!(model_weight("claude-sonnet-4-6"), 1.0);
        assert!((model_weight("claude-haiku-5-5") - 1.0 / 3.0).abs() < 1e-9);
        assert_eq!(model_weight("claude-fable-5-2"), 5.0);
        assert_eq!(model_weight("something-else"), 1.0);
    }

    #[test]
    fn cache_reads_weigh_a_tenth_and_writes_a_quarter_more_than_input() {
        let t = Tokens { input: 100, output: 10, cache_read: 1000, cache_write: 80 };
        // 100 + 10*5 + 1000*0.1 + 80*1.25 = 350
        assert!((weighted("claude-sonnet-5-5", &t) - 350.0).abs() < 1e-9);
        assert!((weighted("claude-opus-5-5", &t) - 1750.0).abs() < 1e-9);
        assert_eq!(t.all(), 1190);
    }
}
