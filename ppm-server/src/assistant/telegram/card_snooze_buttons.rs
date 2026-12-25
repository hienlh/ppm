//! "⏰ Later" on a card's Telegram copy: the words and the keyboard. Pressing it swaps the card's buttons in place for the
//! snooze times (the same times PPM's menu offers, `card_snooze_choices.rs`); "‹ Back" puts the card's own buttons back;
//! a time snoozes the card, and the relay then rewrites every copy with "Snoozed until …" and Show now
//! (`card_relay.rs` `snoozed`). The presses are handled in `inbound.rs` (`press_snooze`).
use crate::assistant::card_snooze_choices::{detail_of, zone_of};
use crate::notifications::escape_html;
use serde_json::{json, Value};
use std::sync::Mutex;

pub const LATER: &str = "⏰ Later";
pub const SHOW_NOW: &str = "Show now";
pub const BACK: &str = "‹ Back";
pub const MENU_TOAST: &str = "Remind you again when?";
/// What an older copy says once the card rang again in a new message.
pub const REMINDED_BELOW: &str = "<i>⏰ Reminded again below.</i>";

/// The most keyboards kept for "‹ Back" at once; the oldest go first.
const KEPT_MAX: usize = 200;

/// The card ops these buttons carry.
pub fn handles(op: &str) -> bool {
    matches!(op, "snooze_menu" | "snooze_back" | "snooze" | "unsnooze")
}

/// When a snooze ends, as a sentence reads it: "16:30 today", "tomorrow 09:00", "Mon 28 Dec 09:00".
pub fn until_text(at: i64, now: i64, zone: Option<&str>) -> String {
    let tz = zone_of(zone.unwrap_or(""));
    let detail = detail_of(at, now, &tz);
    let clock = detail.rsplit(' ').next().unwrap_or(&detail).to_owned();
    let tomorrow = jiff::Timestamp::from_millisecond(now).ok().and_then(|t| t.to_zoned(tz.clone()).date().tomorrow().ok());
    let then = jiff::Timestamp::from_millisecond(at).ok().map(|t| t.to_zoned(tz.clone()).date());
    if detail.len() <= 5 {
        format!("{clock} today")
    } else if then.is_some() && then == tomorrow {
        format!("tomorrow {clock}")
    } else {
        detail
    }
}

/// The line under a snoozed card's copies.
pub fn snoozed_line(until: i64, now: i64, zone: Option<&str>) -> String {
    format!("<i>⏰ Snoozed until {}. The chat keeps waiting.</i>", escape_html(&until_text(until, now, zone)))
}

/// A time's button: short, the clock always shown ("1 h · 16:30", "19:00", "Tomorrow 09:00", "Mon 09:00").
pub fn button_text(choice: &Value) -> String {
    let detail = choice["detail"].as_str().unwrap_or("");
    let clock = detail.rsplit(' ').next().unwrap_or(detail);
    let day = detail.split(' ').next().unwrap_or(detail);
    let text = match choice["id"].as_str().unwrap_or("") {
        "1h" => format!("1 h · {clock}"),
        "3h" => format!("3 h · {clock}"),
        "tomorrow" => format!("Tomorrow {clock}"),
        "monday" => format!("{day} {clock}"),
        "before_deadline" => format!("{clock} · 10 min before it expires"),
        _ => clock.to_owned(),
    };
    if choice["afterDeadline"] == true {
        format!("{text} · after expiry")
    } else {
        text
    }
}

/// The times as keyboard rows: "before it expires" alone first, the rest three to a row, then "‹ Back". `mint` makes a
/// time's code from its id and whether the button says "after expiry" (pressing such a button is the confirmation; any
/// other press is refused if its time has slid past the deadline since the keyboard was drawn).
pub fn menu_rows(choices: &[Value], mut mint: impl FnMut(&str, bool) -> String, back: String) -> Vec<Value> {
    let key = |c: &Value, mint: &mut dyn FnMut(&str, bool) -> String| {
        json!({"text": button_text(c), "callback_data": mint(c["id"].as_str().unwrap_or(""), c["afterDeadline"] == true)})
    };
    let mut rows = Vec::new();
    let (first, rest): (Vec<&Value>, Vec<&Value>) = choices.iter().partition(|c| c["id"] == "before_deadline");
    for c in first {
        rows.push(json!([key(c, &mut mint)]));
    }
    for chunk in rest.chunks(3) {
        rows.push(Value::Array(chunk.iter().map(|c| key(c, &mut mint)).collect()));
    }
    rows.push(json!([{"text": BACK, "callback_data": back}]));
    rows
}

