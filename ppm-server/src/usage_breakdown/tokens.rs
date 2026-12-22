//! Token counts and the price table that turns them into one comparable number: an estimate of what the tokens cost at
//! Anthropic's list prices, in US dollars.
//!
//! There is one table, [`PRICES`], and every cost and the `weights` block of the answer come from it. It is the Claude API list
//! prices of the `claude-api` skill (cached 2026-11-03: `Current Models` and `shared/models.md`); a number marked `assumed` is one that
//! page does not state. A subscription is not billed per token, so the figure ranks use, it is not an invoice.
use serde_json::{json, Value};

/// The counts a Claude message reports. `cache_write` is every cache-creation token; `cache_write_1h` is the part of it written
/// with the one-hour lifetime (`usage.cache_creation.ephemeral_1h_input_tokens`), the rest being five-minute writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cache_write_1h: u64,
}

impl Tokens {
    pub(crate) fn add(&mut self, o: &Tokens) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
        self.cache_write_1h += o.cache_write_1h;
    }

    pub(crate) fn all(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    pub(crate) fn to_json(self) -> Value {
        json!({"input": self.input, "output": self.output, "cache_read": self.cache_read, "cache_write": self.cache_write,
               "cache_write_1h": self.cache_write_1h, "all": self.all()})
    }
}

/// One model's list price, in US dollars per million tokens.
pub(crate) struct Price {
    /// The model id this row prices; a longer id that starts with it is priced by it too.
    pub model: &'static str,
    /// The family a model of an unlisted version falls back to this row for.
    pub family: &'static str,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    /// A prompt above this many tokens (input + cache read + cache write of one message) is priced at the second pair, if any.
    pub long_prompt: Option<(u64, f64, f64)>,
    /// What the skill's price list does not say about this row.
    pub note: &'static str,
}

/// Cache writes cost this much more than input: five-minute writes 1.25x, one-hour writes 2x (the Fable 5.2 row: $10 and $16 on an
/// $8 input).
const WRITE_5M: f64 = 1.25;
const WRITE_1H: f64 = 2.0;

/// The current model of each family, as the claude-api skill lists them. The cache-read rate is a different fraction of input on each
/// row because the skill states a dollar figure per model, not a ratio: Opus 5.6 $0.20 (0.05x), Sonnet 5.6 $0.10 (0.05x) and Fable 5.2
/// $0.20 (0.025x, "cache reads $0.20/MTok - 0.025x" in `shared/models.md`); Haiku 5.5 states none.
pub(crate) const PRICES: [Price; 4] = [
    Price { model: "claude-opus-5-6", family: "opus", input: 4.0, output: 20.0, cache_read: 0.20, long_prompt: None, note: "" },
    Price { model: "claude-sonnet-5-6", family: "sonnet", input: 2.0, output: 10.0, cache_read: 0.10, long_prompt: None, note: "" },
    Price {
        model: "claude-haiku-5-5",
        family: "haiku",
        input: 0.10,
        output: 0.50,
        cache_read: 0.01,
        long_prompt: Some((100_000, 0.50, 2.50)),
        note: "cache read assumed (0.1x input; not listed); a prompt over 100K tokens is priced at $0.50 / $2.50",
    },
    Price { model: "claude-fable-5-2", family: "fable", input: 8.0, output: 40.0, cache_read: 0.20, long_prompt: None, note: "" },
];

/// The row that prices `model`: its own id, else the current model of its family, else none.
fn price_of(model: &str) -> Option<&'static Price> {
    let m = model.to_ascii_lowercase();
    PRICES.iter().find(|p| m.starts_with(p.model)).or_else(|| PRICES.iter().find(|p| m.contains(p.family)))
}

/// What one message cost, in US dollars at list price. A model no row covers costs nothing here and the answer says so.
pub(crate) fn message_cost(model: &str, t: &Tokens) -> f64 {
    let Some(p) = price_of(model) else { return 0.0 };
    let prompt = t.input + t.cache_read + t.cache_write;
    let (input, output) = match p.long_prompt {
        Some((over, input, output)) if prompt > over => (input, output),
        _ => (p.input, p.output),
    };
    // Cache reads keep their share of input in the long tier.
    let read = p.cache_read * (input / p.input);
    let writes_1h = t.cache_write_1h.min(t.cache_write);
    let writes_5m = t.cache_write - writes_1h;
    (t.input as f64 * input + t.output as f64 * output + t.cache_read as f64 * read + writes_5m as f64 * input * WRITE_5M + writes_1h as f64 * input * WRITE_1H) / 1e6
}

