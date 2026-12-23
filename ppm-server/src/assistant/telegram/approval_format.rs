//! What an approval or question card says on Telegram, and whether it may carry Allow (`assistant-telegram-card-format.ts`).
//!
//! Allow is a promise that the person saw what they allowed. So it is offered only when the card's whole deciding part
//! (`deciding_input`) is complete and fits in the message, escaped but otherwise unchanged. Whether it fits is measured on the
//! text as it will run, not on what is left once secrets are hidden. Anything that does not fit is shown as a preview marked
//! "Too long to review here", with only Deny. Secrets are hidden first and the card says how many, and anything hidden takes
//! Allow away (a secret rule matches by shape, so what it hid may be more than the secret) unless the card is a question.
use super::{
    card_format::{js_space, prefix, units},
    deciding_input::{deciding_input, Deciding},
    questions as q,
    redact::redact_secrets,
};
use crate::notifications::format::escape_html;
use serde_json::Value;

/// The most the deciding part may take, in visible characters, for Allow to be offered.
pub const REVIEW_FIT_MAX: usize = 3500;
/// How much of a part that does not fit is still shown, as a preview.
const PREVIEW_MAX: usize = 1200;

pub const TOO_LONG_NOTE: &str = "Too long to review here — open it in PPM to decide.";
pub const HIDDEN_NOTE: &str = "Part of this was hidden as a secret, so it cannot be allowed here — open it in PPM to decide.";

pub struct Formatted {
    pub html: String,
    /// Allow may be offered: the whole deciding part is in `html`.
    pub allow: bool,
}

struct Redacted {
    title: String,
    facts: Vec<(String, String)>,
    text: String,
    label: String,
    hidden: usize,
}

fn redacted(d: &Deciding) -> Redacted {
    let mut hidden = 0;
    let mut r = |s: &str| {
        let (text, n) = redact_secrets(s);
        hidden += n;
        text
    };
    let title = r(&d.title);
    let facts = d.facts.iter().map(|(l, v)| (l.clone(), r(v))).collect();
    let text = r(&d.text);
    Redacted { title, facts, text, label: d.label.clone().unwrap_or_default(), hidden }
}

fn code_block(text: &str, lang: Option<&str>) -> String {
    if text.is_empty() {
        return String::new();
    }
    match lang {
        Some(l) if l != "text" => format!("<pre><code class=\"language-{l}\">{}</code></pre>", escape_html(text)),
        _ => format!("<pre>{}</pre>", escape_html(text)),
    }
}

/// The visible length Telegram counts for the deciding part.
fn deciding_length(title: &str, facts: &[(String, String)], label: &str, text: &str) -> usize {
    units(title) + facts.iter().map(|(l, v)| units(l) + units(v) + 3).sum::<usize>() + units(label) + units(text)
}

pub fn format_approval_card(card: &Value, headline: &str) -> Formatted {
    let d = deciding_input(card);
    let p = redacted(&d);
    // Both: the text as it runs is what has to be reviewable, and the text as shown (a short secret grows into
    // `[REDACTED]`) is what has to fit in the message.
    let fits = deciding_length(&d.title, &d.facts, d.label.as_deref().unwrap_or(""), &d.text) <= REVIEW_FIT_MAX
        && deciding_length(&p.title, &p.facts, &p.label, &p.text) <= REVIEW_FIT_MAX;
    let hidden_blocks_allow = p.hidden > 0 && d.kind != "question";
    let mut lines = vec![format!("🔐 <b>{}</b>", escape_html(headline)), format!("<b>{}</b>", escape_html(&p.title))];
    for (label, value) in &p.facts {
        lines.push(format!("<b>{}:</b> {}", escape_html(label), escape_html(value)));
    }
    let body = if fits { p.text.clone() } else { format!("{}\n…", prefix(&p.text, PREVIEW_MAX).trim_end_matches(js_space)) };
    if !body.is_empty() {
        // Without its heading the verbatim block reads as one more line of the facts above it.
        if !p.label.is_empty() {
            lines.push(format!("<b>{}:</b>", escape_html(&p.label)));
        }
        lines.push(code_block(&body, d.lang));
    }
    if p.hidden > 0 {
        lines.push(format!("<i>🔒 {} secret-looking value{} hidden.</i>", p.hidden, if p.hidden == 1 { "" } else { "s" }));
    }
    if !d.complete {
        lines.push(format!("⚠️ {}", escape_html(d.incomplete_reason.as_deref().unwrap_or("Only part of this request reached PPM."))));
    } else if !fits {
        lines.push(format!("⚠️ {}", escape_html(TOO_LONG_NOTE)));
    } else if hidden_blocks_allow {
        lines.push(format!("⚠️ {}", escape_html(HIDDEN_NOTE)));
    }
    Formatted { html: lines.join("\n"), allow: d.complete && fits && !hidden_blocks_allow }
}