fn kept() -> &'static Mutex<Vec<(String, i64, Value)>> {
    static KEPT: Mutex<Vec<(String, i64, Value)>> = Mutex::new(Vec::new());
    &KEPT
}

/// Remembers a copy's own keyboard while the times show, for "‹ Back". Lost on a restart: Back then says so.
pub fn keep_keyboard(chat: &str, message_id: i64, markup: Value) {
    let mut all = kept().lock().unwrap();
    all.retain(|(c, m, _)| !(c == chat && *m == message_id));
    all.push((chat.to_owned(), message_id, markup));
    if all.len() > KEPT_MAX {
        let extra = all.len() - KEPT_MAX;
        all.drain(..extra);
    }
}

/// The keyboard a copy had before its times showed, taken out.
pub fn take_keyboard(chat: &str, message_id: i64) -> Option<Value> {
    let mut all = kept().lock().unwrap();
    let at = all.iter().position(|(c, m, _)| c == chat && *m == message_id)?;
    Some(all.remove(at).2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(iso: &str) -> i64 {
        iso.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn the_times_read_short_with_their_clock() {
        assert_eq!(button_text(&json!({"id": "1h", "detail": "16:30"})), "1 h · 16:30");
        assert_eq!(button_text(&json!({"id": "evening", "detail": "19:00"})), "19:00");
        assert_eq!(button_text(&json!({"id": "tomorrow", "detail": "Fri 09:00"})), "Tomorrow 09:00");
        assert_eq!(button_text(&json!({"id": "monday", "detail": "Mon 28 Dec 09:00"})), "Mon 09:00");
        assert_eq!(button_text(&json!({"id": "3h", "detail": "18:30", "afterDeadline": true})), "3 h · 18:30 · after expiry");
        assert_eq!(button_text(&json!({"id": "before_deadline", "detail": "16:00"})), "16:00 · 10 min before it expires");
    }

    #[test]
    fn the_menu_puts_the_deadline_reminder_alone_first_and_back_last() {
        let choices = [
            json!({"id": "before_deadline", "detail": "16:00"}),
            json!({"id": "1h", "detail": "16:30"}),
            json!({"id": "3h", "detail": "18:30"}),
            json!({"id": "evening", "detail": "19:00"}),
            json!({"id": "tomorrow", "detail": "Fri 09:00"}),
        ];
        let rows = menu_rows(&choices, |id, past| format!("code-{id}{}", if past { "-past" } else { "" }), "code-back".into());
        let shape: Vec<usize> = rows.iter().map(|r| r.as_array().unwrap().len()).collect();
        assert_eq!(shape, [1, 3, 1, 1]);
        assert_eq!(rows[0][0]["callback_data"], "code-before_deadline");
        assert_eq!(rows[3][0], json!({"text": BACK, "callback_data": "code-back"}));
    }

    #[test]
    fn until_reads_as_a_sentence() {
        let now = at("2026-12-24T15:30:00Z");
        assert_eq!(until_text(at("2026-12-24T16:30:00Z"), now, Some("Europe/London")), "16:30 today");
        assert_eq!(until_text(at("2026-12-25T09:00:00Z"), now, Some("Europe/London")), "tomorrow 09:00");
        assert_eq!(until_text(at("2026-12-28T09:00:00Z"), now, Some("Europe/London")), "Mon 28 Dec 09:00");
        assert!(snoozed_line(at("2026-12-24T16:30:00Z"), now, Some("Europe/London")).contains("Snoozed until 16:30 today"));
    }

    #[test]
    fn a_kept_keyboard_comes_back_once() {
        keep_keyboard("c1", 7, json!({"inline_keyboard": [[{"text": "OK"}]]}));
        assert_eq!(take_keyboard("c1", 7).unwrap()["inline_keyboard"][0][0]["text"], "OK");
        assert!(take_keyboard("c1", 7).is_none());
    }
}
