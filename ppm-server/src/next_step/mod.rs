//! The next-step box (ppm/155): under the last answer of a turn that leaves the person a decision, a short question and
//! one to three reply buttons, the first being the AI's recommendation. A button sends its label as the person's next
//! message; Ctrl/⌘+Enter presses the first one while the composer is empty; Telegram gets the same buttons.
//!
//! Two ways a box comes about:
//! - the chat's AI calls `next_step` on PPM's tab tools server (`tab_tools/next_step.rs`) as the last tool of its turn,
//!   then writes its answer, which works the same for Claude, Codex and Antigravity;
//! - when it did not and its answer ends on a question, a cheap one-shot reads the last exchange and fills the box
//!   (`service.rs`, on the next-message suggestions' provider and model, with a daily cap of its own).
//!
//! The box is held in memory per chat, shown once its turn ends cleanly under an answer the person can read
//! (`answer_gate.rs`), and withdrawn the moment anything newer happens
//! in the chat. Nothing is written to the database: a server restart drops the box, the tool card in the history keeps
//! what it said.
use crate::suggestions::{prompt::js_len as utf16_len, settings::DAILY_BUDGET_USD};
use serde_json::{json, Map, Value};

mod answer_gate;
pub(crate) mod live;
pub(crate) mod prompt;
pub(crate) mod service;

#[cfg(test)]
mod tests;

/// The tool's name on `ppm-tabs`.
pub(crate) const TOOL: &str = "next_step";
pub(crate) const RECAP_MAX: usize = 300;
pub(crate) const ASK_MAX: usize = 100;
pub(crate) const REPLY_MAX: usize = 24;
pub(crate) const MAX_REPLIES: usize = 3;

/// What the AI (or the fallback) put in the box.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Step {
    /// 2–3 sentences on what is now true; shown in the box above the question. Empty from the fallback.
    pub recap: String,
    pub ask: Option<String>,
    /// The first is the recommendation.
    pub replies: Vec<String>,
}

impl Step {
    /// Whether there is anything to draw: a recap alone draws no box (the tool card shows it).
    pub(crate) fn has_box(&self) -> bool {
        self.ask.is_some() && !self.replies.is_empty()
    }
}

fn one_line(field: &str, v: &Value, max: usize) -> Result<Option<String>, String> {
    if v.is_null() {
        return Ok(None);
    }
    let Some(s) = v.as_str() else { return Err(format!("{field} must be a string")) };
    let t = crate::basic::appearance::js_trim(s);
    if t.is_empty() {
        return Ok(None);
    }
    if t.contains('\n') {
        return Err(format!("{field} must be one line"));
    }
    if utf16_len(t) > max {
        return Err(format!("{field} is {} characters; at most {max}", utf16_len(t)));
    }
    Ok(Some(t.to_owned()))
}

/// The tool's arguments, checked. An error goes back to the AI as the tool's answer, so it can call again.
pub(crate) fn parse_args(args: &Value) -> Result<Step, String> {
    let recap = match &args["recap"] {
        Value::String(s) => crate::basic::appearance::js_trim(s).to_owned(),
        Value::Null => String::new(),
        _ => return Err("recap must be a string".into()),
    };
    if recap.is_empty() {
        return Err("recap is required: two or three sentences on what is now true".into());
    }
    if utf16_len(&recap) > RECAP_MAX {
        return Err(format!("recap is {} characters; at most {RECAP_MAX}", utf16_len(&recap)));
    }
    let ask = one_line("ask", &args["ask"], ASK_MAX)?;
    let replies = match &args["replies"] {
        Value::Null => Vec::new(),
        Value::Array(items) => {
            let mut out: Vec<String> = Vec::new();
            for (i, v) in items.iter().enumerate() {
                let Some(label) = one_line(&format!("replies[{i}]"), v, REPLY_MAX)? else {
                    return Err(format!("replies[{i}] is empty"));
                };
                if out.iter().any(|o| o.to_lowercase() == label.to_lowercase()) {
                    return Err(format!("replies[{i}] repeats another reply"));
                }
                out.push(label);
            }
            out
        }
        _ => return Err("replies must be an array of strings".into()),
    };
    if replies.len() > MAX_REPLIES {
        return Err(format!("{} replies; at most {MAX_REPLIES}", replies.len()));
    }
    match (&ask, replies.is_empty()) {
        (Some(_), true) => return Err("ask needs one to three replies that answer it".into()),
        (None, false) => return Err("replies need the ask they answer".into()),
        _ => {}
    }
    Ok(Step { recap, ask, replies })
}