/// A question that cannot be answered from a chat: a secret (never typed where the bot keeps it), or one with no choices
/// that takes no typed answer either.
pub fn needs_ppm(question: &Value) -> bool {
    q::secret(question) || (q::options(question).is_empty() && !q::allows_free_text(question))
}

/// The button for an answer in the user's own words.
pub const OTHER_LABEL: &str = "✏️ Other (type it)";
/// The same button on a question with no choices, where typing is the only answer.
pub const TYPE_ANSWER_LABEL: &str = "✏️ Type your answer";
pub fn other_button_label(question: &Value) -> &'static str {
    if q::options(question).is_empty() { TYPE_ANSWER_LABEL } else { OTHER_LABEL }
}

/// User text inside a card: secrets hidden, then escaped.
pub fn redacted_html(s: &str) -> String {
    escape_html(&redact_secrets(s).0)
}

/// One question as a card shows it: the question, then every choice with its description.
pub fn question_block(question: &Value, takes_words: bool) -> Vec<String> {
    let mut lines = vec![format!(
        "{}{}{}",
        q::header(question).filter(|h| !h.is_empty()).map(|h| format!("<b>{}</b> — ", redacted_html(h))).unwrap_or_default(),
        redacted_html(q::question(question)),
        if q::multi_select(question) { " <i>(choose any)</i>" } else { "" }
    )];
    for o in q::options(question) {
        let d = o["description"].as_str().filter(|d| !d.is_empty());
        lines.push(format!("• {}{}", redacted_html(q::label(o)), d.map(|d| format!(" — <i>{}</i>", redacted_html(d))).unwrap_or_default()));
    }
    if needs_ppm(question) {
        lines.push(format!(
            "<i>{}</i>",
            if q::secret(question) { "This answer is private: give it in PPM." } else { "This needs a typed answer: give it in PPM." }
        ));
    } else if q::allows_free_text(question) && takes_words {
        lines.push(
            if q::options(question).is_empty() {
                "<i>Reply to this card with your answer, or press ✏️ Type your answer.</i>"
            } else {
                "<i>Or answer in your own words: press ✏️ Other, or reply to this card.</i>"
            }
            .to_owned(),
        );
    }
    lines
}

/// `takes_words`: the card carries buttons, so the hint about answering in words is true of it.
pub fn format_question_card(questions: &[Value], headline: &str, takes_words: bool) -> String {
    let mut lines = vec![format!("❓ <b>{}</b>", escape_html(headline))];
    for question in questions {
        lines.push(String::new());
        lines.extend(question_block(question, takes_words));
    }
    lines.join("\n")
}

fn reason_text(reason: &str) -> String {
    match reason {
        "turn_started" => "a new turn started",
        "turn_ended" => "the turn ended",
        "superseded_by_message" => "a new message was sent instead",
        "ws_cancel" => "the turn was stopped",
        "session_closed" => "the chat was closed",
        // A Codex turn was stopped for a new permission mode before the call ran (`APPROVAL_END.modeChanged`).
        "mode_changed" => "the chat's permission mode changed, so the turn was stopped before this ran; it asks again in the new mode",
        // An Assistant request withdrawn or timed out: nobody answered it, so it was not "denied".
        "request_ended" => "the request ended without an answer",
        // A session tool's card gives up after its wait: nothing was done, which the user should know.
        "expired" => "it expired — nobody answered in time, so nothing was done",
        // One of PPM's own cards withdrawn because the user wrote to its chat: nobody denied it.
        "withdrawn" => "the user wrote to the chat, so it was withdrawn and nothing was done",
        other => return other.replace('_', " "),
    }
    .to_owned()
}

