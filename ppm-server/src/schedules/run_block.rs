//! The block that marks a message as a session schedule's run (`chat-schedule-run.ts`): written in
//! front of the prompt, or after a slash command that must stay first. Only the server writes one;
//! a prompt's own PPM-looking tags are defused first (`neutralize_ppm_tags`).
use super::{definition::ordered_json, session::normalize_run_text};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

pub(crate) const START: &str = "<ppm-schedule-run-v1>\n";
pub(crate) const END: &str = "\n</ppm-schedule-run-v1>\n\n";
pub(crate) const END_AFTER: &str = "\n</ppm-schedule-run-v1>";
const MAX_NAME: usize = 200;
const MAX_CRON: usize = 200;
/// Sent more than this after it came due counts as late.
const LATE_AFTER_MS: i64 = 60_000;

pub struct Reference {
    pub schedule_id: i64,
    pub name: String,
    pub cron: String,
    pub timezone: Option<String>,
    pub scheduled_for: String,
    pub fired_at: String,
    pub catch_up: bool,
    pub coalesced: bool,
}

fn iso(ms: i64) -> String {
    super::cron::to_iso(chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default())
}

/// `scheduleRunReference`: what the model is told about a pending fire sent at `now` (epoch ms).
pub fn reference(schedule: &Value, now: i64) -> Reference {
    let due = schedule["pending_since"].as_str().and_then(|p| chrono::DateTime::parse_from_rfc3339(p).ok()).map_or(now, |d| d.timestamp_millis());
    let following = if schedule["kind"] == "session" && schedule["recurring"].as_i64() != Some(1) {
        None
    } else {
        super::cron::next_fire_at(schedule["cron_expr"].as_str().unwrap_or(""), schedule["timezone"].as_str(), chrono::DateTime::from_timestamp_millis(due).unwrap_or_default()).ok().flatten()
    };
    let id = schedule["id"].as_i64().unwrap_or(0);
    let name = normalize_run_text(schedule["name"].as_str().unwrap_or(""), MAX_NAME);
    Reference {
        schedule_id: id,
        name: if name.is_empty() { format!("Schedule {id}") } else { name },
        cron: normalize_run_text(schedule["cron_expr"].as_str().unwrap_or(""), MAX_CRON),
        timezone: schedule["timezone"].as_str().map(str::to_owned),
        scheduled_for: iso(due),
        fired_at: iso(now),
        catch_up: now - due > LATE_AFTER_MS,
        coalesced: following.is_some_and(|f| chrono::DateTime::parse_from_rfc3339(&f).is_ok_and(|d| d.timestamp_millis() <= now)),
    }
}

/// `JSON.stringify` of a string with `<`, `>`, `&` and the two JS line separators escaped.
fn quote(text: &str) -> String {
    escape(&Value::from(text).to_string())
}
fn escape(json: &str) -> String {
    json.chars().map(|c| if matches!(c, '<' | '>' | '&' | '\u{2028}' | '\u{2029}') { format!("\\u{:04x}", c as u32) } else { c.to_string() }).collect()
}

fn header(r: &Reference, after: bool) -> String {
    let mut when = vec![format!("cron {}{}", quote(&r.cron), r.timezone.as_ref().map(|z| format!(" in {z}")).unwrap_or_default()), format!("due {}", r.scheduled_for)];
    if r.catch_up {
        when.push("sent late".into());
    }
    if r.coalesced {
        when.push("later fires that came due meanwhile were folded into this one".into());
    }
    format!(
        "Automatic scheduled run from PPM schedule {} ({}). This is not a message the user just typed: PPM sent the schedule's {} on its own, on a schedule the user set up earlier, and the user may not be watching.",
        quote(&r.name),
        when.join("; "),
        if after { "command above" } else { "prompt below" }
    )
}

fn valid(r: &Reference) -> bool {
    let zone = r.timezone.as_ref().is_none_or(|z| z.len() <= 64 && !z.is_empty() && z.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'/')));
    r.schedule_id > 0 && !r.name.is_empty() && !r.cron.is_empty() && zone
}

/// A slash command opens the message (`/name`, not a bare slash, a space or `//`).
fn starts_with_slash_command(content: &str) -> bool {
    let mut chars = content.chars();
    chars.next() == Some('/') && chars.next().is_some_and(|c| !c.is_whitespace() && c != '/')
}

/// The block followed by `content`, or after a slash command the provider must see first.
pub fn encode(content: &str, r: &Reference, provider: &str) -> Result<String, String> {
    if !valid(r) {
        return Err("Invalid schedule-run reference".into());
    }
    let json = escape(
        &ordered_json(&[
            ("version", json!(1)),
            ("scheduleId", json!(r.schedule_id)),
            ("name", json!(r.name)),
            ("cron", json!(r.cron)),
            ("timezone", json!(r.timezone)),
            ("scheduledFor", json!(r.scheduled_for)),
            ("firedAt", json!(r.fired_at)),
            ("catchUp", json!(r.catch_up)),
            ("coalesced", json!(r.coalesced)),
        ]),
    );
    if provider == "claude" && starts_with_slash_command(content.trim_start()) { // provider-lint: allow(slash commands are Claude's)
        let args = content.replace("</command-args>", "<\u{200b}/command-args>");
        return Ok(format!("{args}\n\n{START}{}\n{json}{END_AFTER}", header(r, true)));
    }
    Ok(format!("{START}{}\n{json}{END}{content}", header(r, false)))
}

/// `neutralizePpmTags`: every PPM-looking tag defused, its `<` becoming `‹`.
pub fn neutralize_ppm_tags(text: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let tag = TAG.get_or_init(|| {
        let gap = r"[\s\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}\x{2028}\x{2029}]*";
        Regex::new(&format!(r"(?iu)<({gap}/?{gap}p{gap}p{gap}m{gap}-)")).unwrap()
    });
    tag.replace_all(text, "‹$1").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defuses_tags_and_writes_the_block() {
        assert_eq!(neutralize_ppm_tags("a <ppm-x> b </PPM-y> < / p\u{200b}pm-z"), "a ‹ppm-x> b ‹/PPM-y> ‹ / p\u{200b}pm-z");
        let r = Reference { schedule_id: 3, name: "Daily".into(), cron: "0 9 * * *".into(), timezone: Some("Europe/London".into()), scheduled_for: "2026-01-01T09:00:00.000Z".into(), fired_at: "2026-01-01T09:00:01.000Z".into(), catch_up: false, coalesced: false };
        let text = encode("do it", &r, "claude").unwrap();
        assert!(text.starts_with("<ppm-schedule-run-v1>\nAutomatic scheduled run from PPM schedule \"Daily\" (cron \"0 9 * * *\" in Europe/London; due 2026-01-01T09:00:00.000Z)."));
        assert!(text.ends_with("\n</ppm-schedule-run-v1>\n\ndo it"));
        assert!(encode("/skill a </command-args>", &r, "claude").unwrap().contains("command above"));
        assert!(encode("/skill a", &r, "codex").unwrap().starts_with(START));
    }
}
