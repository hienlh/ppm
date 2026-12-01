//! The Assistant's quiet hours (`shared/assistant-quiet-hours.ts` + `assistant-wake/wake-quiet-hours.ts`): whether the
//! window is on now, and when the current one ends. Start is inside the window, end is not; a window whose end is
//! earlier than its start runs past midnight; one that starts and ends at the same minute is empty.
use jiff::{tz::TimeZone, Timestamp};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Quiet {
    pub enabled: bool,
    pub start: String,
    pub end: String,
}

impl Quiet {
    /// The `quiet_hours` object of the assistant settings; a missing or odd one is off.
    pub fn from_settings(settings: &Value) -> Self {
        let q = &settings["quiet_hours"];
        Self {
            enabled: q["enabled"] == true,
            start: q["start"].as_str().unwrap_or("22:00").to_owned(),
            end: q["end"].as_str().unwrap_or("07:00").to_owned(),
        }
    }
}

/// `HH:MM` as minutes; anything else (including `24:00`) reads as midnight, like the pinned reader.
fn to_minutes(hhmm: &str) -> i64 {
    let b = hhmm.as_bytes();
    let ok = b.len() == 5
        && b[2] == b':'
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
        && (b[0] - b'0') * 10 + (b[1] - b'0') < 24
        && b[3] < b'6';
    if !ok {
        return 0;
    }
    i64::from((b[0] - b'0') * 10 + (b[1] - b'0')) * 60 + i64::from((b[3] - b'0') * 10 + (b[4] - b'0'))
}

fn zone(name: Option<&str>) -> TimeZone {
    name.and_then(|n| TimeZone::get(n).ok()).unwrap_or_else(TimeZone::system)
}

fn minutes_of_day(now_ms: i64, tz: &TimeZone) -> i64 {
    let z = Timestamp::from_millisecond(now_ms).unwrap_or_default().to_zoned(tz.clone());
    i64::from(z.hour()) * 60 + i64::from(z.minute())
}

pub fn in_quiet(now_ms: i64, quiet: &Quiet, zone_name: Option<&str>) -> bool {
    if !quiet.enabled {
        return false;
    }
    let (start, end) = (to_minutes(&quiet.start), to_minutes(&quiet.end));
    if start == end {
        return false;
    }
    let now = minutes_of_day(now_ms, &zone(zone_name));
    if start < end {
        now >= start && now < end
    } else {
        now >= start || now < end
    }
}

/// When the quiet window `now_ms` falls in began (ms, to the minute); `None` outside one.
pub fn window_start(now_ms: i64, quiet: &Quiet, zone_name: Option<&str>) -> Option<i64> {
    if !in_quiet(now_ms, quiet, zone_name) {
        return None;
    }
    let tz = zone(zone_name);
    let elapsed = (minutes_of_day(now_ms, &tz) - to_minutes(&quiet.start) + 1440).rem_euclid(1440);
    let minute_start = now_ms - now_ms.rem_euclid(60_000);
    Some(minute_start - elapsed * 60_000)
}

/// When the window `now_ms` falls in ends (ms, to the minute); `None` outside one. A clock change inside the window is
/// corrected once by reading the zone's own clock at the first guess, so the end lands on the wall-clock time set.
pub fn window_end(now_ms: i64, quiet: &Quiet, zone_name: Option<&str>) -> Option<i64> {
    if !in_quiet(now_ms, quiet, zone_name) {
        return None;
    }
    let tz = zone(zone_name);
    let end = to_minutes(&quiet.end);
    let mut left = (end - minutes_of_day(now_ms, &tz) + 1440).rem_euclid(1440);
    if left == 0 {
        left = 1440;
    }
    let guess = now_ms - now_ms.rem_euclid(60_000) + left * 60_000;
    let off = (minutes_of_day(guess, &tz) - end + 1440 + 720).rem_euclid(1440) - 720;
    Some(guess - off * 60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(start: &str, end: &str) -> Quiet {
        Quiet { enabled: true, start: start.into(), end: end.into() }
    }
    fn at(iso: &str) -> i64 {
        iso.parse::<Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn a_window_past_midnight_holds_both_sides_and_ends_at_the_set_time() {
        let w = q("22:00", "07:00");
        assert!(in_quiet(at("2026-12-01T23:30:00Z"), &w, Some("UTC")));
        assert!(in_quiet(at("2026-12-02T06:59:00Z"), &w, Some("UTC")));
        assert!(!in_quiet(at("2026-12-02T07:00:00Z"), &w, Some("UTC")));
        assert!(!in_quiet(at("2026-12-01T21:59:00Z"), &w, Some("UTC")));
        assert_eq!(window_end(at("2026-12-01T23:30:12Z"), &w, Some("UTC")), Some(at("2026-12-02T07:00:00Z")));
        assert_eq!(window_end(at("2026-12-02T03:00:00Z"), &w, Some("UTC")), Some(at("2026-12-02T07:00:00Z")));
        assert_eq!(window_end(at("2026-12-02T12:00:00Z"), &w, Some("UTC")), None);
    }

    #[test]
    fn off_empty_and_zone_shifted_windows() {
        let now = at("2026-12-01T15:00:00Z");
        assert!(!in_quiet(now, &Quiet { enabled: false, ..q("00:00", "23:00") }, Some("UTC")));
        assert!(!in_quiet(now, &q("10:00", "10:00"), Some("UTC")));
        // 15:00 UTC is 22:00 in Bangkok: the window has just begun there.
        assert!(in_quiet(now, &q("22:00", "07:00"), Some("Asia/Bangkok")));
        assert_eq!(window_end(now, &q("22:00", "07:00"), Some("Asia/Bangkok")), Some(at("2026-12-02T00:00:00Z")));
        // A bad time reads as midnight; a bad zone as the system's.
        assert_eq!(to_minutes("24:00"), 0);
        assert_eq!(to_minutes("7:00"), 0);
        assert_eq!(to_minutes("07:30"), 450);
    }

    #[test]
    fn settings_default_to_off() {
        assert!(!Quiet::from_settings(&serde_json::json!({})).enabled);
        let s = Quiet::from_settings(&serde_json::json!({"quiet_hours":{"enabled":true,"start":"01:00","end":"02:00"}}));
        assert_eq!((s.enabled, s.start.as_str(), s.end.as_str()), (true, "01:00", "02:00"));
    }
}