/// Whether an answer ends on a question to the person: its last line of text ends with `?` (Markdown emphasis and
/// closing brackets or quotes aside). Only such a turn may run the fallback.
pub(crate) fn ends_with_question(text: &str) -> bool {
    let Some(last) = text.lines().map(str::trim).rfind(|l| !l.is_empty()) else { return false };
    let end = last.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '_' | '`' | ')' | ']' | '"' | '\'' | '”' | '’' | '»'));
    end.ends_with('?') || end.ends_with('？')
}

/// `ai.next_step_fallback`, resolved. Off until someone sets it: the fallback spends the account with nobody watching,
/// so the feature introduction `next-step-fallback-2026-12` asks first (recommended off) and its answer is `enabled`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FallbackSettings {
    pub enabled: bool,
    /// List-price US dollars the fallback may spend per local day; 0 means none.
    pub daily_budget_usd: f64,
}

pub(crate) const DEFAULT_FALLBACK_BUDGET_USD: f64 = 0.25;

impl Default for FallbackSettings {
    fn default() -> Self {
        FallbackSettings { enabled: false, daily_budget_usd: DEFAULT_FALLBACK_BUDGET_USD }
    }
}

pub(crate) fn fallback_from_ai(ai: &Value) -> FallbackSettings {
    let raw = &ai["next_step_fallback"];
    let d = FallbackSettings::default();
    let budget = match raw["daily_budget_usd"].as_f64() {
        Some(n) if n.is_finite() => n.max(DAILY_BUDGET_USD.0).min(DAILY_BUDGET_USD.1),
        _ => d.daily_budget_usd,
    };
    FallbackSettings { enabled: raw["enabled"] == true, daily_budget_usd: budget }
}

/// What `PUT /api/settings/next-step` may change. `tool` is the `next_step` switch of Settings → Tools
/// (`ai.ppm_tools.next_step`); the rest is `ai.next_step_fallback`.
pub(crate) fn validate_patch(body: &Value) -> Result<Map<String, Value>, String> {
    let Some(obj) = body.as_object() else { return Err("Expected an object".into()) };
    let mut patch = Map::new();
    for (key, value) in obj {
        let ok = match key.as_str() {
            "tool" | "fallback" => value.is_boolean(),
            "daily_budget_usd" => value.as_f64().is_some_and(f64::is_finite),
            _ => return Err(format!("Unknown setting: {key}")),
        };
        if !ok {
            let kind = if key == "daily_budget_usd" { "number" } else { "boolean" };
            return Err(format!("{key} must be a {kind}"));
        }
        patch.insert(key.clone(), value.clone());
    }
    Ok(patch)
}

/// Applies a checked patch to the stored `ai` settings.
pub(crate) fn apply_patch(ai: &mut Value, patch: &Map<String, Value>) {
    if !ai.is_object() {
        *ai = json!({});
    }
    if let Some(on) = patch.get("tool") {
        if !ai["ppm_tools"].is_object() {
            ai["ppm_tools"] = json!({});
        }
        ai["ppm_tools"][TOOL] = on.clone();
    }
    let mut fallback = ai["next_step_fallback"].as_object().cloned().unwrap_or_default();
    if let Some(on) = patch.get("fallback") {
        fallback.insert("enabled".into(), on.clone());
    }
    if let Some(cap) = patch.get("daily_budget_usd").and_then(Value::as_f64) {
        fallback.insert("daily_budget_usd".into(), json!(cap.max(DAILY_BUDGET_USD.0).min(DAILY_BUDGET_USD.1)));
    }
    if !fallback.is_empty() {
        ai["next_step_fallback"] = Value::Object(fallback);
    }
}