/// The table, as the answer prints it.
pub(crate) fn describe() -> Value {
    let rows: Vec<Value> = PRICES
        .iter()
        .map(|p| {
            let mut row = json!({"model": p.model, "input": p.input, "output": p.output, "cache_read": p.cache_read,
                                 "cache_write_5m": p.input * WRITE_5M, "cache_write_1h": p.input * WRITE_1H});
            if !p.note.is_empty() {
                row["note"] = json!(p.note);
            }
            row
        })
        .collect();
    json!({
        "unit": "US dollars per million tokens at Anthropic's list prices, from the claude-api skill's price list (cached 2026-11-03). A subscription is not billed per token, so the cost is an estimate used to rank use, not an invoice.",
        "prices": rows,
        "cache_write": "five-minute writes at 1.25x input and one-hour writes at 2x input, split by usage.cache_creation when the transcript has it (all five-minute otherwise)",
        "other_versions": "a model whose version is not listed is priced as the current model of its family (opus, sonnet, haiku, fable); a model of no listed family costs nothing here",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(input: u64, output: u64, read: u64, write: u64, write_1h: u64) -> Tokens {
        Tokens { input, output, cache_read: read, cache_write: write, cache_write_1h: write_1h }
    }

    #[test]
    fn a_message_is_priced_from_the_table_with_cache_writes_split_by_lifetime() {
        // 1M of each: $4 input + $20 output + $0.20 read + 600k five-minute writes at 1.25x + 400k one-hour writes at 2x.
        let m = t(1_000_000, 1_000_000, 1_000_000, 1_000_000, 400_000);
        let want = 4.0 + 20.0 + 0.20 + 0.6 * 4.0 * 1.25 + 0.4 * 4.0 * 2.0;
        assert!((message_cost("claude-opus-5-6", &m) - want).abs() < 1e-9);
        // Opus 5.5 and Sonnet 5.5 cost the same and are priced as their family's current row.
        assert!((message_cost("claude-opus-5-5", &m) - want).abs() < 1e-9);
        // Sonnet 5.6: $2 / $10, reads $0.10 (Sonnet 5.5 the same).
        assert!((message_cost("claude-sonnet-5-6", &t(1_000_000, 1_000_000, 1_000_000, 0, 0)) - (2.0 + 10.0 + 0.10)).abs() < 1e-9);
        // Fable 5.2: a one-hour write of 1M is $16, a five-minute one $10.
        assert!((message_cost("claude-fable-5-2", &t(0, 0, 0, 1_000_000, 1_000_000)) - 16.0).abs() < 1e-9);
        assert!((message_cost("claude-fable-5-2", &t(0, 0, 0, 1_000_000, 0)) - 10.0).abs() < 1e-9);
    }

    #[test]
    fn a_haiku_prompt_over_100k_tokens_is_priced_at_the_long_rate() {
        let short = message_cost("claude-haiku-5-5", &t(50_000, 1_000_000, 0, 0, 0));
        assert!((short - (50_000.0 * 0.10 / 1e6 + 0.50)).abs() < 1e-9);
        let long = message_cost("claude-haiku-5-5", &t(200_000, 1_000_000, 0, 0, 0));
        assert!((long - (200_000.0 * 0.50 / 1e6 + 2.50)).abs() < 1e-9);
    }

    #[test]
    fn a_version_the_table_lacks_is_priced_as_its_family_and_an_unknown_model_costs_nothing() {
        let m = t(1_000_000, 0, 0, 0, 0);
        assert_eq!(message_cost("claude-sonnet-4-6", &m), message_cost("claude-sonnet-5-6", &m));
        assert_eq!(message_cost("claude-sonnet-5-5", &m), message_cost("claude-sonnet-5-6", &m));
        assert_eq!(message_cost("claude-opus-5-6-20261201", &m), message_cost("claude-opus-5-6", &m));
        assert_eq!(message_cost("mystery-model", &m), 0.0);
        // A malformed split cannot make writes negative.
        assert!(message_cost("claude-opus-5-5", &t(0, 0, 0, 10, 99)) >= 0.0);
    }

    #[test]
    fn the_answer_prints_the_same_table() {
        let d = describe();
        assert_eq!(d["prices"].as_array().unwrap().len(), PRICES.len());
        assert_eq!(d["prices"][0]["model"], "claude-opus-5-6");
        assert_eq!(d["prices"][0]["cache_write_1h"], 8.0);
        assert!(d["prices"][2]["note"].as_str().unwrap().contains("assumed"));
    }
}
