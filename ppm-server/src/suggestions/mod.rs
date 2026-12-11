//! Next-message suggestions (TS `src/shared/next-message-suggestions.ts` and `src/services/next-message-suggestions/`):
//! after a turn the person typed, PPM offers the message it expects them to send next — ghost text in the composer, a
//! chip on a phone, a button on Telegram. One path for every provider: a one-shot call on a cheap model, so the rules
//! (who started the turn, the daily cap) decide what is spent, not just what is shown.
//!
//! Claude's own suggestions (`promptSuggestions` in the Agent SDK) are an opt-in alternative for Claude chats only. They
//! are read once when the CLI starts and cannot be switched off for a turn, so every turn of such a chat pays for one,
//! automated turns included, and the daily cap cannot stop them.
use serde_json::{json, Map, Value};

pub(crate) mod budget;
pub(crate) mod buffer;
pub(crate) mod filter;
pub(crate) mod gate;
pub(crate) mod live;
pub(crate) mod pricing;
pub(crate) mod prompt;
pub(crate) mod service;
pub(crate) mod target;

#[cfg(test)]
mod rules_tests;
#[cfg(test)]
mod service_tests;

pub(crate) const DEFAULT_SUGGESTION_MODEL: &str = "claude-haiku-5-5";

/// TS `NextMessageSuggestionSettings`, resolved.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Settings {
    pub enabled: bool,
    /// The provider the one-shot runs on; "claude" unless changed.
    pub provider: String,
    /// The model that provider answers on.
    pub model: String,
    /// Claude chats use Claude's own suggestion instead of the one-shot.
    pub claude_native: bool,
    /// Exchanges (one person message + one answer) given to the model, newest last.
    pub context_turns: u32,
    /// Characters of conversation given to the model, all exchanges together.
    pub context_chars: u32,
    /// List-price US dollars the one-shot may spend per local day; 0 means no suggestions.
    pub daily_budget_usd: f64,
    /// A button under the Assistant's answer on Telegram.
    pub telegram: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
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

impl Settings {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled, "provider": self.provider, "model": self.model, "claude_native": self.claude_native,
            "context_turns": self.context_turns, "context_chars": self.context_chars,
            "daily_budget_usd": self.daily_budget_usd, "telegram": self.telegram,
        })
    }
}

/// TS `SUGGESTION_LIMITS`.
pub(crate) const CONTEXT_TURNS: (f64, f64) = (1.0, 6.0);
pub(crate) const CONTEXT_CHARS: (f64, f64) = (1000.0, 20000.0);
pub(crate) const DAILY_BUDGET_USD: (f64, f64) = (0.0, 20.0);
/// The longest suggestion shown (UTF-16 units); a longer answer is not a message someone was about to type.
pub(crate) const MAX_CHARS: usize = 160;

fn clamp(n: &Value, (lo, hi): (f64, f64), fallback: f64) -> f64 {
    match n.as_f64() {
        Some(n) if n.is_finite() => n.max(lo).min(hi),
        _ => fallback,
    }
}

fn non_empty(s: &Value, fallback: &str) -> String {
    match s.as_str().map(crate::basic::appearance::js_trim) {
        Some(t) if !t.is_empty() => t.to_owned(),
        _ => fallback.to_owned(),
    }
}

/// JS `Math.round`: halves go up.
fn js_round(n: f64) -> f64 {
    (n + 0.5).floor()
}

/// TS `resolveSuggestionSettings`: stored settings (any shape) → a complete, clamped settings object.
pub(crate) fn resolve(raw: &Value) -> Settings {
    let d = Settings::default();
    let r = if raw.is_object() { raw } else { &Value::Null };
    Settings {
        enabled: r["enabled"] == true,
        provider: non_empty(&r["provider"], &d.provider),
        model: non_empty(&r["model"], &d.model),
        claude_native: r["claude_native"] == true,
        context_turns: js_round(clamp(&r["context_turns"], CONTEXT_TURNS, d.context_turns as f64)) as u32,
        context_chars: js_round(clamp(&r["context_chars"], CONTEXT_CHARS, d.context_chars as f64)) as u32,
        daily_budget_usd: clamp(&r["daily_budget_usd"], DAILY_BUDGET_USD, d.daily_budget_usd),
        telegram: r["telegram"] != false,
    }
}

