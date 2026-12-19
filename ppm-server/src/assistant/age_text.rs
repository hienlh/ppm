//! How old a thing the Assistant reads is, said plainly (ppm/404).
//!
//! The Assistant lives in one long conversation that is compacted every few days. Without a clock it cannot tell that a
//! report it read ("the Mac is out of battery", "the machine is short of memory") is many hours old, and it repeats it as
//! current. So every Assistant turn carries a `Now:` line, the news PPM wakes it with says how long ago each thing
//! happened, and notebook lines carry their date and age in calendar days of the user's zone.
//! What to do with the clock is said once, in the Assistant's instructions (`instructions/notebook.md`), not on every turn.
use jiff::{civil::Date, tz::TimeZone, Timestamp};
use regex::Regex;
use std::sync::LazyLock;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// The user's zone from the Assistant settings, and the name to print for it. A missing, empty or unknown zone is the
/// computer's own zone, the one quiet hours, the morning digest and card times already fall back to, printed under its
/// real name: every Assistant clock agrees, and the time printed and its label always match.
pub(crate) fn user_zone(zone: Option<&str>) -> (TimeZone, String) {
    match zone.filter(|z| !z.is_empty()).and_then(|z| TimeZone::get(z).ok().map(|tz| (tz, z.to_owned()))) {
        Some(found) => found,
        None => system_zone(),
    }
}

/// The computer's zone and its IANA name ("this computer's zone" when the system gives it no name).
pub(crate) fn system_zone() -> (TimeZone, String) {
    let tz = TimeZone::system();
    let label = tz.iana_name().map(str::to_owned).unwrap_or_else(|| "this computer's zone".to_owned());
    (tz, label)
}

fn local_date(at_ms: i64, tz: &TimeZone) -> Date {
    Timestamp::from_millisecond(at_ms).unwrap_or(Timestamp::UNIX_EPOCH).to_zoned(tz.clone()).date()
}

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

/// A notebook line's date and age in calendar days of the user's zone: "2026-12-19 (today)", "(yesterday)",
/// "(5 days ago)". Every line changes at the same moment, local midnight, so the snapshotted notebook entry is sent
/// again at most once a day.
pub(crate) fn date_and_day_age(now_ms: i64, at_ms: i64, tz: &TimeZone) -> String {
    let (then, today) = (local_date(at_ms, tz), local_date(now_ms, tz));
    let days = then.until(today).map(|s| s.get_days() as i64).unwrap_or(0).max(0);
    let age = match days {
        0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        n => format!("{n} days ago"),
    };
    format!("{then} ({age})")
}

/// The local time and UTC offset of `ts` in `tz`: "Sat 19 Dec 2026 15:36", "+00:00".
fn clock_parts(ts: Timestamp, tz: TimeZone) -> (String, String) {
    let local = ts.to_zoned(tz);
    (local.strftime("%a %d %b %Y %H:%M").to_string(), local.strftime("%:z").to_string())
}

fn clock_in((time, offset): &(String, String), label: &str) -> String {
    format!("{time} ({label}, UTC{offset})")
}

/// The clock line every Assistant turn ends its context with, in the user's zone and, when one is set and differs, a
/// second zone beside it: "Now: Sat 19 Dec 2026 15:36 (Europe/London, UTC+00:00) · Sat 19 Dec 2026 22:36 (Asia/Saigon,
/// UTC+07:00) = 2026-12-19T15:36:03Z." Each zone carries its own label and offset, so daylight saving shows.
pub(crate) fn now_entry(now_ms: i64, zone: Option<&str>, second_zone: Option<&str>) -> String {
    let ts = Timestamp::from_millisecond(now_ms).unwrap_or(Timestamp::UNIX_EPOCH);
    let (tz, label) = user_zone(zone);
    let first = clock_parts(ts, tz);
    let mut line = format!("Now: {}", clock_in(&first, &label));
    // A second clock that reads exactly like the first (the same zone, or an alias such as Asia/Ho_Chi_Minh beside
    // Asia/Saigon) adds nothing and is left out.
    let second = second_zone.filter(|z| !z.is_empty()).and_then(|z| TimeZone::get(z).ok().map(|tz| (clock_parts(ts, tz), z.to_owned())));
    if let Some((clock2, label2)) = second.filter(|(c, _)| *c != first) {
        line.push_str(&format!(" · {}", clock_in(&clock2, &label2)));
    }
    format!("{line} = {}.", ts.strftime("%Y-%m-%dT%H:%M:%SZ"))
}

static AT_ISO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(at) (\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{3})?Z)").unwrap());