/// The line under a card once it is no longer waiting. `resolved`: `{approved, reason, by?, answers?}`.
pub fn resolution_line(resolved: &Value, is_question: bool) -> String {
    let reason = resolved["reason"].as_str().unwrap_or("");
    if reason != "answered" {
        return format!("<i>No longer waiting: {}.</i>", escape_html(&reason_text(reason)));
    }
    let where_ = match resolved["by"].as_str() {
        Some("telegram") => "here",
        Some("assistant") => "by the Assistant",
        _ => "in PPM",
    };
    if is_question {
        if !super::super::card_store::truthy(&resolved["approved"]) {
            return format!("<i>Skipped {where_}.</i>");
        }
        // A question that takes several choices answers with a list; it reads as "a, b", not "a,b".
        let one = |a: &Value| match a {
            Value::Array(list) => list.iter().map(js_string).collect::<Vec<_>>().join(", "),
            other => js_string(other),
        };
        let answers: Vec<String> = match &resolved["answers"] {
            Value::Object(m) => m.values().map(one).collect(),
            Value::Array(a) => a.iter().map(one).collect(),
            _ => vec![],
        };
        let shown = if answers.is_empty() { String::new() } else { format!(": {}", escape_html(prefix(&redact_secrets(&answers.join("; ")).0, 500))) };
        return format!("<i>Answered {where_}{shown}</i>");
    }
    if super::super::card_store::truthy(&resolved["approved"]) { format!("✅ <i>Allowed {where_}.</i>") } else { format!("❌ <i>Denied {where_}.</i>") }
}

/// How many times a person approves the same kind by hand before the card suggests remembering it.
const REMEMBER_SUGGEST_AFTER: u32 = 3;

/// What "Allow & remember" would remember, and, after the user approved the same kind by hand often enough, the suggestion to.
pub fn remember_line(label: &str, suggest: bool) -> String {
    let what = escape_html(label);
    if suggest {
        format!("💡 <i>You have allowed this {REMEMBER_SUGGEST_AFTER} times. “Allow & remember” approves it by itself from now on: {what}.</i>")
    } else {
        format!("<i>“Allow & remember” approves this kind by itself from now on: {what}.</i>")
    }
}

/// "21:09": a deadline as the person reads a clock, in the time zone saved in the Assistant's settings (the server's own when
/// none is, or when the zone is not one), since PPM often runs in UTC far from its user.
fn clock_time(ms: i64, zone: Option<&str>) -> String {
    let at = jiff::Timestamp::from_millisecond(ms).unwrap_or_default();
    let tz = zone.and_then(|z| jiff::tz::TimeZone::get(z).ok()).unwrap_or_else(jiff::tz::TimeZone::system);
    at.to_zoned(tz).strftime("%H:%M").to_string()
}

/// The line on a card that gives up by itself: how long is left, and that nothing runs after.
pub fn expiry_line(expires_at: i64, now: i64, zone: Option<&str>) -> String {
    let minutes = (((expires_at - now) as f64 / 60_000.0 + 0.5).floor() as i64).max(1);
    format!(
        "⏳ <i>Expires in {minutes} minute{} (at {}). If nobody answers by then, nothing is done.</i>",
        if minutes == 1 { "" } else { "s" },
        clock_time(expires_at, zone)
    )
}

/// The one line sent under a card that ran out with nobody answering.
pub fn expired_notice_html(headline: &str) -> String {
    format!("⌛ <b>This card expired</b>: {}. Nobody answered in time, so nothing was done.", escape_html(headline))
}

fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_owned(),
        other => other.to_string(),
    }
}
