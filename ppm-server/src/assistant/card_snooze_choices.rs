//! The times a card can be snoozed to, in the user's time zone (`assistant.timezone`): worked out here once for the web
//! menu, the phone sheet, the Telegram keyboard and the Assistant's tool, so every surface offers the same times.
//!
//! In menu order: 1 hour, 3 hours, this evening 19:00, tomorrow 09:00, Monday 09:00. A time less than half an hour away
//! is left out, and Monday when it is tomorrow. A card with a deadline (an approval or question that expires) also gets
//! "10 min before it expires" first, and every time after the deadline is marked.
use jiff::{civil::Weekday, tz::TimeZone, Timestamp, Zoned};

/// A choice nearer than this is not offered: it would be back before the user looked away.
pub const MIN_AHEAD_MS: i64 = 30 * 60_000;

/// How long before a card's deadline the "before it expires" choice rings.
pub const BEFORE_DEADLINE_MS: i64 = 10 * 60_000;

const HOUR_MS: i64 = 60 * 60_000;
const EVENING_HOUR: i8 = 19;
const MORNING_HOUR: i8 = 9;

#[derive(Debug, Clone, PartialEq)]
pub struct SnoozeChoice {
    /// `before_deadline`, `1h`, `3h`, `evening`, `tomorrow`, `monday`.
    pub id: &'static str,
    /// When the card comes back, ms.
    pub at: i64,
    /// "In 1 hour", "This evening"…
    pub label: String,
    /// The time as the user reads it: "16:30", "Fri 09:00", "Mon 28 Dec 09:00".
    pub detail: String,
    /// The card expires before `at`.
    pub after_deadline: bool,
}

impl SnoozeChoice {
    /// The choice as the routes and tools answer it.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"id": self.id, "at": self.at, "label": self.label, "detail": self.detail, "afterDeadline": self.after_deadline})
    }
}

/// The zone a name gives, else the machine's: a broken setting must not take the menu away.
pub fn zone_of(name: &str) -> TimeZone {
    TimeZone::get(name).unwrap_or_else(|_| TimeZone::system())
}

fn zoned(ms: i64, tz: &TimeZone) -> Zoned {
    Timestamp::from_millisecond(ms).unwrap_or_else(|_| Timestamp::now()).to_zoned(tz.clone())
}

/// A wall-clock time on `date` in `tz`, ms; `None` for a time a clock change skips.
fn at_clock(date: jiff::civil::Date, hour: i8, tz: &TimeZone) -> Option<i64> {
    date.at(hour, 0, 0, 0).to_zoned(tz.clone()).ok().map(|z| z.timestamp().as_millisecond())
}

/// How a time reads beside its choice: the clock today, the weekday and clock tomorrow, the full day further out.
pub fn detail_of(at: i64, now: i64, tz: &TimeZone) -> String {
    let (then, today) = (zoned(at, tz), zoned(now, tz).date());
    let clock = then.strftime("%H:%M").to_string();
    if then.date() == today {
        clock
    } else if today.tomorrow().ok() == Some(then.date()) {
        format!("{} {clock}", then.strftime("%a"))
    } else {
        format!("{} {} {} {clock}", then.strftime("%a"), then.day(), then.strftime("%b"))
    }
}

/// The choices offered at `now` in `zone`, in menu order. `expires_at` is the card's deadline (`payload.expiresAt`).
pub fn choices(now: i64, zone: &str, expires_at: Option<i64>) -> Vec<SnoozeChoice> {
    let tz = zone_of(zone);
    let today = zoned(now, &tz).date();
    let tomorrow = today.tomorrow().ok();
    let mut times: Vec<(&'static str, &'static str, Option<i64>)> = vec![
        ("1h", "In 1 hour", Some(now + HOUR_MS)),
        ("3h", "In 3 hours", Some(now + 3 * HOUR_MS)),
        ("evening", "This evening", at_clock(today, EVENING_HOUR, &tz)),
        ("tomorrow", "Tomorrow morning", tomorrow.and_then(|d| at_clock(d, MORNING_HOUR, &tz))),
    ];
    let monday = today.nth_weekday(1, Weekday::Monday).ok().and_then(|d| at_clock(d, MORNING_HOUR, &tz));
    if monday != times[3].2 {
        times.push(("monday", "Monday morning", monday));
    }
    let mut out: Vec<SnoozeChoice> = times
        .into_iter()
        .filter_map(|(id, label, at)| Some((id, label, at?)))
        .filter(|(_, _, at)| *at >= now + MIN_AHEAD_MS)
        .map(|(id, label, at)| SnoozeChoice {
            id,
            at,
            label: label.to_owned(),
            detail: detail_of(at, now, &tz),
            after_deadline: expires_at.is_some_and(|e| at > e),
        })
        .collect();
    // A reminder just before the deadline is worth offering only when some choice would come after it.
    if let Some(expires) = expires_at.filter(|_| out.iter().any(|c| c.after_deadline)) {
        let at = expires - BEFORE_DEADLINE_MS;
        if at >= now + super::card_snooze::MIN_SNOOZE_MS {
            out.insert(0, SnoozeChoice {
                id: "before_deadline",
                at,
                label: "10 min before it expires".into(),
                detail: detail_of(at, now, &tz),
                after_deadline: false,
            });
        }
    }
    out
}

/// The time a choice id names at `now`, when that choice is offered now.
pub fn resolve(id: &str, now: i64, zone: &str, expires_at: Option<i64>) -> Option<i64> {
    choices(now, zone, expires_at).into_iter().find(|c| c.id == id).map(|c| c.at)
}