/// Adds the age after every "at <ISO time>" PPM wrote in a wake-news entry ("At" in restart news too):
/// "at 2026-12-19T03:36:03.000Z (9 h ago)".
pub(crate) fn with_ages(text: &str, now_ms: i64) -> String {
    AT_ISO
        .replace_all(text, |c: &regex::Captures| match c[2].parse::<Timestamp>() {
            Ok(ts) => format!("{} {} ({})", &c[1], &c[2], age(now_ms, ts.as_millisecond())),
            Err(_) => c[0].to_owned(),
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_797_694_563_000; // 2026-12-19T15:36:03Z = 22:36 in Asia/Saigon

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
    fn notebook_ages_are_calendar_days_of_the_users_zone() {
        let (saigon, _) = user_zone(Some("Asia/Saigon"));
        // 23 h earlier is 23:36 the day before in Saigon: yesterday, with that local date, never "today" beside it.
        assert_eq!(date_and_day_age(NOW, NOW - 23 * HOUR, &saigon), "2026-12-18 (yesterday)");
        // 22 h earlier is 00:36 the same Saigon day.
        assert_eq!(date_and_day_age(NOW, NOW - 22 * HOUR, &saigon), "2026-12-19 (today)");
        assert_eq!(date_and_day_age(NOW, NOW - 11 * DAY, &saigon), "2026-12-08 (11 days ago)");
        // Two notes written at different hours of the same day carry the same age: the entry changes once, at midnight.
        assert_eq!(
            date_and_day_age(NOW, NOW - 2 * DAY - HOUR, &saigon).split(' ').nth(1),
            date_and_day_age(NOW, NOW - 2 * DAY - 20 * HOUR, &saigon).split(' ').nth(1)
        );
    }

    #[test]
    fn the_now_line_labels_the_zone_it_prints_and_its_offset() {
        assert_eq!(now_entry(NOW, Some("Asia/Saigon"), None), "Now: Sat 19 Dec 2026 22:36 (Asia/Saigon, UTC+07:00) = 2026-12-19T15:36:03Z.");
        assert_eq!(now_entry(NOW, Some("Europe/London"), None), "Now: Sat 19 Dec 2026 15:36 (Europe/London, UTC+00:00) = 2026-12-19T15:36:03Z.");
        // No zone, an empty one or an unknown one: the computer's zone, under its own name (never under a UTC label it
        // is not), the same fallback quiet hours and the digest use.
        let (sys, sys_label) = system_zone();
        let ts = Timestamp::from_millisecond(NOW).unwrap();
        let want = format!("Now: {} = 2026-12-19T15:36:03Z.", clock_in(&clock_parts(ts, sys), &sys_label));
        for zone in [None, Some(""), Some("Not/AZone")] {
            assert_eq!(now_entry(NOW, zone, None), want);
        }
    }

    #[test]
    fn a_second_zone_is_shown_beside_the_first_with_its_own_offset() {
        assert_eq!(
            now_entry(NOW, Some("Europe/London"), Some("Asia/Saigon")),
            "Now: Sat 19 Dec 2026 15:36 (Europe/London, UTC+00:00) · Sat 19 Dec 2026 22:36 (Asia/Saigon, UTC+07:00) = 2026-12-19T15:36:03Z."
        );
        // The day boundary: 20:30 in London is already Sunday 03:30 in Saigon.
        let late = NOW + 4 * HOUR + 54 * MINUTE - 3_000; // 2026-12-19T20:30:00Z
        assert_eq!(
            now_entry(late, Some("Europe/London"), Some("Asia/Saigon")),
            "Now: Sat 19 Dec 2026 20:30 (Europe/London, UTC+00:00) · Sun 20 Dec 2026 03:30 (Asia/Saigon, UTC+07:00) = 2026-12-19T20:30:00Z."
        );
        // No second clock when it is unset, empty, unknown, the same zone or an alias of it.
        assert_eq!(
            now_entry(NOW, Some("Asia/Saigon"), Some("Asia/Ho_Chi_Minh")),
            "Now: Sat 19 Dec 2026 22:36 (Asia/Saigon, UTC+07:00) = 2026-12-19T15:36:03Z."
        );
        for second in [None, Some(""), Some("Not/AZone"), Some("Europe/London")] {
            assert_eq!(now_entry(NOW, Some("Europe/London"), second), "Now: Sat 19 Dec 2026 15:36 (Europe/London, UTC+00:00) = 2026-12-19T15:36:03Z.");
        }
    }

    #[test]
    fn london_daylight_saving_shows_in_the_offset() {
        // London moves to BST at 01:00 UTC on Sunday 28 March 2027.
        let before = 1_806_192_800_000; // 2027-03-28T00:13:20Z
        let after = before + HOUR; // 2027-03-28T01:13:20Z
        assert_eq!(
            now_entry(before, Some("Europe/London"), Some("Asia/Saigon")),
            "Now: Sun 28 Mar 2027 00:13 (Europe/London, UTC+00:00) · Sun 28 Mar 2027 07:13 (Asia/Saigon, UTC+07:00) = 2027-03-28T00:13:20Z."
        );
        assert_eq!(
            now_entry(after, Some("Europe/London"), Some("Asia/Saigon")),
            "Now: Sun 28 Mar 2027 02:13 (Europe/London, UTC+01:00) · Sun 28 Mar 2027 08:13 (Asia/Saigon, UTC+07:00) = 2027-03-28T01:13:20Z."
        );
    }

    #[test]
    fn wake_news_times_get_their_age_and_other_text_is_untouched() {
        let text = "- Chat \"Build\": waiting (project \"demo\", at 2026-12-19T06:36:03.000Z)\n  Details: \"the Mac is back\"";
        let aged = with_ages(text, NOW);
        assert!(aged.contains("at 2026-12-19T06:36:03.000Z (9 h ago))"), "{aged}");
        assert!(aged.ends_with("Details: \"the Mac is back\""));
        assert_eq!(with_ages("no times here", NOW), "no times here");
        // Restart news writes "At <iso>".
        assert_eq!(with_ages("At 2026-12-19T13:36:03.000Z the server stopped.", NOW), "At 2026-12-19T13:36:03.000Z (2 h ago) the server stopped.");
    }

    #[test]
    fn rendered_wake_news_carries_ages_as_sent() {
        let news = serde_json::json!({"kind":"memory_wait","key":"k","project":"demo","sessionId":"s","at":NOW - 52 * MINUTE,"text":"t"});
        let sent = with_ages(&super::super::wake_context::render(&[], &[news]).unwrap(), NOW);
        assert!(sent.contains("at 2026-12-19T14:44:03.000Z (52 min ago)"), "{sent}");
    }
}