/// The settings as `ai.next_message_suggestions` holds them (TS `suggestionSettings`).
pub(crate) fn from_ai(ai: &Value) -> Settings {
    resolve(&ai["next_message_suggestions"])
}

/// TS `validateSuggestionSettingsPatch`: what a PUT may change, checked field by field; an unknown field or a wrong type
/// is an error. The patch keeps the body's key order.
pub(crate) fn validate_patch(body: &Value) -> Result<Map<String, Value>, String> {
    let Some(obj) = body.as_object() else { return Err("Expected an object".into()) };
    let mut patch = Map::new();
    for (key, value) in obj {
        let kind = match key.as_str() {
            "enabled" | "claude_native" | "telegram" => "boolean",
            "provider" | "model" => "string",
            "context_turns" | "context_chars" | "daily_budget_usd" => "number",
            _ => return Err(format!("Unknown setting: {key}")),
        };
        let fits = match kind {
            "boolean" => value.is_boolean(),
            "string" => value.is_string(),
            _ => value.as_f64().is_some_and(f64::is_finite),
        };
        if !fits {
            return Err(format!("{key} must be a {kind}"));
        }
        if kind == "string" {
            let trimmed = crate::basic::appearance::js_trim(value.as_str().unwrap_or(""));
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

/// TS `SuggestionSkipReason`: why a turn got no suggestion, for the trace and the tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Skip {
    Disabled,
    NotDone,
    Cancelled,
    StillRunning,
    Card,
    BackgroundWork,
    NotAPerson,
    PlanMode,
    Design,
    Vault,
    Budget,
    Backoff,
    Memory,
    NoContext,
    NoProvider,
    Native,
    Superseded,
    Empty,
    Filtered,
    Error,
}

impl Skip {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Skip::Disabled => "disabled",
            Skip::NotDone => "not-done",
            Skip::Cancelled => "cancelled",
            Skip::StillRunning => "still-running",
            Skip::Card => "card",
            Skip::BackgroundWork => "background-work",
            Skip::NotAPerson => "not-a-person",
            Skip::PlanMode => "plan-mode",
            Skip::Design => "design",
            Skip::Vault => "vault",
            Skip::Budget => "budget",
            Skip::Backoff => "backoff",
            Skip::Memory => "memory",
            Skip::NoContext => "no-context",
            Skip::NoProvider => "no-provider",
            Skip::Native => "native",
            Skip::Superseded => "superseded",
            Skip::Empty => "empty",
            Skip::Filtered => "filtered",
            Skip::Error => "error",
        }
    }
}

/// JS `string.length`.
pub(crate) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The longest prefix of `s` within `units` UTF-16 units (JS `slice(0, units)`, on a char boundary).
pub(crate) fn utf16_head(s: &str, units: usize) -> &str {
    let mut used = 0usize;
    for (i, c) in s.char_indices() {
        if used + c.len_utf16() > units {
            return &s[..i];
        }
        used += c.len_utf16();
    }
    s
}

/// The shortest suffix of `s` holding its last `units` UTF-16 units (JS `slice(length - units)`, on a char boundary).
pub(crate) fn utf16_tail(s: &str, units: usize) -> &str {
    let total = utf16_len(s);
    if units >= total {
        return s;
    }
    let skip = total - units;
    let mut used = 0usize;
    for (i, c) in s.char_indices() {
        if used >= skip {
            return &s[i..];
        }
        used += c.len_utf16();
    }
    ""
}
