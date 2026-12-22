//! List prices for charging a suggestion against the daily cap when the provider does not report what a call cost
//! (Codex reports tokens only); Claude's one-shot reports its cost and is charged that instead (TS
//! `suggestion-pricing.ts`). An unknown model is priced high on purpose: overcounting stops suggestions early,
//! undercounting would let them spend past the cap.
use serde_json::Value;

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

pub fn estimate_usd(model: &str, input_tokens: u64, output_tokens: u64) -> f64 {
    let (i, o) = price(model);
    (input_tokens as f64 * i + output_tokens as f64 * o) / 1_000_000.0
}

/// The cheapest-looking model of a provider's list (`{value, isDefault}` rows), for the fallback when the configured
/// provider cannot answer: names that say "nano", then "mini", then "lite/flash/small/spark/haiku", else the provider's
/// own default. None when the list is empty.
pub fn cheap_model_of(models: &[Value]) -> Option<String> {
    let value = |m: &Value| m["value"].as_str().map(str::to_owned);
    if models.is_empty() {
        return None;
    }
    let groups: [&[&str]; 3] = [&["nano"], &["mini"], &["lite", "flash", "small", "spark", "haiku"]];
    for words in groups {
        if let Some(hit) = models.iter().find(|m| {
            let v = m["value"].as_str().unwrap_or("").to_lowercase();
            words.iter().any(|w| v.contains(w))
        }) {
            return value(hit);
        }
    }
    models.iter().find(|m| m["isDefault"] == true).or(models.first()).and_then(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn opus_and_sonnet_5_6_are_priced_like_5_5_and_haiku_5_5_is_cheapest() {
        assert!((estimate_usd("claude-opus-5-6", 1_000_000, 1_000_000) - 24.0).abs() < 1e-9);
        assert!((estimate_usd("claude-sonnet-5-6", 1_000_000, 1_000_000) - 12.0).abs() < 1e-9);
        assert!((estimate_usd("claude-haiku-5-5", 1_000_000, 0) - 0.1).abs() < 1e-9);
        assert!((estimate_usd("claude-haiku-5-5", 0, 1_000_000) - 0.5).abs() < 1e-9);
        assert!(estimate_usd("gpt-something", 1_000_000, 0) > 1.0);
    }

    #[test]
    fn the_cheapest_looking_model_of_a_list() {
        let list = [json!({"value": "gpt-6-sol", "isDefault": true}), json!({"value": "gpt-6-mini"}), json!({"value": "gpt-6-nano"})];
        assert_eq!(cheap_model_of(&list).as_deref(), Some("gpt-6-nano"));
        let list = [json!({"value": "big"}), json!({"value": "default", "isDefault": true})];
        assert_eq!(cheap_model_of(&list).as_deref(), Some("default"));
        assert_eq!(cheap_model_of(&[]), None);
    }
}
