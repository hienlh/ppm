//! Next-message suggestions' settings (TS `src/shared/next-message-suggestions.ts`): after a turn the person typed, PPM
//! offers the message it expects them to send next. One path for every provider: a one-shot call on a cheap model, so
//! the rules (who started the turn, the daily cap) decide what is spent, not just what is shown.
//!
//! Claude's own suggestions (`promptSuggestions` in the Agent SDK) are an opt-in alternative for Claude chats only. They
//! are read once when the CLI starts and cannot be switched off for a turn, so every turn of such a chat pays for one,
//! automated turns included, and the daily cap cannot stop them.
use serde_json::{json, Map, Value};

pub const DEFAULT_SUGGESTION_MODEL: &str = "claude-haiku-5-5";

/// The resolved settings, clamped; stored as `ai.next_message_suggestions` holding only the fields someone set.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    /// The provider the one-shot runs on; "claude" unless changed.
    pub provider: String,
    /// The model that provider answers on.
    pub model: String,
    /// Claude chats use Claude's own suggestion instead of the one-shot.
    pub claude_native: bool,
    /// Exchanges (one person message + one answer) given to the model, newest last.
    pub context_turns: usize,
    /// Characters of conversation given to the model, all exchanges together.
    pub context_chars: usize,
    /// List-price US dollars the one-shot may spend per local day; 0 means no suggestions.
    pub daily_budget_usd: f64,
    /// A button under the Assistant's answer on Telegram.
    pub telegram: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "claude".into(),
            model: DEFAULT_SUGGESTION_MODEL.into(),
            claude_native: false,
            context_turns: 3,
            context_chars: 6000,
            daily_budget_usd: 0.5,
            telegram: true,
        }
    }
}

pub const CONTEXT_TURNS: (f64, f64) = (1.0, 6.0);
pub const CONTEXT_CHARS: (f64, f64) = (1000.0, 20000.0);
pub const DAILY_BUDGET_USD: (f64, f64) = (0.0, 20.0);
/// The longest suggestion shown; a longer answer is not a message someone was about to type.
pub const MAX_CHARS: usize = 160;

fn clamp(v: &Value, (lo, hi): (f64, f64), fallback: f64) -> f64 {
    v.as_f64().filter(|n| n.is_finite()).map_or(fallback, |n| n.max(lo).min(hi))
}

fn non_empty(v: &Value, fallback: &str) -> String {
    v.as_str()
        .map(crate::basic::appearance::js_trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_owned()
}

/// JavaScript's `Math.round` for the clamped counts (half up).
fn js_round(n: f64) -> usize {
    (n + 0.5).floor().max(0.0) as usize
}

impl Settings {
    /// Stored settings (any shape) → a complete, clamped settings object (`resolveSuggestionSettings`).
    pub fn resolve(raw: &Value) -> Self {
        let d = Self::default();
        let r = if raw.is_object() { raw } else { &Value::Null };
        Self {
            enabled: r["enabled"] == true,
            provider: non_empty(&r["provider"], &d.provider),
            model: non_empty(&r["model"], &d.model),
            claude_native: r["claude_native"] == true,
            context_turns: js_round(clamp(&r["context_turns"], CONTEXT_TURNS, d.context_turns as f64)),
            context_chars: js_round(clamp(&r["context_chars"], CONTEXT_CHARS, d.context_chars as f64)),
            daily_budget_usd: clamp(&r["daily_budget_usd"], DAILY_BUDGET_USD, d.daily_budget_usd),
            telegram: r["telegram"] != false,
        }
    }

    /// The settings of an `ai` config object.
    pub fn of_ai(ai: &Value) -> Self {
        Self::resolve(&ai["next_message_suggestions"])
    }

    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "provider": self.provider,
            "model": self.model,
            "claude_native": self.claude_native,
            "context_turns": self.context_turns,
            "context_chars": self.context_chars,
            "daily_budget_usd": self.daily_budget_usd,
            "telegram": self.telegram,
        })
    }
}

/// Whether new Claude chat subprocesses start with Claude's own suggestions on (`claudeNativeSuggestionsOn`).
pub fn claude_native_on(ai: &Value) -> bool {
    let s = Settings::of_ai(ai);
    s.enabled && s.claude_native
}

/// What a PUT may change, checked field by field; an unknown field or a wrong type is an error
/// (`validateSuggestionSettingsPatch`). Strings come back trimmed.
pub fn validate_patch(body: &Value) -> Result<Map<String, Value>, String> {
    let Some(obj) = body.as_object() else { return Err("Expected an object".into()) };
    let mut patch = Map::new();
    for (key, value) in obj {
        let kind = match key.as_str() {
            "enabled" | "claude_native" | "telegram" => "boolean",
            "provider" | "model" => "string",
            "context_turns" | "context_chars" | "daily_budget_usd" => "number",
            _ => return Err(format!("Unknown setting: {key}")),
        };
        let ok = match kind {
            "boolean" => value.is_boolean(),
            "string" => value.is_string(),
            _ => value.as_f64().is_some_and(f64::is_finite),
        };
        if !ok {
            return Err(format!("{key} must be a {kind}"));
        }
        if let Some(s) = value.as_str() {
            let trimmed = crate::basic::appearance::js_trim(s);
            if trimmed.is_empty() {
                return Err(format!("{key} must not be empty"));
            }
            patch.insert(key.clone(), json!(trimmed));
        } else {
            patch.insert(key.clone(), value.clone());
        }
    }
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_default_haiku_5_5_on_claude_fifty_cents_a_day() {
        let s = Settings::resolve(&Value::Null);
        assert_eq!(s, Settings::default());
        assert!(!s.enabled);
        assert_eq!(s.provider, "claude");
        assert_eq!(s.model, "claude-haiku-5-5");
        assert_eq!(s.daily_budget_usd, 0.5);
        assert!(!s.claude_native);
    }

    #[test]
    fn clamps_and_ignores_junk() {
        let s = Settings::resolve(&json!({"context_turns": 99, "context_chars": 5, "daily_budget_usd": -3, "model": "  ", "enabled": "yes"}));
        assert_eq!(s.context_turns, 6);
        assert_eq!(s.context_chars, 1000);
        assert_eq!(s.daily_budget_usd, 0.0);
        assert_eq!(s.model, "claude-haiku-5-5");
        assert!(!s.enabled);
    }

    #[test]
    fn a_patch_is_checked_field_by_field() {
        let ok = validate_patch(&json!({"enabled": true, "daily_budget_usd": 1})).unwrap();
        assert_eq!(Value::Object(ok), json!({"enabled": true, "daily_budget_usd": 1}));
        assert!(validate_patch(&json!({"nope": 1})).is_err());
        assert!(validate_patch(&json!({"enabled": "true"})).is_err());
        // JSON has no NaN: a value that is not a number is refused the same way.
        assert!(validate_patch(&json!({"daily_budget_usd": null})).is_err());
        assert!(validate_patch(&json!({"model": " "})).is_err());
        assert!(validate_patch(&json!([])).is_err());
        assert_eq!(validate_patch(&json!({"model": " m "})).unwrap()["model"], "m");
    }

    #[test]
    fn native_is_on_only_with_the_feature() {
        assert!(!claude_native_on(&json!({"next_message_suggestions": {"claude_native": true}})));
        assert!(claude_native_on(&json!({"next_message_suggestions": {"enabled": true, "claude_native": true}})));
    }
}
