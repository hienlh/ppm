//! How old a thing the Assistant reads is, said plainly (ppm/404).
//!
//! The Assistant lives in one long conversation that is compacted every few days. Without a clock it cannot tell that a
//! report it read ("the Mac is out of battery", "the machine is short of memory") is many hours old, and it repeats it as
//! current. So every Assistant turn carries a `Now:` line, the news PPM wakes it with says how long ago each thing
//! happened, and notebook lines carry their date and age in days.
use super::card_notes::text::answer_time_text;
use regex::Regex;
use std::sync::LazyLock;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// "just now", "12 min ago", "3 h 20 min ago" (under 10 h), "14 h ago", "3 days ago"; "in the future" for a clock skew.
pub(crate) fn age(now_ms: i64, at_ms: i64) -> String {
    let d = now_ms - at_ms;
    if d < -MINUTE {
        return "in the future".to_owned();
    }
    let d = d.max(0);
    if d < MINUTE {
        "just now".to_owned()
    } else if d < HOUR {
        format!("{} min ago", d / MINUTE)
    } else if d < 10 * HOUR {
        let (h, m) = (d / HOUR, (d % HOUR) / MINUTE);
        if m == 0 { format!("{h} h ago") } else { format!("{h} h {m} min ago") }
    } else if d < 2 * DAY {
        format!("{} h ago", d / HOUR)
    } else {
        format!("{} days ago", d / DAY)
    }
}

/// An age in whole days only ("today", "1 day ago", "5 days ago"): for entries PPM sends again only when their text
/// changes, so the age moves at most once a day and does not resend the entry every turn.
pub(crate) fn age_in_days(now_ms: i64, at_ms: i64) -> String {
    match (now_ms - at_ms).max(0) / DAY {
        0 => "today".to_owned(),
        1 => "1 day ago".to_owned(),
        n => format!("{n} days ago"),
    }
}

/// The line every Assistant turn starts its context with.
pub(crate) fn now_entry(now_ms: i64, zone: Option<&str>) -> String {
    format!(
        "Now: {}. What you read in this conversation was true when it was said, not necessarily now: a machine, free memory, a chat, a card or a task may have changed since. Say how old such a thing is, or check it, before you state it as current.",
        answer_time_text(now_ms, zone)
    )
}

static AT_ISO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bat (\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{3})?Z)").unwrap());

/// Adds the age after every "at <ISO time>" PPM wrote in a wake-news entry: "at 2026-12-19T03:36:03.000Z (9 h ago)".
pub(crate) fn with_ages(text: &str, now_ms: i64) -> String {
    AT_ISO
        .replace_all(text, |c: &regex::Captures| match c[1].parse::<jiff::Timestamp>() {
            Ok(ts) => format!("at {} ({})", &c[1], age(now_ms, ts.as_millisecond())),
            Err(_) => c[0].to_owned(),
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_797_694_563_000; // 2026-12-19T15:36:03Z

    #[test]
    fn ages_read_plainly_at_each_scale() {
        assert_eq!(age(NOW, NOW - 20_000), "just now");
        assert_eq!(age(NOW, NOW - 12 * MINUTE), "12 min ago");
        assert_eq!(age(NOW, NOW - 3 * HOUR - 20 * MINUTE), "3 h 20 min ago");
        assert_eq!(age(NOW, NOW - 9 * HOUR), "9 h ago");
        assert_eq!(age(NOW, NOW - 14 * HOUR - 5 * MINUTE), "14 h ago");
        assert_eq!(age(NOW, NOW - 3 * DAY - HOUR), "3 days ago");
        assert_eq!(age(NOW, NOW + 5 * MINUTE), "in the future");
        assert_eq!(age(NOW, NOW + 30_000), "just now");
    }

    #[test]
    fn day_ages_move_once_a_day() {
        assert_eq!(age_in_days(NOW, NOW - 23 * HOUR), "today");
        assert_eq!(age_in_days(NOW, NOW - 25 * HOUR), "1 day ago");
        assert_eq!(age_in_days(NOW, NOW - 11 * DAY), "11 days ago");
    }

    #[test]
    fn the_now_line_names_the_users_clock_and_the_exact_time() {
        let line = now_entry(NOW, Some("Asia/Saigon"));
        assert!(line.starts_with("Now: 22:36 19 Dec (Asia/Saigon) = 2026-12-19T15:36:03.000Z."), "{line}");
        assert!(line.contains("check it, before you state it as current"));
    }

    #[test]
    fn wake_news_times_get_their_age_and_other_text_is_untouched() {
        let text = "- Chat \"Build\": waiting (project \"demo\", at 2026-12-19T06:36:03.000Z)\n  Details: \"the Mac is back\"";
        let aged = with_ages(text, NOW);
        assert!(aged.contains("at 2026-12-19T06:36:03.000Z (9 h ago))"), "{aged}");
        assert!(aged.ends_with("Details: \"the Mac is back\""));
        assert_eq!(with_ages("no times here", NOW), "no times here");
    }
}
