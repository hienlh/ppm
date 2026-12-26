//! Per-account usage caps: a 5-hour, a weekly and (Claude) a Fable weekly ceiling, in whole percent, that PPM will not
//! spend an account past. Meant for accounts borrowed from someone else, who still needs what is left of them.
//!
//! The caps live in the account's own record (`usageCaps`, like Codex's `dailyGuardEnabled`); a missing value is 100,
//! and a cap of 100 changes nothing — the router's own 95 % / 100 % rules still apply. Below 100 an account at its cap
//! is left out of every pick (new chats, the next turn of a chat on it, retries, one-shots, a manual switch), and a
//! chat already on it moves at its next turn, never during one.
//!
//! A reading can be minutes old (the sweep runs every 5 minutes, longer under a 429), and a turn started now spends
//! before PPM sees it. So for a cap below 100 the decision is made on a projection: the last reading plus the recent
//! rate of rise over the reading's age and one more sweep interval. When only the projection crosses the cap
//! (`early`), the caller re-reads that one account before refusing (`reread_once`).
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};

/// One sweep interval: how long a turn started now runs before PPM would see its effect.
const LOOK_AHEAD_MIN: f64 = 5.0;
/// Readings this far back may give the rate.
const RATE_SPAN_MS: i64 = 60 * 60_000;
/// Two readings closer than this give no rate (noise).
const RATE_MIN_GAP_MS: i64 = 2 * 60_000;
/// With no rate, a reading older than this is padded by `FLAT_MARGIN` points.
const FLAT_MARGIN_AFTER_MIN: f64 = 10.0;
const FLAT_MARGIN: f64 = 3.0;
/// A rate is not carried over a reading older than this: past it (reads failing, a 429 cooldown) the flat margin
/// applies instead, so a busy hour cannot project an idle account over its cap for ever.
const RATE_MAX_AGE_MIN: f64 = 30.0;
/// A reset time this close to another names the same window.
const SAME_WINDOW_MS: i64 = 90_000;
/// How often one account may be re-read because it sits near its cap.
const REREAD_GAP: std::time::Duration = std::time::Duration::from_secs(60);
/// A reading older than this is worth re-reading before an early refusal.
const REREAD_AFTER_MS: i64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Window {
    Session,
    Weekly,
    Fable,
    /// Weekly use gained since 00:00 local time, in points of the week.
    DailyWeek,
    /// Use of 5-hour windows added up since 00:00 local time, in points of one window (so it may pass 100).
    Daily5h,
    /// The Daily guard's pacing (a fifth of the week per weekday), when it holds the account back.
    Pacing,
}

impl Window {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Window::Session => "session",
            Window::Weekly => "weekly",
            Window::Fable => "fable",
            Window::DailyWeek => "dailyWeek",
            Window::Daily5h => "daily5h",
            Window::Pacing => "dailyGuard",
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Window::Session => "5-hour",
            Window::Weekly => "weekly",
            Window::Fable => "Fable weekly",
            Window::DailyWeek => "daily (share of the week)",
            Window::Daily5h => "daily (5-hour windows)",
            Window::Pacing => "Daily guard",
        }
    }
}

/// An account's caps, whole percent. The three windows read 100 when unset; `daily_week` too. `daily_5h` is `None` when
/// unset, because 100 is a cap that means something there (one window's worth in a day).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Caps {
    pub session: u8,
    pub weekly: u8,
    pub fable: u8,
    pub daily_week: u8,
    pub daily_5h: Option<u16>,
}

/// The most a `daily5h` cap may be: ten windows' worth of a day.
pub(crate) const DAILY_5H_MAX: u64 = 1000;

impl Caps {
    pub(crate) fn of(record: &Value) -> Caps {
        Caps::of_caps(&record["usageCaps"])
    }
    /// From a `usageCaps` object (an account's own, or one Antigravity model group's).
    pub(crate) fn of_caps(caps: &Value) -> Caps {
        let get = |k: &str| caps[k].as_u64().filter(|v| (1..=100).contains(v)).map_or(100, |v| v as u8);
        let daily_5h = caps["daily5h"].as_u64().filter(|v| (1..=DAILY_5H_MAX).contains(v)).map(|v| v as u16);
        Caps { session: get("session"), weekly: get("weekly"), fable: get("fable"), daily_week: get("dailyWeek"), daily_5h }
    }
    /// The cap of window `w` in percent, `None` when that window has none.
    pub(crate) fn limit(&self, w: Window) -> Option<u16> {
        let below = |v: u8| (v < 100).then_some(u16::from(v));
        match w {
            Window::Session => below(self.session),
            Window::Weekly => below(self.weekly),
            Window::Fable => below(self.fable),
            Window::DailyWeek => below(self.daily_week),
            Window::Daily5h => self.daily_5h,
            Window::Pacing => None,
        }
    }
    /// Any cap set: only then is the account checked at all.
    pub(crate) fn any(&self) -> bool {
        [Window::Session, Window::Weekly, Window::Fable, Window::DailyWeek, Window::Daily5h].iter().any(|w| self.limit(*w).is_some())
    }
    /// Whether one of the two daily caps is set (the day's readings are loaded only then).
    pub(crate) fn any_daily(&self) -> bool {
        self.daily_week < 100 || self.daily_5h.is_some()
    }
}

/// Merges `patch` (`{"session": 95, "weekly": null, "dailyWeek": 20, "daily5h": 150}`) into `record["usageCaps"]`.
/// `null` puts a window back to unset. Codex has no Fable window (`fable_allowed`). The three windows and `dailyWeek`
/// take 1–100 and store nothing for 100; `daily5h` takes 1–1000 and stores 100 too (it is a cap, not "off").
pub(crate) fn apply_patch(record: &mut Value, patch: &Value, fable_allowed: bool) -> Result<(), String> {
    let Some(map) = patch.as_object() else {
        return Err("usageCaps must be an object".into());
    };
    let mut caps = record["usageCaps"].as_object().cloned().unwrap_or_default();
    patch_caps(&mut caps, map, fable_allowed)?;
    if caps.is_empty() {
        if let Some(o) = record.as_object_mut() {
            o.remove("usageCaps");
        }
    } else {
        record["usageCaps"] = Value::Object(caps);
    }
    Ok(())
}

/// The merge of `apply_patch` on one caps object (an account's, or one Antigravity model group's).
pub(crate) fn patch_caps(caps: &mut serde_json::Map<String, Value>, patch: &serde_json::Map<String, Value>, fable_allowed: bool) -> Result<(), String> {
    for (k, v) in patch {
        if !matches!(k.as_str(), "session" | "weekly" | "dailyWeek" | "daily5h") && !(fable_allowed && k == "fable") {
            return Err(format!("usageCaps.{k} is not a cap this account has"));
        }
        if v.is_null() {
            caps.remove(k);
            continue;
        }
        let max = if k == "daily5h" { DAILY_5H_MAX } else { 100 };
        let Some(n) = v.as_u64().filter(|n| (1..=max).contains(n)) else {
            return Err(format!("usageCaps.{k} must be a whole number from 1 to {max}"));
        };
        if n == 100 && k != "daily5h" {
            caps.remove(k);
        } else {
            caps.insert(k.clone(), json!(n));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Bucket {
    /// 0–1.
    pub util: f64,
    pub resets_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sample {
    pub at_ms: i64,
    pub session: Option<Bucket>,
    pub weekly: Option<Bucket>,
    pub fable: Option<Bucket>,
}

impl Sample {
    fn bucket(&self, w: Window) -> Option<Bucket> {
        match w {
            Window::Session => self.session,
            Window::Weekly => self.weekly,
            Window::Fable => self.fable,
            Window::DailyWeek | Window::Daily5h | Window::Pacing => None,
        }
    }
}

fn parse_ms(text: &str) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(t.timestamp_millis());
    }
    // SQLite's `CURRENT_TIMESTAMP` / `datetime('now')`: UTC with no zone.
    chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").ok().map(|t| t.and_utc().timestamp_millis())
}

fn bucket_of(v: &Value) -> Option<Bucket> {
    let util = v["utilization"].as_f64()?;
    Some(Bucket { util, resets_ms: v["resetsAt"].as_str().and_then(parse_ms) })
}

/// A stored reading (`session`, `weekly`, `weeklyScoped[]`) taken at `at_ms`.
pub(crate) fn sample_of(usage: &Value, at_ms: i64) -> Sample {
    let fable = usage["weeklyScoped"]
        .as_array()
        .and_then(|b| b.iter().find(|b| b["label"].as_str().is_some_and(|l| l.eq_ignore_ascii_case("fable"))))
        .and_then(bucket_of);
    Sample { at_ms, session: bucket_of(&usage["session"]), weekly: bucket_of(&usage["weekly"]), fable }
}

/// Why an account is held back.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CapBlock {
    pub window: Window,
    pub cap: u16,
    /// Percent, as last read.
    pub used: f64,
    /// Percent, projected to the next reading.
    pub projected: f64,
    /// Percentage points per minute, when two readings gave one.
    pub rate: Option<f64>,
    /// Minutes since the reading.
    pub age_min: f64,
    pub resets_ms: Option<i64>,
    /// Only the projection crossed the cap, not the reading itself.
    pub early: bool,
    /// The Daily guard's verdict when that is what holds the account (`window` is `Pacing`).
    pub pacing: Option<super::daily_guard::DailyGuardState>,
}

/// The rate of rise of window `w`, in points per minute, from the oldest reading of the same window within the last
/// hour that is at least 2 minutes older than `newest`. Never negative: a 5-hour window falls as old use drops out.
fn rate(w: Window, newest: &Sample, history: &[Sample]) -> Option<f64> {
    let now_b = newest.bucket(w)?;
    let same = |b: &Bucket| match (b.resets_ms, now_b.resets_ms) {
        (Some(a), Some(c)) => (a - c).abs() <= SAME_WINDOW_MS,
        (None, None) => true,
        _ => false,
    };
    let older = history
        .iter()
        .filter(|s| s.at_ms <= newest.at_ms - RATE_MIN_GAP_MS && s.at_ms >= newest.at_ms - RATE_SPAN_MS)
        .filter_map(|s| s.bucket(w).filter(same).map(|b| (s.at_ms, b)))
        .min_by_key(|(at, _)| *at)?;
    let minutes = (newest.at_ms - older.0) as f64 / 60_000.0;
    Some(((now_b.util - older.1.util) * 100.0 / minutes).max(0.0))
}

/// The block of one window (`w`) whose use is `used` percent now, rising `rate` points a minute, read `age_min`
/// minutes ago; `None` while it is under `cap` and no projection crosses it.
fn make_block(w: Window, cap: u16, used: f64, r: Option<f64>, age_min: f64, resets_ms: Option<i64>) -> Option<CapBlock> {
    let cap_f = f64::from(cap);
    let projected = match r {
        Some(r) if age_min <= RATE_MAX_AGE_MIN => used + r * (age_min + LOOK_AHEAD_MIN),
        _ if age_min > FLAT_MARGIN_AFTER_MIN => used + FLAT_MARGIN,
        _ => used,
    };
    // Whole percent, as the bars show it: 94.6 % reads as 95 and is at a 95 cap.
    let reached = used.round() >= cap_f;
    if !reached && projected < cap_f {
        return None;
    }
    Some(CapBlock { window: w, cap, used, projected, rate: r, age_min, resets_ms, early: !reached, pacing: None })
}

fn window_block(w: Window, cap: u16, newest: &Sample, history: &[Sample], now_ms: i64) -> Option<CapBlock> {
    let b = newest.bucket(w)?;
    // A window that has reset since the reading is empty until it is read again.
    if b.resets_ms.is_some_and(|r| r <= now_ms) {
        return None;
    }
    let age_min = ((now_ms - newest.at_ms).max(0)) as f64 / 60_000.0;
    make_block(w, cap, b.util * 100.0, rate(w, newest, history), age_min, b.resets_ms)
}

// ---- The two daily caps ------------------------------------------------------------------------------------------

/// The readings of today (since 00:00 local time) and, for a source that stores every reading, the last one before it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Day {
    /// Oldest first.
    pub today: Vec<Sample>,
    /// The last reading before 00:00 (Claude only: its rows are one per reading, so it is where the day starts). A
    /// snapshot row can stretch across midnight when nothing changed, so for Codex and Antigravity the first row of
    /// today is the start instead, which can only under-count.
    pub before: Option<Sample>,
    /// The next 00:00, when the day's caps open again.
    pub ends_ms: i64,
}

/// `[start, end)` of the local day holding `now_ms`.
pub(crate) fn day_bounds(now_ms: i64) -> (i64, i64) {
    day_bounds_in(now_ms, &chrono::Local)
}

pub(crate) fn day_bounds_in<Tz: chrono::TimeZone>(now_ms: i64, tz: &Tz) -> (i64, i64) {
    let day = chrono::DateTime::from_timestamp_millis(now_ms).unwrap_or_default().with_timezone(tz).date_naive();
    (midnight_in(day, tz), midnight_in(day.succ_opt().unwrap_or(day), tz))
}

/// The instant local date `d` begins. A midnight that does not exist (a clock that skips it) is the first moment after
/// the gap.
pub(crate) fn midnight_in<Tz: chrono::TimeZone>(d: chrono::NaiveDate, tz: &Tz) -> i64 {
    let mut t = d.and_hms_opt(0, 0, 0).unwrap_or_default();
    for _ in 0..180 {
        if let Some(at) = tz.from_local_datetime(&t).earliest() {
            return at.timestamp_millis();
        }
        t += chrono::Duration::minutes(1);
    }
    d.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc().timestamp_millis()
}

fn same_window(a: Option<i64>, b: Option<i64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() <= SAME_WINDOW_MS,
        // A missing reset time is "not known", never "a new window".
        _ => true,
    }
}

/// The reading a day's count starts from. Claude's last reading before 00:00 — but only when it is of the same window
/// as the day's first reading: an old one (a run of failed reads before midnight) from a window that has since reset
/// would make the day own what was used before 00:00. Otherwise the day's first reading, which can only under-count.
fn day_start(day: &Day, pick: fn(&Sample) -> Option<Bucket>) -> Option<Bucket> {
    let first = day.today.first().and_then(pick);
    match (day.before.as_ref().and_then(pick), first) {
        (Some(before), Some(first)) if !same_window(before.resets_ms, first.resets_ms) => Some(first),
        (Some(before), _) => Some(before),
        (None, first) => first,
    }
}

/// Points of the week used since 00:00: the weekly figure now minus the one the day started on. A week that reset during
/// the day started it empty.
pub(crate) fn daily_week_used(day: &Day) -> Option<f64> {
    let now = day.today.last()?.weekly?;
    let base = day_start(day, |s| s.weekly)?;
    let start = if same_window(base.resets_ms, now.resets_ms) { base.util } else { 0.0 };
    Some(((now.util - start) * 100.0).max(0.0))
}

/// Points of 5-hour windows used since 00:00, summed over the day's readings. Inside one window only a rise above the
/// highest figure already seen counts (two readings of one window can round differently, so a dip then a recovery is
/// not use); a new window (its reset time moved) counts from empty.
pub(crate) fn daily_5h_used(day: &Day) -> Option<f64> {
    let seed = day_start(day, |s| s.session)?;
    let (mut high, mut resets, mut total) = (seed.util, seed.resets_ms, 0.0);
    for b in day.today.iter().filter_map(|s| s.session) {
        if same_window(resets, b.resets_ms) {
            total += (b.util - high).max(0.0);
            high = high.max(b.util);
            resets = resets.or(b.resets_ms);
        } else {
            total += b.util;
            high = b.util;
            resets = b.resets_ms;
        }
    }
    Some(total * 100.0)
}

fn daily_used(w: Window, day: &Day) -> Option<f64> {
    match w {
        Window::DailyWeek => daily_week_used(day),
        Window::Daily5h => daily_5h_used(day),
        _ => None,
    }
}

fn daily_block(w: Window, cap: u16, day: &Day, newest: &Sample, history: &[Sample], now_ms: i64) -> Option<CapBlock> {
    let used = daily_used(w, day)?;
    let from = if w == Window::DailyWeek { Window::Weekly } else { Window::Session };
    let age_min = ((now_ms - newest.at_ms).max(0)) as f64 / 60_000.0;
    make_block(w, cap, used, rate(from, newest, history), age_min, Some(day.ends_ms))
}

/// What holds the account back, if anything: of the windows over their cap, the one that resets last (the account
/// is free only once every one of them is), a window whose reading has reached its cap named before one that is only
/// projected to. The Fable window counts only for a Fable turn.
pub(crate) fn verdict(caps: &Caps, newest: Option<&Sample>, history: &[Sample], now_ms: i64, fable_turn: bool) -> Option<CapBlock> {
    verdict_day(caps, newest, history, None, now_ms, fable_turn)
}

/// `verdict` with the day's readings, for the two daily caps (without them those are not checked).
pub(crate) fn verdict_day(caps: &Caps, newest: Option<&Sample>, history: &[Sample], day: Option<&Day>, now_ms: i64, fable_turn: bool) -> Option<CapBlock> {
    let newest = newest?;
    if !caps.any() {
        return None;
    }
    let windows: &[Window] = if fable_turn { &[Window::Session, Window::Weekly, Window::Fable] } else { &[Window::Session, Window::Weekly] };
    let mut blocks: Vec<CapBlock> =
        windows.iter().filter_map(|w| caps.limit(*w).and_then(|cap| window_block(*w, cap, newest, history, now_ms))).collect();
    if let Some(day) = day {
        let today = day.today.last().unwrap_or(newest);
        for w in [Window::DailyWeek, Window::Daily5h] {
            if let Some(cap) = caps.limit(w) {
                blocks.extend(daily_block(w, cap, day, today, history, now_ms));
            }
        }
    }
    blocks.into_iter().max_by_key(|b| (!b.early, b.resets_ms.unwrap_or(i64::MAX)))
}

/// "back 21:40" / "back Mon 07:00", in the server's local time.
fn back_at(resets_ms: Option<i64>, now_ms: i64) -> Option<String> {
    use chrono::TimeZone;
    let at = chrono::Local.timestamp_millis_opt(resets_ms?).single()?;
    Some(if resets_ms? - now_ms < 20 * 3_600_000 { at.format("%H:%M").to_string() } else { at.format("%a %H:%M").to_string() })
}

/// One account's line: "Lan: weekly cap 95% (96% used, back Mon 07:00)".
pub(crate) fn describe(label: &str, b: &CapBlock, now_ms: i64) -> String {
    if let Some(p) = &b.pacing {
        let mut text = format!("{label}: {}", super::daily_guard::message(p));
        if let Some(back) = back_at(b.resets_ms, now_ms) {
            text.push_str(&format!(" Back {back}."));
        }
        return text;
    }
    let mut parts = vec![format!("{}% used", b.used.round())];
    if b.early {
        match b.rate {
            Some(r) => parts.push(format!("rising {r:.1}%/min, held back early")),
            None => parts.push("reading is old, held back early".into()),
        }
    }
    if let Some(back) = back_at(b.resets_ms, now_ms) {
        parts.push(format!("back {back}"));
    }
    format!("{label}: {} cap {}% ({})", b.window.label(), b.cap, parts.join(", "))
}

/// The refusal when no account of `provider` is under its caps. Its first line is the turn-stop bar's headline.
pub(crate) fn refusal_message(provider: &str, blocked: &[(String, CapBlock)], now_ms: i64) -> String {
    refusal_text(provider, blocked, now_ms, true)
}

/// `every`: the capped accounts are all there are. Otherwise the rest are paused or signed out, and the headline says
/// so rather than claim every account is capped.
fn refusal_text(provider: &str, blocked: &[(String, CapBlock)], now_ms: i64, every: bool) -> String {
    let lines: Vec<String> = blocked.iter().map(|(label, b)| describe(label, b, now_ms)).collect();
    let head = if every {
        format!("Every {provider} account is at its usage cap.")
    } else {
        format!("No {provider} account can take this turn: {} {PARTIAL_HEAD}", if blocked.len() == 1 { "one is at its usage cap and" } else { "some are at their usage cap and" })
    };
    if blocked.iter().all(|(_, b)| b.pacing.is_some()) {
        return format!("{head}\n{}", lines.join("\n"));
    }
    format!("{head}\n{}. Raise a cap in Settings → Accounts, or wait.", lines.join("; "))
}
const PARTIAL_HEAD: &str = "the others are paused or signed out.";

/// The stop of a turn the Claude CLI opened by itself (to answer a finished background task) on an account at its cap.
/// That turn cannot move: the CLI holds the account's token and the notification it is answering. So it is stopped
/// before it spends, with the background work still running in that CLI, and the next message starts on another
/// account if one has room. The first line is the stop bar's headline.
pub(crate) fn followup_stopped_message(label: &str, b: &CapBlock, now_ms: i64) -> String {
    format!(
        "{label} reached its usage cap, so this chat stopped.\nA background task finished and Claude would have answered it on {}. Background work still running on that account was stopped too. Send a message, or press Continue, to go on. It uses another account if one has room.",
        describe(label, b, now_ms)
    )
}

/// The status a refused turn carries: the chat shows `error_accounts_capped` for it.
pub(crate) const REFUSAL_STATUS: axum::http::StatusCode = axum::http::StatusCode::CONFLICT;
pub(crate) const STOP_SUBTYPE: &str = "error_accounts_capped";

pub(crate) fn refusal(provider: &str, blocked: &[(String, CapBlock)], now_ms: i64) -> crate::api::Failure {
    crate::api::Failure(REFUSAL_STATUS, refusal_message(provider, blocked, now_ms))
}

/// `refusal` when some accounts are capped and the others cannot serve for another reason (`every` false).
pub(crate) fn refusal_of(provider: &str, blocked: &[(String, CapBlock)], now_ms: i64, every: bool) -> crate::api::Failure {
    crate::api::Failure(REFUSAL_STATUS, refusal_text(provider, blocked, now_ms, every))
}

pub(crate) fn is_refusal(f: &crate::api::Failure) -> bool {
    f.0 == REFUSAL_STATUS && (f.1.contains("account is at its usage cap.") || f.1.contains(PARTIAL_HEAD))
}

fn block_json(b: &CapBlock, label: &str, now_ms: i64) -> Value {
    json!({
        "window": b.window.key(), "cap": b.cap, "used": (b.used * 10.0).round() / 10.0,
        "projected": (b.projected * 10.0).round() / 10.0, "rate": b.rate.map(|r| (r * 100.0).round() / 100.0),
        "ageMinutes": (b.age_min * 10.0).round() / 10.0, "early": b.early,
        "resetsAt": b.resets_ms.and_then(|ms| chrono::DateTime::from_timestamp_millis(ms)).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        "message": describe(label, b, now_ms),
    })
}

/// The windows capped below 100 that the newest reading has no figure for: no reading at all (none read yet, or every
/// read failing), or a reading without that window (one taken from a message's rate-limit headers, for a 1-year
/// `claude setup-token` token, has no Fable figure). PPM cannot tell whether the account is past such a cap, so it
/// keeps serving rather than shut a working account out on a read failure, and says so on the card and to the Assistant.
pub(crate) fn unchecked(caps: &Caps, newest: Option<&Sample>) -> Vec<Window> {
    [Window::Session, Window::Weekly, Window::Fable]
        .into_iter()
        .filter(|w| caps.limit(*w).is_some() && newest.and_then(|s| s.bucket(*w)).is_none())
        .collect()
}

/// The daily caps that cannot be checked: no reading since 00:00 (`false`), or readings today with no figure for that
/// window (`true`).
pub(crate) fn unchecked_daily(caps: &Caps, day: Option<&Day>) -> Vec<(Window, bool)> {
    [Window::DailyWeek, Window::Daily5h]
        .into_iter()
        .filter(|w| caps.limit(*w).is_some() && !day.is_some_and(|d| daily_used(*w, d).is_some()))
        .map(|w| (w, day.is_some_and(|d| !d.today.is_empty())))
        .collect()
}

/// Why a cap is not checked: "no usage has been read yet" / "its last usage reading has no weekly figure".
pub(crate) fn unchecked_reason(w: Window, read_at_all: bool) -> String {
    match (w, read_at_all) {
        (Window::DailyWeek | Window::Daily5h, false) => "no usage has been read since 00:00 today".into(),
        (Window::DailyWeek, true) => "today's readings have no weekly figure".into(),
        (Window::Daily5h, true) => "today's readings have no 5-hour figure".into(),
        (_, true) => format!("its last usage reading has no {} figure", w.label()),
        (_, false) => "no usage has been read yet".into(),
    }
}

/// "Lan: weekly cap 95% is not checked: no usage has been read yet, so PPM may spend past it."
pub(crate) fn unchecked_message(label: &str, w: Window, cap: u16, read_at_all: bool) -> String {
    format!("{label}: {} cap {cap}% is not checked: {}, so PPM may spend past it.", w.label(), unchecked_reason(w, read_at_all))
}

/// `capState` for the account card: what holds it back for every turn, what holds it back for Fable turns only, the
/// caps it cannot check (`unchecked`), and what the daily caps have counted so far today (`dailyUsed`).
pub(crate) fn state_json(record: &Value, newest: Option<&Sample>, history: &[Sample], day: Option<&Day>, now_ms: i64) -> Value {
    state_json_of(&Caps::of(record), &label_of(record), newest, history, day, now_ms)
}

/// `state_json` for caps held apart from the record (one Antigravity model group's).
pub(crate) fn state_json_of(caps: &Caps, label: &str, newest: Option<&Sample>, history: &[Sample], day: Option<&Day>, now_ms: i64) -> Value {
    let all = verdict_day(caps, newest, history, day, now_ms, false);
    let fable = if all.is_none() { verdict_day(caps, newest, history, day, now_ms, true).filter(|b| b.window == Window::Fable) } else { None };
    let mut unchecked: Vec<Value> = unchecked(caps, newest)
        .into_iter()
        .map(|w| {
            let cap = caps.limit(w).unwrap_or(100);
            json!({"window": w.key(), "cap": cap, "reason": unchecked_reason(w, newest.is_some()), "message": unchecked_message(label, w, cap, newest.is_some())})
        })
        .collect();
    unchecked.extend(unchecked_daily(caps, day).into_iter().map(|(w, read)| {
        let cap = caps.limit(w).unwrap_or(100);
        json!({"window": w.key(), "cap": cap, "reason": unchecked_reason(w, read), "message": unchecked_message(label, w, cap, read)})
    }));
    let used = |w: Window| caps.limit(w).and_then(|_| day.and_then(|d| daily_used(w, d))).map(|u| (u * 10.0).round() / 10.0);
    json!({
        "blocked": all.as_ref().map(|b| block_json(b, label, now_ms)),
        "fableBlocked": fable.as_ref().map(|b| block_json(b, label, now_ms)),
        "unchecked": unchecked,
        "dailyUsed": {"dailyWeek": used(Window::DailyWeek), "daily5h": used(Window::Daily5h)},
    })
}

/// A model id that runs on the Fable weekly limit.
pub(crate) fn is_fable_model(model: Option<&str>) -> bool {
    model.is_some_and(|m| m.to_ascii_lowercase().contains("fable"))
}

// ---- Readings from the database ----------------------------------------------------------------------------------

const HISTORY_ROWS: i64 = 16;
/// Rows read for one day: a reading every 30 s for 24 h, far more than the 5-minute sweep writes.
const DAY_ROWS: i64 = 3000;

/// `recorded_at`'s own format (UTC, no zone), a minute earlier than `ms` so a row written in another spelling of the
/// same instant is still read; callers then compare the parsed time.
fn db_time_before(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms - 60_000).unwrap_or_default().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn claude_sample_of_row(recorded: &str, raw: &str) -> Option<Sample> {
    let usage = serde_json::from_str::<Value>(raw).ok()?;
    let at = usage["lastFetchedAt"].as_str().and_then(parse_ms).or_else(|| parse_ms(recorded))?;
    Some(sample_of(&usage, at))
}

/// A Claude account's newest reading and the ones before it, newest first (`managed_usage`, one row per sample).
pub(crate) fn claude_samples(db: &Connection, id: &str) -> rusqlite::Result<Vec<Sample>> {
    let mut stmt = db.prepare("SELECT recorded_at, usage FROM managed_usage WHERE account_id=? ORDER BY id DESC LIMIT ?")?;
    let rows = stmt.query_map(rusqlite::params![id, HISTORY_ROWS], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (recorded, raw) = row?;
        out.extend(claude_sample_of_row(&recorded, &raw));
    }
    Ok(out)
}

/// A Claude account's readings since `start_ms` (oldest first) and the last one before it.
pub(crate) fn claude_day(db: &Connection, id: &str, start_ms: i64, ends_ms: i64) -> rusqlite::Result<Day> {
    let mut stmt = db.prepare("SELECT recorded_at, usage FROM managed_usage WHERE account_id=?1 AND recorded_at>=?2 ORDER BY id DESC LIMIT ?3")?;
    let rows = stmt.query_map(rusqlite::params![id, db_time_before(start_ms), DAY_ROWS], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut today = Vec::new();
    let mut earlier = Vec::new();
    for row in rows {
        let (recorded, raw) = row?;
        if let Some(sample) = claude_sample_of_row(&recorded, &raw) {
            if sample.at_ms >= start_ms { today.push(sample) } else { earlier.push(sample) }
        }
    }
    today.reverse();
    let mut before = earlier.into_iter().max_by_key(|s| s.at_ms);
    if before.is_none() {
        let mut stmt = db.prepare("SELECT recorded_at, usage FROM managed_usage WHERE account_id=?1 AND recorded_at<?2 ORDER BY id DESC LIMIT 1")?;
        before = stmt
            .query_row(rusqlite::params![id, db_time_before(start_ms)], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .ok()
            .and_then(|(recorded, raw)| claude_sample_of_row(&recorded, &raw))
            .filter(|s| s.at_ms < start_ms);
    }
    Ok(Day { today, before, ends_ms })
}

fn snapshot_sample(recorded: &str, fh: Option<f64>, fh_reset: Option<String>, wk: Option<f64>, wk_reset: Option<String>) -> Option<Sample> {
    let at = parse_ms(recorded)?;
    let b = |u: Option<f64>, r: Option<String>| u.map(|util| Bucket { util, resets_ms: r.as_deref().and_then(parse_ms) });
    Some(Sample { at_ms: at, session: b(fh, fh_reset), weekly: b(wk, wk_reset), fable: None })
}

type SnapshotRow = (String, Option<f64>, Option<String>, Option<f64>, Option<String>, Option<String>);

const SNAPSHOT_COLUMNS: &str = "recorded_at, five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at, extra_json";

fn snapshot_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
}

/// The 5-hour and weekly buckets of Antigravity's Claude and GPT group in a reading's model-scoped list (the entries
/// that do not belong to the Gemini group).
pub(crate) fn claude_gpt_buckets(scoped: &[Value]) -> (Option<Bucket>, Option<Bucket>) {
    let (mut session, mut weekly) = (None, None);
    for b in scoped {
        let label = b["label"].as_str().unwrap_or_default();
        let named = b["group"].as_str().or_else(|| label.split(" · ").next()).unwrap_or_default();
        if named.to_ascii_lowercase().contains("gemini") {
            continue;
        }
        let hours = b["windowHours"].as_u64().or_else(|| if label.ends_with("Weekly") { Some(168) } else if label.ends_with("5-Hour") { Some(5) } else { None });
        let bucket = b["utilization"].as_f64().map(|util| Bucket { util, resets_ms: b["resetsAt"].as_str().and_then(parse_ms) });
        match hours {
            Some(5) => session = session.or(bucket),
            Some(168) => weekly = weekly.or(bucket),
            _ => {}
        }
    }
    (session, weekly)
}

/// The reading in one stored row. `group` `None` is the main windows (Claude, Codex, and Antigravity's Gemini group);
/// `Some("claudeGpt")` is the other Antigravity group, kept in the row's `extra_json.scoped`.
fn row_sample(row: SnapshotRow, group: Option<&str>) -> Option<Sample> {
    let (recorded, fh, fh_reset, wk, wk_reset, extra) = row;
    match group {
        None | Some(AGY_GEMINI) => snapshot_sample(&recorded, fh, fh_reset, wk, wk_reset),
        Some(_) => {
            let at = parse_ms(&recorded)?;
            let extra = extra.and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
            let (session, weekly) = claude_gpt_buckets(extra["scoped"].as_array().map_or(&[][..], Vec::as_slice));
            Some(Sample { at_ms: at, session, weekly, fable: None })
        }
    }
}

/// A Codex account's stored readings, newest first (`claude_limit_snapshots`, provider `codex`). A run of unchanged
/// readings is one row whose `recorded_at` moves forward, so the newest row's time is the last read.
pub(crate) fn codex_samples(db: &Connection, id: &str) -> rusqlite::Result<Vec<Sample>> {
    snapshot_samples(db, "codex", id)
}

pub(crate) fn snapshot_samples(db: &Connection, provider: &str, id: &str) -> rusqlite::Result<Vec<Sample>> {
    snapshot_samples_of(db, provider, id, None)
}

/// `snapshot_samples` for one Antigravity model group (`gemini` or `claudeGpt`).
pub(crate) fn snapshot_samples_of(db: &Connection, provider: &str, id: &str, group: Option<&str>) -> rusqlite::Result<Vec<Sample>> {
    crate::antigravity::usage::ensure_snapshots_table(db)?;
    let mut stmt = db.prepare(&format!(
        "SELECT {SNAPSHOT_COLUMNS} FROM claude_limit_snapshots WHERE provider=?1 AND account_id=?2 ORDER BY recorded_at DESC, id DESC LIMIT ?3"
    ))?;
    let rows = stmt.query_map(rusqlite::params![provider, id, HISTORY_ROWS], snapshot_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.extend(row_sample(row?, group));
    }
    Ok(out)
}

pub(crate) fn snapshot_day(db: &Connection, provider: &str, id: &str, start_ms: i64, ends_ms: i64) -> rusqlite::Result<Day> {
    snapshot_day_of(db, provider, id, None, start_ms, ends_ms)
}

/// The stored readings of `provider`'s account since `start_ms`, oldest first. The day starts on its first row: a row
/// that began before midnight and was only re-stamped after it (nothing changed) is then the baseline, so the day is
/// never charged for use it did not make.
pub(crate) fn snapshot_day_of(db: &Connection, provider: &str, id: &str, group: Option<&str>, start_ms: i64, ends_ms: i64) -> rusqlite::Result<Day> {
    crate::antigravity::usage::ensure_snapshots_table(db)?;
    let mut stmt = db.prepare(&format!(
        "SELECT {SNAPSHOT_COLUMNS} FROM claude_limit_snapshots WHERE provider=?1 AND account_id=?2 AND recorded_at>=?3 ORDER BY recorded_at ASC, id ASC LIMIT ?4"
    ))?;
    let rows = stmt.query_map(rusqlite::params![provider, id, db_time_before(start_ms), DAY_ROWS], snapshot_row)?;
    let mut today = Vec::new();
    for row in rows {
        today.extend(row_sample(row?, group).filter(|s| s.at_ms >= start_ms));
    }
    Ok(Day { today, before: None, ends_ms })
}

/// The newest readings of `provider`'s account, newest first. A provider PPM keeps no readings for answers nothing, so
/// its caps never hold an account back.
fn samples(db: &Connection, provider: &str, id: &str) -> Vec<Sample> {
    let read = match provider {
        "claude" => claude_samples(db, id),
        "codex" | "antigravity" => snapshot_samples(db, provider, id),
        _ => Ok(Vec::new()),
    };
    read.unwrap_or_default()
}

/// Today's readings of `provider`'s account, only when a daily cap is set.
fn day_of(db: &Connection, provider: &str, id: &str, caps: &Caps, now_ms: i64) -> Option<Day> {
    if !caps.any_daily() {
        return None;
    }
    let (start, end) = day_bounds(now_ms);
    match provider {
        "claude" => claude_day(db, id, start, end).ok(),
        "codex" | "antigravity" => snapshot_day(db, provider, id, start, end).ok(),
        _ => None,
    }
}

/// The Daily guard's reading of a stored usage answer's weekly window (`{weekly:{utilization,resetsAt}}`), by the
/// machine's calendar; `None` when the answer has no weekly window or it is not running.
pub(crate) fn pacing_state_of_usage(usage: &Value, now_ms: i64) -> Option<super::daily_guard::DailyGuardState> {
    let b = bucket_of(&usage["weekly"])?;
    super::daily_guard::state_at(b.util, b.resets_ms?, now_ms, &super::daily_guard::host_date)
}

/// The Daily guard as a block, from the account's newest reading of its weekly window (`provider` Claude and
/// Antigravity; Codex's own path is `codex_accounts`). The reading is used as it is: no projection, no re-read, and a
/// reading with no weekly figure or reset time paces nothing. `date_of` and `midnight_of` are the machine's calendar.
pub(crate) fn pacing_block_in(
    provider: &str,
    record: &Value,
    newest: Option<&Sample>,
    now_ms: i64,
    date_of: &dyn Fn(i64) -> chrono::NaiveDate,
    midnight_of: &dyn Fn(chrono::NaiveDate) -> i64,
) -> Option<CapBlock> {
    if !super::daily_guard::enabled(provider, record) {
        return None;
    }
    let newest = newest?;
    let weekly = newest.weekly?;
    let st = super::daily_guard::state_at(weekly.util, weekly.resets_ms?, now_ms, date_of).filter(|st| st.blocked)?;
    let back = super::daily_guard::frees_up_ms(&st, now_ms, date_of, midnight_of);
    Some(CapBlock {
        window: Window::Pacing,
        cap: (st.cap * 100.0).round() as u16,
        used: st.used * 100.0,
        projected: st.used * 100.0,
        rate: None,
        age_min: ((now_ms - newest.at_ms).max(0)) as f64 / 60_000.0,
        resets_ms: Some(back),
        early: false,
        pacing: Some(st),
    })
}

fn pacing_block(provider: &str, record: &Value, newest: Option<&Sample>, now_ms: i64) -> Option<CapBlock> {
    pacing_block_in(provider, record, newest, now_ms, &super::daily_guard::host_date, &|d| midnight_in(d, &chrono::Local))
}

/// Of two reasons to hold an account, the one that lasts longer (the account is free once both are), a reading that has
/// reached its cap named before one that is only projected to.
fn later_of(a: Option<CapBlock>, b: Option<CapBlock>) -> Option<CapBlock> {
    [a, b].into_iter().flatten().max_by_key(|b| (!b.early, b.resets_ms.unwrap_or(i64::MAX)))
}

/// What holds `record` back now, from its stored readings. Unset caps and a switched-off guard cost no read.
pub(crate) fn block_for(db: &Connection, provider: &str, record: &Value, now_ms: i64, fable_turn: bool) -> Option<CapBlock> {
    let caps = Caps::of(record);
    let paced = provider == "claude" && super::daily_guard::enabled(provider, record); // provider-lint: allow(block_for reads Claude account records; Codex and agy have their own path)
    if !caps.any() && !paced {
        return None;
    }
    let id = record["id"].as_str().unwrap_or_default();
    let s = samples(db, provider, id);
    let day = day_of(db, provider, id, &caps, now_ms);
    let capped = verdict_day(&caps, s.first(), s.get(1..).unwrap_or(&[]), day.as_ref(), now_ms, fable_turn);
    later_of(capped, if paced { pacing_block(provider, record, s.first(), now_ms) } else { None })
}

/// `capState` of `record` from its stored readings.
pub(crate) fn state_for(db: &Connection, provider: &str, record: &Value, now_ms: i64) -> Value {
    let caps = Caps::of(record);
    if !caps.any() {
        return json!({"blocked": null, "fableBlocked": null, "unchecked": [], "dailyUsed": {"dailyWeek": null, "daily5h": null}});
    }
    let id = record["id"].as_str().unwrap_or_default();
    let s = samples(db, provider, id);
    let day = day_of(db, provider, id, &caps, now_ms);
    state_json(record, s.first(), s.get(1..).unwrap_or(&[]), day.as_ref(), now_ms)
}

// ---- Antigravity: caps per model group ----------------------------------------------------------------------------

/// The two quota groups an Antigravity account has (`antigravity/usage.rs`): the Gemini models' (Orchestrators included),
/// and the Claude and GPT models'. A group's caps sit in `usageCaps.groups.<key>`.
pub(crate) const AGY_GEMINI: &str = "gemini";
pub(crate) const AGY_CLAUDE_GPT: &str = "claudeGpt";

pub(crate) fn agy_group_label(group: &str) -> &'static str {
    if group == AGY_CLAUDE_GPT { "Claude and GPT models" } else { "Gemini models" }
}

/// The quota group a model draws on: no model yet is agy's default (a Gemini model); a Claude or GPT model is the other
/// group; a model that is neither names no group PPM knows, so no cap is checked for it.
pub(crate) fn agy_group_of_model(model: Option<&str>) -> Option<&'static str> {
    let Some(m) = model.map(|m| m.trim().to_ascii_lowercase()).filter(|m| !m.is_empty()) else { return Some(AGY_GEMINI) };
    if m.contains("claude") || m.contains("gpt") {
        Some(AGY_CLAUDE_GPT)
    } else if m.contains("gemini") || m.contains("orchestrat") {
        Some(AGY_GEMINI)
    } else {
        None
    }
}

/// The caps an Antigravity account has for `group`.
pub(crate) fn agy_caps(record: &Value, group: &str) -> Caps {
    Caps::of_caps(&record["usageCaps"]["groups"][group])
}

/// Whether the account has a cap in either group.
pub(crate) fn agy_any(record: &Value) -> bool {
    [AGY_GEMINI, AGY_CLAUDE_GPT].iter().any(|g| agy_caps(record, g).any())
}

fn agy_label(record: &Value, group: &str) -> String {
    format!("{} ({})", label_of(record), agy_group_label(group))
}

fn agy_day_of(db: &Connection, id: &str, group: &str, caps: &Caps, now_ms: i64) -> Option<Day> {
    if !caps.any_daily() {
        return None;
    }
    let (start, end) = day_bounds(now_ms);
    snapshot_day_of(db, "antigravity", id, Some(group), start, end).ok()
}

/// What holds an Antigravity account back for a turn on `model`, from its stored readings. Unset caps cost no read, and
/// a model that names no group is never held (`agy_group_of_model`).
pub(crate) fn agy_block_for(db: &Connection, record: &Value, model: Option<&str>, now_ms: i64) -> Option<CapBlock> {
    let group = agy_group_of_model(model)?;
    let caps = agy_caps(record, group);
    let paced = super::daily_guard::enabled("antigravity", record);
    if !caps.any() && !paced {
        return None;
    }
    let id = record["id"].as_str().unwrap_or_default();
    let s = snapshot_samples_of(db, "antigravity", id, Some(group)).unwrap_or_default();
    let day = agy_day_of(db, id, group, &caps, now_ms);
    let capped = verdict_day(&caps, s.first(), s.get(1..).unwrap_or(&[]), day.as_ref(), now_ms, false);
    later_of(capped, if paced { pacing_block("antigravity", record, s.first(), now_ms) } else { None })
}

/// `capState` of an Antigravity account: one state per group that has a cap, each as for a Claude account.
pub(crate) fn agy_state_for(db: &Connection, record: &Value, now_ms: i64) -> Value {
    let mut groups = serde_json::Map::new();
    for group in [AGY_GEMINI, AGY_CLAUDE_GPT] {
        let caps = agy_caps(record, group);
        if !caps.any() {
            continue;
        }
        let id = record["id"].as_str().unwrap_or_default();
        let s = snapshot_samples_of(db, "antigravity", id, Some(group)).unwrap_or_default();
        let day = agy_day_of(db, id, group, &caps, now_ms);
        groups.insert(group.into(), state_json_of(&caps, &agy_label(record, group), s.first(), s.get(1..).unwrap_or(&[]), day.as_ref(), now_ms));
    }
    json!({ "groups": groups })
}

/// Merges `patch` (`{"groups": {"gemini": {"weekly": 80, "daily5h": 150}, "claudeGpt": null}}`) into
/// `record["usageCaps"]`. A group's caps follow the Claude and Codex rules; `null` for a group clears all of it.
pub(crate) fn apply_agy_patch(record: &mut Value, patch: &Value) -> Result<(), String> {
    let Some(map) = patch.as_object() else { return Err("usageCaps must be an object".into()) };
    if let Some(k) = map.keys().find(|k| *k != "groups") {
        return Err(format!("usageCaps.{k} is not a cap this account has"));
    }
    let Some(groups_patch) = map.get("groups").and_then(Value::as_object) else { return Err("usageCaps.groups must be an object".into()) };
    let mut groups = record["usageCaps"]["groups"].as_object().cloned().unwrap_or_default();
    for (key, v) in groups_patch {
        if key != AGY_GEMINI && key != AGY_CLAUDE_GPT {
            return Err(format!("usageCaps.groups.{key} is not a model group of this account (gemini, claudeGpt)"));
        }
        if v.is_null() {
            groups.remove(key);
            continue;
        }
        let Some(one) = v.as_object() else { return Err(format!("usageCaps.groups.{key} must be an object")) };
        let mut caps = groups.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
        patch_caps(&mut caps, one, false).map_err(|e| e.replace("usageCaps.", &format!("usageCaps.groups.{key}.")))?;
        if caps.is_empty() {
            groups.remove(key);
        } else {
            groups.insert(key.clone(), Value::Object(caps));
        }
    }
    if groups.is_empty() {
        if let Some(o) = record.as_object_mut() {
            o.remove("usageCaps");
        }
    } else {
        record["usageCaps"] = json!({ "groups": groups });
    }
    Ok(())
}

/// An Antigravity usage answer's Daily guard, one reading per model group that has a weekly window: the answer's own
/// `weekly` is the Gemini group's, the Claude and GPT group's is in `weeklyScoped`. The top level is the first group
/// present (Gemini's), `groups` has each. `None` when neither has a running weekly window.
pub(crate) fn agy_pacing_json(record: &Value, usage: &Value, now_ms: i64) -> Option<Value> {
    let on = super::daily_guard::enabled("antigravity", record);
    let date_of = &super::daily_guard::host_date;
    let gemini = pacing_state_of_usage(usage, now_ms);
    let claude_gpt = claude_gpt_buckets(usage["weeklyScoped"].as_array().map_or(&[][..], Vec::as_slice))
        .1
        .and_then(|b| super::daily_guard::state_at(b.util, b.resets_ms?, now_ms, date_of));
    let mut groups = serde_json::Map::new();
    if let Some(st) = &gemini {
        groups.insert(AGY_GEMINI.into(), super::daily_guard::usage_json(on, st));
    }
    if let Some(st) = &claude_gpt {
        groups.insert(AGY_CLAUDE_GPT.into(), super::daily_guard::usage_json(on, st));
    }
    let mut out = super::daily_guard::usage_json(on, &gemini.or(claude_gpt)?);
    out["groups"] = Value::Object(groups);
    Some(out)
}

/// The label a refusal names an account by.
pub(crate) fn label_of(record: &Value) -> String {
    record["label"].as_str().filter(|l| !l.trim().is_empty()).or(record["email"].as_str()).map(str::to_owned).unwrap_or_else(|| record["id"].as_str().unwrap_or("").chars().take(8).collect())
}

// ---- Re-reading an account near its cap --------------------------------------------------------------------------

/// Per account: when it was last re-read near its cap. The lock is held for the read, so a second turn wanting the
/// same account waits for that read and then decides on its answer rather than on the old reading.
type RereadSlot = Arc<tokio::sync::Mutex<Option<std::time::Instant>>>;
static REREAD: LazyLock<Mutex<HashMap<String, RereadSlot>>> = LazyLock::new(Default::default);

/// Whether `block` came from the projection on a reading old enough that a fresh one could change the answer.
pub(crate) fn reread_wanted(block: &CapBlock) -> bool {
    block.early && block.age_min * 60_000.0 >= REREAD_AFTER_MS as f64
}

/// Runs `read` for this account unless it was re-read in the last minute; a caller arriving while a read runs waits
/// for it. True when this call read.
pub(crate) async fn reread_once(provider: &str, id: &str, read: impl Future<Output = ()>) -> bool {
    let slot = REREAD.lock().unwrap().entry(format!("{provider}/{id}")).or_default().clone();
    let mut last = slot.lock().await;
    if last.is_some_and(|at| at.elapsed() < REREAD_GAP) {
        return false;
    }
    read.await;
    *last = Some(std::time::Instant::now());
    true
}

/// Re-reads, side by side, the Claude accounts held back only by a projection on an old reading, so the pick that
/// follows decides on fresh numbers. Nothing is read when `session` is on an account no cap holds back: that chat
/// stays where it is and no pick depends on the others. A token cooling down after a 429 is not asked.
pub(crate) async fn reread_claude_near_line(s: &crate::Server, session: &str, fable_turn: bool) {
    let now = chrono::Utc::now().timestamp_millis();
    let session = session.to_owned();
    let due = crate::api::db(s.clone(), move |db| {
        use rusqlite::OptionalExtension;
        let rows = super::store::all(db, "claude")?;
        let bound: Option<String> = db
            .query_row("SELECT account FROM managed_session_accounts WHERE provider='claude' AND session=?1", [&session], |r| r.get(0))
            .optional()?;
        let blocks: Vec<(String, Option<CapBlock>)> = rows
            .iter()
            .filter(|a| a["status"] != "disabled" && a["reauthRequired"] != true)
            .map(|a| (a["id"].as_str().unwrap_or_default().to_owned(), block_for(db, "claude", a, now, fable_turn)))
            .collect();
        if bound.as_ref().is_some_and(|id| blocks.iter().any(|(b, block)| b == id && block.is_none())) {
            return Ok(Vec::new());
        }
        // An account read from a message's rate-limit headers spends a little of its limit on every read, so it is
        // read only as often as TS reads it (the sweep, a Settings refresh), never again here.
        Ok(blocks
            .into_iter()
            .filter(|(_, b)| b.as_ref().is_some_and(reread_wanted))
            .filter(|(id, _)| !read_from_headers(db, id))
            .map(|(id, _)| id)
            .collect::<Vec<_>>())
    })
    .await
    .unwrap_or_default();
    futures_util::future::join_all(due.into_iter().map(|id| async move {
        reread_once("claude", &id, async {
            if super::claude_usage::cooling_down(&id).is_some() { return; }
            let _ = super::claude_usage::sample(s.clone(), id.clone()).await;
        })
        .await
    }))
    .await;
}

/// Whether the account's newest reading came from a message's rate-limit headers (a 1-year token).
fn read_from_headers(db: &Connection, id: &str) -> bool {
    super::claude_usage::latest(db, id).is_ok_and(|u| u["source"] == super::claude_usage::SOURCE_RATE_LIMIT_HEADERS)
}

/// The Claude accounts that could serve but for their caps, labelled, for a refusal (empty when caps are not why),
/// and whether they are every account still switched on and signed in.
pub(crate) fn claude_capped(db: &Connection, now_ms: i64, fable_turn: bool) -> Result<(Vec<(String, CapBlock)>, bool), crate::api::Failure> {
    let (out, every) = claude_capped_ids(db, now_ms, fable_turn)?;
    Ok((out.into_iter().map(|(_, label, b)| (label, b)).collect(), every))
}

/// `claude_capped` with each account's id first (the log names accounts by it, never by label or e-mail).
pub(crate) fn claude_capped_ids(db: &Connection, now_ms: i64, fable_turn: bool) -> Result<(Vec<(String, String, CapBlock)>, bool), crate::api::Failure> {
    let mut out = Vec::new();
    let mut usable = 0;
    for a in super::store::all(db, "claude")? {
        if a["status"] == "disabled" || a["reauthRequired"] == true {
            continue;
        }
        usable += 1;
        if let Some(b) = block_for(db, "claude", &a, now_ms, fable_turn) {
            out.push((a["id"].as_str().unwrap_or_default().to_owned(), label_of(&a), b));
        }
    }
    let every = out.len() == usable;
    Ok((out, every))
}

/// The WARN lines for the accounts the Daily guard held back from `session` (ppm/232): nothing for a cap.
pub(crate) fn log_pacing_refusals<'a>(session: &str, blocks: impl IntoIterator<Item = (&'a str, &'a CapBlock)>) {
    for (id, b) in blocks {
        if let Some(state) = &b.pacing {
            log_warn!("accounts", "{}", super::daily_guard::refusal_log(session, id, state));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    fn s(at_min: i64, session: f64, weekly: f64) -> Sample {
        let resets = Some(10_000 * MIN);
        Sample { at_ms: at_min * MIN, session: Some(Bucket { util: session, resets_ms: resets }), weekly: Some(Bucket { util: weekly, resets_ms: resets }), fable: None }
    }
    fn caps(session: u8, weekly: u8) -> Caps {
        Caps { session, weekly, fable: 100, daily_week: 100, daily_5h: None }
    }

    #[test]
    fn caps_default_to_100_and_only_whole_numbers_1_to_100_are_kept() {
        assert_eq!(Caps::of(&json!({})), Caps { session: 100, weekly: 100, fable: 100, daily_week: 100, daily_5h: None });
        assert!(!Caps::of(&json!({"usageCaps":{"session":0,"weekly":101}})).any());
        let mut r = json!({"id":"a"});
        apply_patch(&mut r, &json!({"session":95,"weekly":90}), false).unwrap();
        assert_eq!(Caps::of(&r), Caps { session: 95, weekly: 90, fable: 100, daily_week: 100, daily_5h: None });
        apply_patch(&mut r, &json!({"session":null}), false).unwrap();
        assert_eq!(r["usageCaps"], json!({"weekly":90}));
        apply_patch(&mut r, &json!({"weekly":100}), false).unwrap();
        assert!(r.get("usageCaps").is_none());
        for bad in [json!({"session":0}), json!({"session":101}), json!({"session":95.5}), json!({"session":"95"}), json!({"daily":50}), json!({"fable":50}), json!(5)] {
            assert!(apply_patch(&mut r, &bad, false).is_err(), "{bad}");
        }
        apply_patch(&mut r, &json!({"fable":80}), true).unwrap();
        assert_eq!(Caps::of(&r).fable, 80);
    }

    #[test]
    fn an_uncapped_account_is_never_held_here() {
        let newest = s(100, 0.99, 0.99);
        assert_eq!(verdict(&caps(100, 100), Some(&newest), &[], 100 * MIN, true), None);
    }

    #[test]
    fn a_reading_at_the_cap_holds_in_whole_percent() {
        let newest = s(100, 0.946, 0.1);
        let b = verdict(&caps(95, 100), Some(&newest), &[], 100 * MIN, false).unwrap();
        assert_eq!((b.window, b.cap, b.early), (Window::Session, 95, false));
        assert!(verdict(&caps(96, 100), Some(&newest), &[], 100 * MIN, false).is_none());
    }

    /// The design's worked example: 91 % read 4 minutes ago, 88 % five minutes before that, cap 95.
    #[test]
    fn the_projection_holds_back_early_on_a_rising_window() {
        let history = [s(91, 0.1, 0.88)];
        let newest = s(96, 0.1, 0.91);
        let b = verdict(&caps(100, 95), Some(&newest), &history, 100 * MIN, false).unwrap();
        assert!(b.early);
        assert!((b.rate.unwrap() - 0.6).abs() < 1e-9);
        assert!((b.projected - 96.4).abs() < 1e-9, "{}", b.projected);
        // Read again just now, still 91 %: the rise is now 3 points over 9 minutes, 91 + 0.33 × 5 ≈ 92.7, under the cap.
        let fresh = s(100, 0.1, 0.91);
        assert!(verdict(&caps(100, 95), Some(&fresh), &[s(91, 0.1, 0.88)], 100 * MIN, false).is_none());
    }

    #[test]
    fn a_falling_window_has_no_rate_below_zero() {
        let history = [s(80, 0.9, 0.1)];
        let newest = s(90, 0.5, 0.1);
        assert_eq!(rate(Window::Session, &newest, &history), Some(0.0));
    }

    #[test]
    fn with_no_rate_an_old_reading_is_padded_and_a_fresh_one_is_not() {
        let newest = s(100, 0.1, 0.92);
        assert!(verdict(&caps(100, 95), Some(&newest), &[], 105 * MIN, false).is_none(), "5 minutes old: no pad");
        let b = verdict(&caps(100, 95), Some(&newest), &[], 115 * MIN, false).unwrap();
        assert!(b.early && b.rate.is_none() && (b.projected - 95.0).abs() < 1e-9);
    }

    #[test]
    fn readings_of_another_window_give_no_rate() {
        let mut old = s(91, 0.1, 0.10);
        old.weekly = Some(Bucket { util: 0.10, resets_ms: Some(1) });
        let newest = s(96, 0.1, 0.91);
        assert_eq!(rate(Window::Weekly, &newest, &[old]), None);
    }

    #[test]
    fn a_window_that_has_reset_since_the_reading_is_free() {
        let mut newest = s(100, 0.99, 0.1);
        newest.session = Some(Bucket { util: 0.99, resets_ms: Some(101 * MIN) });
        assert!(verdict(&caps(95, 100), Some(&newest), &[], 102 * MIN, false).is_none());
        assert!(verdict(&caps(95, 100), Some(&newest), &[], 100 * MIN, false).is_some());
    }

    #[test]
    fn a_fable_cap_holds_only_fable_turns() {
        let mut newest = s(100, 0.1, 0.1);
        newest.fable = Some(Bucket { util: 0.97, resets_ms: Some(10_000 * MIN) });
        let c = Caps { session: 100, weekly: 100, fable: 95, daily_week: 100, daily_5h: None };
        assert!(verdict(&c, Some(&newest), &[], 100 * MIN, false).is_none());
        assert_eq!(verdict(&c, Some(&newest), &[], 100 * MIN, true).unwrap().window, Window::Fable);
        let state = state_json(&json!({"label":"Lan","usageCaps":{"fable":95}}), Some(&newest), &[], None, 100 * MIN);
        assert!(state["blocked"].is_null());
        assert_eq!(state["fableBlocked"]["window"], "fable");
    }

    /// A cap with no figure to check it against keeps the account serving, and says so: never as if under the cap.
    #[test]
    fn a_cap_with_no_reading_is_reported_unchecked() {
        let record = json!({"label":"Lan","usageCaps":{"session":95,"fable":90}});
        let none = state_json(&record, None, &[], None, 100 * MIN);
        assert!(none["blocked"].is_null());
        let u = none["unchecked"].as_array().unwrap();
        assert_eq!(u.iter().map(|v| v["window"].as_str().unwrap()).collect::<Vec<_>>(), ["session", "fable"]);
        assert_eq!(u[0]["cap"], 95);
        assert_eq!(u[0]["message"], "Lan: 5-hour cap 95% is not checked: no usage has been read yet, so PPM may spend past it.");
        // A reading from a message's headers: 5-hour and weekly, no Fable. Only the Fable cap stays unchecked.
        let headers_only = s(100, 0.2, 0.3);
        let state = state_json(&record, Some(&headers_only), &[], None, 100 * MIN);
        let u = state["unchecked"].as_array().unwrap();
        assert_eq!(u.len(), 1);
        assert_eq!(u[0]["message"], "Lan: Fable weekly cap 90% is not checked: its last usage reading has no Fable weekly figure, so PPM may spend past it.");
        // An uncapped window is never unchecked, and a reading that names every capped window leaves nothing.
        assert!(unchecked(&caps(100, 100), None).is_empty());
        assert!(unchecked(&caps(95, 95), Some(&headers_only)).is_empty());
        // Unchecked is a warning, not a block: no verdict holds the account back for it.
        assert!(verdict(&Caps::of(&record), Some(&headers_only), &[], 100 * MIN, true).is_none());
    }

    #[test]
    fn the_block_that_resets_last_is_the_one_named() {
        let mut newest = s(100, 0.99, 0.99);
        newest.session = Some(Bucket { util: 0.99, resets_ms: Some(200 * MIN) });
        newest.weekly = Some(Bucket { util: 0.99, resets_ms: Some(5_000 * MIN) });
        assert_eq!(verdict(&caps(95, 95), Some(&newest), &[], 100 * MIN, false).unwrap().window, Window::Weekly);
    }

    #[test]
    fn a_stored_reading_is_read_with_its_fable_bucket() {
        let usage = json!({"session":{"utilization":0.5,"resetsAt":"2026-12-13T20:00:00Z"},"weekly":{"utilization":0.2},
            "weeklyScoped":[{"label":"Sonnet","utilization":0.1},{"label":"Fable","utilization":0.4,"resetsAt":"2026-12-14T00:00:00+00:00"}]});
        let sample = sample_of(&usage, 7);
        assert_eq!(sample.session.unwrap().util, 0.5);
        assert!(sample.session.unwrap().resets_ms.is_some());
        assert_eq!(sample.fable.unwrap().util, 0.4);
        assert_eq!(parse_ms("2026-12-13 12:00:00"), Some(chrono::DateTime::parse_from_rfc3339("2026-12-13T12:00:00Z").unwrap().timestamp_millis()));
    }

    #[test]
    fn the_refusal_names_each_account_and_is_recognised() {
        let newest = s(100, 0.1, 0.96);
        let b = verdict(&caps(100, 95), Some(&newest), &[], 100 * MIN, false).unwrap();
        let f = refusal("Claude", &[("Lan".into(), b)], 100 * MIN);
        assert!(is_refusal(&f));
        assert!(f.1.starts_with("Every Claude account is at its usage cap.\nLan: weekly cap 95% (96% used"), "{}", f.1);
        assert!(!is_refusal(&crate::api::bad("No account is available.")));
    }

    #[test]
    fn a_reread_is_wanted_only_for_an_early_block_on_an_old_reading() {
        let mut b = CapBlock { window: Window::Weekly, cap: 95, used: 91.0, projected: 96.0, rate: Some(0.6), age_min: 4.0, resets_ms: None, early: true, pacing: None };
        assert!(reread_wanted(&b));
        b.age_min = 0.5;
        assert!(!reread_wanted(&b), "fresh");
        b.age_min = 4.0;
        b.early = false;
        assert!(!reread_wanted(&b), "the reading itself is over: re-reading cannot help");
    }

    /// Two turns wanting the same account at once: one reads, the other waits for that read and does not read again.
    #[tokio::test]
    async fn concurrent_rereads_of_one_account_share_the_read() {
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let read = |reads: Arc<std::sync::atomic::AtomicUsize>| async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        };
        let (a, b) = tokio::join!(reread_once("claude", "share-test", read(reads.clone())), reread_once("claude", "share-test", read(reads.clone())));
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(a != b, "exactly one of them read");
        assert!(!reread_once("claude", "share-test", read(reads.clone())).await, "read a moment ago");
    }

    #[test]
    fn an_old_reading_does_not_carry_its_rate_for_ever() {
        let history = [s(91, 0.1, 0.40)];
        let newest = s(96, 0.1, 0.50);
        // 2 points a minute, read 2 hours ago: carried over, that is 500 % ; capped, it is the flat margin.
        let b = verdict(&caps(100, 95), Some(&newest), &history, 216 * MIN, false);
        assert!(b.is_none(), "{b:?}");
    }

    #[test]
    fn a_reached_cap_is_named_before_one_only_projected() {
        let mut newest = s(100, 0.99, 0.90);
        newest.session = Some(Bucket { util: 0.99, resets_ms: Some(200 * MIN) });
        newest.weekly = Some(Bucket { util: 0.94, resets_ms: Some(5_000 * MIN) });
        let before = Sample { at_ms: 91 * MIN, session: Some(Bucket { util: 0.5, resets_ms: Some(200 * MIN) }), weekly: Some(Bucket { util: 0.88, resets_ms: Some(5_000 * MIN) }), fable: None };
        let weekly_alone = verdict(&caps(100, 95), Some(&newest), &[before.clone()], 104 * MIN, false).unwrap();
        assert!(weekly_alone.early, "the weekly window is only projected over its cap");
        let b = verdict(&caps(95, 95), Some(&newest), &[before], 104 * MIN, false).unwrap();
        assert_eq!((b.window, b.early), (Window::Session, false));
    }

    #[test]
    fn a_partial_refusal_does_not_claim_every_account() {
        let b = verdict(&caps(100, 95), Some(&s(100, 0.1, 0.96)), &[], 100 * MIN, false).unwrap();
        let f = refusal_of("Claude", &[("Lan".into(), b)], 100 * MIN, false);
        assert!(is_refusal(&f));
        assert!(f.1.starts_with("No Claude account can take this turn: one is at its usage cap and the others are paused or signed out.\nLan:"), "{}", f.1);
    }

    #[test]
    fn a_stopped_follow_up_says_why_and_how_to_go_on() {
        let b = verdict(&caps(100, 95), Some(&s(100, 0.1, 0.96)), &[], 100 * MIN, false).unwrap();
        let text = followup_stopped_message("Lan", &b, 100 * MIN);
        assert!(text.starts_with("Lan reached its usage cap, so this chat stopped.\nA background task finished"), "{text}");
        assert!(text.contains("Lan: weekly cap 95% (96% used"), "{text}");
    }

    #[test]
    fn fable_models_are_told_apart() {
        assert!(is_fable_model(Some("claude-fable-5-2")));
        assert!(!is_fable_model(Some("claude-opus-5-5")) && !is_fable_model(None));
    }

    // ---- The two daily caps ----

    fn b(util: f64, resets_min: Option<i64>) -> Option<Bucket> {
        Some(Bucket { util, resets_ms: resets_min.map(|m| m * MIN) })
    }
    fn reading(at_min: i64, session: Option<Bucket>, weekly: Option<Bucket>) -> Sample {
        Sample { at_ms: at_min * MIN, session, weekly, fable: None }
    }
    fn day(before: Option<Sample>, today: Vec<Sample>) -> Day {
        Day { today, before, ends_ms: 2_000 * MIN }
    }

    #[test]
    fn daily_caps_have_their_own_ranges_and_100_means_something_only_for_5h() {
        let mut r = json!({"id":"a"});
        apply_patch(&mut r, &json!({"daily5h":100}), false).unwrap();
        assert_eq!(r["usageCaps"], json!({"daily5h":100}), "a 5-hour daily cap of 100 is stored and is a cap");
        assert_eq!(Caps::of(&r).daily_5h, Some(100));
        assert!(Caps::of(&r).any() && Caps::of(&r).any_daily());
        apply_patch(&mut r, &json!({"daily5h":1000,"dailyWeek":20}), false).unwrap();
        assert_eq!(Caps::of(&r).daily_5h, Some(1000));
        assert_eq!(Caps::of(&r).daily_week, 20);
        apply_patch(&mut r, &json!({"dailyWeek":100}), false).unwrap();
        assert_eq!(r["usageCaps"], json!({"daily5h":1000}), "dailyWeek 100 is unset and stores nothing");
        for bad in [json!({"daily5h":0}), json!({"daily5h":1001}), json!({"daily5h":1.5}), json!({"dailyWeek":101}), json!({"dailyWeek":0})] {
            assert!(apply_patch(&mut r, &bad, false).is_err(), "{bad}");
        }
        apply_patch(&mut r, &json!({"daily5h":null}), false).unwrap();
        assert!(r.get("usageCaps").is_none());
        assert!(!Caps::of(&r).any_daily());
        // A stored 1001 or 0 is not a cap.
        assert_eq!(Caps::of(&json!({"usageCaps":{"daily5h":1001}})).daily_5h, None);
    }

    #[test]
    fn daily_week_counts_the_rise_since_the_day_started() {
        let week = Some(5_000);
        // Claude: the last reading before midnight is the start.
        let d = day(Some(reading(-5, None, b(0.40, week))), vec![reading(10, None, b(0.43, week)), reading(500, None, b(0.52, week))]);
        assert!((daily_week_used(&d).unwrap() - 12.0).abs() < 1e-9);
        // Codex/Antigravity: no earlier row, so the first row of today is the start and its own rise is not counted.
        let d = day(None, vec![reading(10, None, b(0.43, week)), reading(500, None, b(0.52, week))]);
        assert!((daily_week_used(&d).unwrap() - 9.0).abs() < 1e-9);
        // The week reset between the last reading before 00:00 and the first one today: that reading is the start,
        // so what it already held is not counted (an under-count, never the whole new week).
        let d = day(Some(reading(-5, None, b(0.90, Some(100)))), vec![reading(60, None, b(0.02, week)), reading(500, None, b(0.07, week))]);
        assert!((daily_week_used(&d).unwrap() - 5.0).abs() < 1e-9);
        // The week reset between two readings of today (its reset time moved): the new week started empty.
        let d = day(Some(reading(-5, None, b(0.90, week))), vec![reading(60, None, b(0.91, week)), reading(300, None, b(0.02, Some(9_000))), reading(500, None, b(0.07, Some(9_000)))]);
        assert!((daily_week_used(&d).unwrap() - 7.0).abs() < 1e-9);
        // A dip is never negative use.
        let d = day(Some(reading(-5, None, b(0.40, week))), vec![reading(10, None, b(0.39, week))]);
        assert_eq!(daily_week_used(&d), Some(0.0));
    }

    #[test]
    fn daily_week_holds_at_its_cap_and_names_midnight_as_the_way_back() {
        let week = Some(5_000);
        let d = day(Some(reading(-5, None, b(0.40, week))), vec![reading(10, None, b(0.60, week))]);
        let c = Caps { daily_week: 20, ..caps(100, 100) };
        let newest = d.today.last().unwrap().clone();
        let blocked = verdict_day(&c, Some(&newest), &[], Some(&d), 11 * MIN, false).unwrap();
        assert_eq!((blocked.window, blocked.early, blocked.cap), (Window::DailyWeek, false, 20));
        assert_eq!(blocked.resets_ms, Some(2_000 * MIN));
        let c = Caps { daily_week: 21, ..caps(100, 100) };
        assert!(verdict_day(&c, Some(&newest), &[], Some(&d), 11 * MIN, false).is_none());
        // Without the day's readings the cap is not checked at all.
        let c = Caps { daily_week: 20, ..caps(100, 100) };
        assert!(verdict_day(&c, Some(&newest), &[], None, 11 * MIN, false).is_none());
    }

    #[test]
    fn daily_5h_does_not_count_a_sawtooth_inside_one_window() {
        let w = Some(300);
        // Same reset time, util wobbling around 0.40 because two sources round differently: nothing is used.
        let rows = [0.40, 0.38, 0.41, 0.39, 0.40, 0.41].iter().enumerate().map(|(i, u)| reading(10 + i as i64 * 5, b(*u, w), None)).collect();
        let d = day(Some(reading(-5, b(0.40, w), None)), rows);
        assert!((daily_5h_used(&d).unwrap() - 1.0).abs() < 1e-9, "only the rise above the highest figure (0.40 → 0.41) counts: {:?}", daily_5h_used(&d));
        // No reset time on some readings is "unknown", never a new window.
        let rows = vec![reading(10, b(0.50, w), None), reading(15, b(0.10, None), None), reading(20, b(0.55, None), None), reading(25, b(0.20, w), None)];
        let d = day(None, rows);
        assert!((daily_5h_used(&d).unwrap() - 5.0).abs() < 1e-9, "{:?}", daily_5h_used(&d));
    }

    #[test]
    fn daily_5h_adds_up_windows_and_starts_a_new_one_from_empty() {
        // 0.30 in window A, grows to 0.80 (+50), window B opens at 0.10 (+10) and reaches 0.60 (+50): 110 in all.
        let (a, bw) = (Some(300), Some(600));
        let rows = vec![reading(10, b(0.30, a), None), reading(100, b(0.80, a), None), reading(310, b(0.10, bw), None), reading(400, b(0.60, bw), None)];
        let d = day(None, rows);
        assert!((daily_5h_used(&d).unwrap() - 110.0).abs() < 1e-9, "{:?}", daily_5h_used(&d));
        // Claude's last reading before midnight is in window A: today's rise over it counts, the part before does not.
        let d = day(Some(reading(-5, b(0.70, a), None)), vec![reading(10, b(0.75, a), None)]);
        assert!((daily_5h_used(&d).unwrap() - 5.0).abs() < 1e-9);
        // A reset time within SAME_WINDOW_MS of the old one is the same window.
        let d = day(None, vec![reading(10, Some(Bucket { util: 0.3, resets_ms: Some(300 * MIN) }), None), reading(20, Some(Bucket { util: 0.4, resets_ms: Some(300 * MIN + 30_000) }), None)]);
        assert!((daily_5h_used(&d).unwrap() - 10.0).abs() < 1e-9);
    }

    /// Claude's last reading before 00:00 can be old (reads failing for hours) and from a window that has since reset:
    /// then it is no start for the day, and what the first reading of today already held is not today's use.
    #[test]
    fn an_old_reading_before_midnight_from_another_window_is_not_the_start_of_the_day() {
        let (w1, w2) = (Some(300), Some(900));
        // 5-hour: the old reading is of window W1, today starts in W2 at 60%. Only the rise inside W2 counts.
        let d = day(Some(reading(-360, b(0.40, w1), None)), vec![reading(5, b(0.60, w2), None), reading(60, b(0.65, w2), None)]);
        assert!((daily_5h_used(&d).unwrap() - 5.0).abs() < 1e-9, "{:?}", daily_5h_used(&d));
        // Weekly: the week reset at 20:00 yesterday, the old reading is of the previous week. Nothing before 00:00 is today's.
        let (old, new) = (Some(5_000), Some(15_000));
        let d = day(Some(reading(-360, None, b(0.90, old))), vec![reading(5, None, b(0.30, new)), reading(500, None, b(0.34, new))]);
        assert!((daily_week_used(&d).unwrap() - 4.0).abs() < 1e-9, "{:?}", daily_week_used(&d));
        // A reading of the same window is still the start: the part used before the first reading of today counts.
        let d = day(Some(reading(-5, b(0.40, w1), b(0.30, old))), vec![reading(5, b(0.45, w1), b(0.31, old))]);
        assert!((daily_5h_used(&d).unwrap() - 5.0).abs() < 1e-9);
        assert!((daily_week_used(&d).unwrap() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_row_that_runs_across_midnight_is_never_charged_to_today() {
        // Codex/Antigravity store one row for a run of unchanged readings and re-stamp it: its first row today may
        // have started yesterday, and its figure is the baseline, not use.
        let w = Some(300);
        let d = day(None, vec![reading(1, b(0.90, w), b(0.50, Some(5_000))), reading(600, b(0.92, w), b(0.51, Some(5_000)))]);
        assert!((daily_5h_used(&d).unwrap() - 2.0).abs() < 1e-9);
        assert!((daily_week_used(&d).unwrap() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn daily_5h_blocks_past_100_and_dailies_with_no_reading_are_unchecked() {
        let w = Some(300);
        let rows = vec![reading(10, b(0.0, w), None), reading(100, b(1.0, w), None), reading(310, b(0.0, Some(600)), None), reading(400, b(0.6, Some(600)), None)];
        let d = day(None, rows);
        let newest = d.today.last().unwrap().clone();
        let c = Caps { daily_5h: Some(150), ..caps(100, 100) };
        // 100 + 60 = 160 ≥ 150.
        let blocked = verdict_day(&c, Some(&newest), &[], Some(&d), 401 * MIN, false).unwrap();
        assert_eq!((blocked.window, blocked.cap, blocked.early), (Window::Daily5h, 150, false));
        assert!(blocked.used > 159.0 && blocked.used < 161.0);
        let c = Caps { daily_5h: Some(161), ..caps(100, 100) };
        assert!(verdict_day(&c, Some(&newest), &[], Some(&d), 401 * MIN, false).is_none());
        // No reading today: unchecked, not blocked, and it says why.
        let record = json!({"label":"Lan","usageCaps":{"daily5h":100,"dailyWeek":20}});
        let state = state_json(&record, Some(&newest), &[], Some(&day(None, Vec::new())), 401 * MIN);
        assert!(state["blocked"].is_null());
        let u = state["unchecked"].as_array().unwrap();
        assert_eq!(u.iter().map(|v| v["window"].as_str().unwrap()).collect::<Vec<_>>(), ["dailyWeek", "daily5h"]);
        assert_eq!(u[1]["message"], "Lan: daily (5-hour windows) cap 100% is not checked: no usage has been read since 00:00 today, so PPM may spend past it.");
        // And what the day has counted is on the card.
        let state = state_json(&json!({"label":"Lan","usageCaps":{"daily5h":150}}), Some(&newest), &[], Some(&d), 401 * MIN);
        assert!(state["dailyUsed"]["daily5h"].as_f64().unwrap() > 159.0);
        assert!(state["dailyUsed"]["dailyWeek"].is_null());
    }

    #[test]
    fn the_day_reads_from_the_database_for_every_provider() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE managed_usage(id INTEGER PRIMARY KEY, account_id TEXT NOT NULL, recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, usage TEXT NOT NULL);").unwrap();
        crate::antigravity::usage::ensure_snapshots_table(&db).unwrap();
        let (start, end) = day_bounds_in(chrono::DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z").unwrap().timestamp_millis(), &chrono::Utc);
        assert_eq!(end - start, 24 * 3_600_000);
        let stamp = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).unwrap().format("%Y-%m-%d %H:%M:%S").to_string();
        let usage = |s: f64, w: f64| json!({"session":{"utilization":s,"resetsAt":"2026-12-10T15:00:00Z"},"weekly":{"utilization":w,"resetsAt":"2026-12-14T00:00:00Z"}}).to_string();
        for (at, s, w) in [(start - 600_000, 0.2, 0.40), (start + 600_000, 0.25, 0.42), (start + 7_200_000, 0.5, 0.45)] {
            db.execute("INSERT INTO managed_usage(account_id, recorded_at, usage) VALUES ('c', ?1, ?2)", rusqlite::params![stamp(at), usage(s, w)]).unwrap();
        }
        let claude = claude_day(&db, "c", start, end).unwrap();
        assert_eq!(claude.today.len(), 2);
        assert!(claude.today[0].at_ms < claude.today[1].at_ms, "oldest first");
        assert_eq!(claude.before.as_ref().unwrap().at_ms, start - 600_000);
        assert!((daily_week_used(&claude).unwrap() - 5.0).abs() < 1e-6);
        // Snapshot rows (Codex and Antigravity): the first row today is the start, and another account's rows are not read.
        for (acct, provider, at, fh, wk) in [("x", "codex", start - 60_000, 0.1, 0.30), ("x", "codex", start + 60_000, 0.2, 0.35), ("x", "codex", start + 3_600_000, 0.4, 0.38), ("y", "codex", start + 90_000, 0.9, 0.9), ("x", "antigravity", start + 90_000, 0.9, 0.9)] {
            db.execute(
                "INSERT INTO claude_limit_snapshots(provider, account_id, five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at, recorded_at) VALUES (?1, ?2, ?3, '2026-12-10T15:00:00Z', ?4, '2026-12-14T00:00:00Z', ?5)",
                rusqlite::params![provider, acct, fh, wk, stamp(at)],
            )
            .unwrap();
        }
        let codex = snapshot_day(&db, "codex", "x", start, end).unwrap();
        assert_eq!(codex.today.len(), 2);
        assert!(codex.before.is_none());
        assert!((daily_week_used(&codex).unwrap() - 3.0).abs() < 1e-6);
        assert!((daily_5h_used(&codex).unwrap() - 20.0).abs() < 1e-6);
        // An unknown provider has no readings, so nothing is ever held back.
        assert!(samples(&db, "cursor", "x").is_empty());
        assert_eq!(samples(&db, "antigravity", "x").len(), 1);
    }

    #[test]
    fn the_day_follows_the_clock_across_a_daylight_saving_change() {
        let zone = std::path::Path::new("/usr/share/zoneinfo/America/New_York");
        if !zone.exists() {
            return; // no tz database on this host
        }
        static TZ_LOCK: Mutex<()> = Mutex::new(());
        let _guard = TZ_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = std::env::var("TZ").ok();
        std::env::set_var("TZ", "America/New_York");
        let at = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap().timestamp_millis();
        // 8 March 2026: clocks go forward at 02:00, so the day is 23 hours. 1 November: they go back, 25 hours.
        let (s, e) = day_bounds(at("2026-03-08T15:00:00Z"));
        let spring = (e - s) / 3_600_000;
        let (s2, e2) = day_bounds(at("2026-11-01T15:00:00Z"));
        let autumn = (e2 - s2) / 3_600_000;
        let (s3, e3) = day_bounds(at("2026-06-15T15:00:00Z"));
        let plain = (e3 - s3) / 3_600_000;
        match before {
            Some(v) => std::env::set_var("TZ", v),
            None => std::env::remove_var("TZ"),
        }
        assert_eq!((spring, autumn, plain), (23, 25, 24));
        assert_eq!(s, at("2026-03-08T05:00:00Z"), "00:00 EST is 05:00 UTC");
    }

    #[test]
    fn an_unknown_provider_and_a_midnight_that_does_not_exist() {
        // A zone that skips 00:00: the day starts at the first moment after the gap.
        #[derive(Clone)]
        struct Skips;
        impl chrono::TimeZone for Skips {
            type Offset = chrono::FixedOffset;
            fn from_offset(_: &chrono::FixedOffset) -> Self { Skips }
            fn offset_from_local_date(&self, _: &chrono::NaiveDate) -> chrono::LocalResult<chrono::FixedOffset> { chrono::LocalResult::Single(chrono::FixedOffset::east_opt(0).unwrap()) }
            fn offset_from_local_datetime(&self, l: &chrono::NaiveDateTime) -> chrono::LocalResult<chrono::FixedOffset> {
                if l.time() < chrono::NaiveTime::from_hms_opt(1, 0, 0).unwrap() { chrono::LocalResult::None } else { chrono::LocalResult::Single(chrono::FixedOffset::east_opt(0).unwrap()) }
            }
            fn offset_from_utc_date(&self, _: &chrono::NaiveDate) -> chrono::FixedOffset { chrono::FixedOffset::east_opt(0).unwrap() }
            fn offset_from_utc_datetime(&self, _: &chrono::NaiveDateTime) -> chrono::FixedOffset { chrono::FixedOffset::east_opt(0).unwrap() }
        }
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z").unwrap().timestamp_millis();
        let (s, e) = day_bounds_in(now, &Skips);
        assert_eq!(s, chrono::DateTime::parse_from_rfc3339("2026-12-10T01:00:00Z").unwrap().timestamp_millis());
        assert_eq!(e - s, 24 * 3_600_000);
    }

    #[test]
    fn an_antigravity_group_reads_its_own_figures_for_the_daily_caps_too() {
        let db = Connection::open_in_memory().unwrap();
        crate::antigravity::usage::ensure_snapshots_table(&db).unwrap();
        let (start, _) = day_bounds(chrono::Utc::now().timestamp_millis());
        let stamp = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).unwrap().format("%Y-%m-%d %H:%M:%S").to_string();
        let extra = |u: f64| json!({"scoped":[{"label":"Claude and GPT models · Weekly","group":"Claude and GPT models","windowHours":168,"utilization":u,"resetsAt":"2099-01-05T00:00:00Z"}]}).to_string();
        // Gemini's weekly rises 0.40 → 0.45 over the day; the Claude and GPT group's 0.10 → 0.35.
        for (at, gemini, other) in [(start + 600_000, 0.40, 0.10), (start + 7_200_000, 0.45, 0.35)] {
            db.execute(
                "INSERT INTO claude_limit_snapshots(provider,account_id,weekly_util,weekly_resets_at,extra_json,recorded_at) VALUES('antigravity','a1',?1,'2099-01-05T00:00:00Z',?2,?3)",
                rusqlite::params![gemini, extra(other), stamp(at)],
            )
            .unwrap();
        }
        let now = start + 3 * 3_600_000;
        let record = json!({"id":"a1","label":"Lan","usageCaps":{"groups":{"gemini":{"dailyWeek":10},"claudeGpt":{"dailyWeek":10}}}});
        assert!(agy_block_for(&db, &record, Some("gemini-3-pro"), now).is_none(), "Gemini used 5 points of its week today, under 10");
        let b = agy_block_for(&db, &record, Some("claude-opus-4-5"), now).expect("the other group used 25 points");
        assert_eq!((b.window, b.cap), (Window::DailyWeek, 10));
        assert!((b.used - 25.0).abs() < 1e-6, "{}", b.used);
        let state = agy_state_for(&db, &record, now);
        assert_eq!(state["groups"]["claudeGpt"]["blocked"]["window"], "dailyWeek");
        assert!(state["groups"]["gemini"]["blocked"].is_null());
        assert_eq!(state["groups"]["claudeGpt"]["blocked"]["message"].as_str().unwrap().split(':').next(), Some("Lan (Claude and GPT models)"));
        // No caps, no reading: nothing is checked and nothing is held.
        assert!(agy_block_for(&db, &json!({"id":"a1"}), None, now).is_none());
        assert!(agy_block_for(&db, &json!({"id":"zz","usageCaps":{"groups":{"gemini":{"weekly":50}}}}), None, now).is_none());
    }

    // ---- The Daily guard as a source (ppm/232) --------------------------------------------------------------

    fn iso(t: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(t).unwrap().timestamp_millis()
    }
    fn zone(hours: i32) -> (impl Fn(i64) -> chrono::NaiveDate, impl Fn(chrono::NaiveDate) -> i64) {
        let off = chrono::FixedOffset::east_opt(hours * 3600).unwrap();
        (move |ms| chrono::DateTime::from_timestamp_millis(ms).unwrap().with_timezone(&off).date_naive(), move |d| midnight_in(d, &off))
    }
    fn weekly_sample(at: &str, util: f64, resets: &str) -> Sample {
        Sample { at_ms: iso(at), session: None, weekly: Some(Bucket { util, resets_ms: Some(iso(resets)) }), fable: None }
    }
    fn paced(provider: &str, record: &Value, sample: &Sample, now: &str, hours: i32) -> Option<CapBlock> {
        let (date_of, midnight_of) = zone(hours);
        pacing_block_in(provider, record, Some(sample), iso(now), &date_of, &midnight_of)
    }

    #[test]
    fn the_guard_is_off_unless_the_account_turned_it_on() {
        let sample = weekly_sample("2026-12-09T10:00:00Z", 0.7, "2026-12-14T00:00:00Z");
        for provider in ["claude", "antigravity"] {
            assert!(paced(provider, &json!({"id":"a"}), &sample, "2026-12-09T10:00:00Z", 0).is_none(), "{provider}: no key means off");
            assert!(paced(provider, &json!({"id":"a","dailyGuardEnabled":false}), &sample, "2026-12-09T10:00:00Z", 0).is_none());
            assert!(paced(provider, &json!({"id":"a","dailyGuardEnabled":true}), &sample, "2026-12-09T10:00:00Z", 0).is_some());
        }
    }

    /// Wednesday 60% allowed, 70% used: held until Thursday 00:00 local, with the guard's own words.
    #[test]
    fn a_paced_account_is_held_until_the_midnight_its_cap_passes_the_use() {
        let on = json!({"id":"a","label":"Lan","dailyGuardEnabled":true});
        let sample = weekly_sample("2026-12-09T10:00:00Z", 0.7, "2026-12-14T00:00:00Z");
        let b = paced("claude", &on, &sample, "2026-12-09T10:05:00Z", 0).unwrap();
        assert_eq!((b.window, b.cap, b.early), (Window::Pacing, 60, false));
        assert!((b.used - 70.0).abs() < 1e-9);
        assert_eq!(b.resets_ms, Some(iso("2026-12-10T00:00:00Z")));
        let text = describe("Lan", &b, iso("2026-12-09T10:05:00Z"));
        assert!(text.starts_with("Lan: Daily guard reached: 70% used; weekday 3/5 allows 60%."), "{text}");
        // The week's last weekday allows everything: nothing is held on Friday, and a spent week is the reset's to lift.
        assert!(paced("claude", &on, &sample, "2026-12-11T10:00:00Z", 0).is_none());
    }

    #[test]
    fn a_reading_without_a_running_weekly_window_paces_nothing() {
        let on = json!({"id":"a","dailyGuardEnabled":true});
        let none = Sample { at_ms: iso("2026-12-09T10:00:00Z"), session: Some(Bucket { util: 0.9, resets_ms: None }), weekly: None, fable: None };
        assert!(paced("claude", &on, &none, "2026-12-09T10:00:00Z", 0).is_none(), "no weekly figure");
        let no_reset = Sample { weekly: Some(Bucket { util: 0.9, resets_ms: None }), ..none.clone() };
        assert!(paced("claude", &on, &no_reset, "2026-12-09T10:00:00Z", 0).is_none(), "no reset time");
        let over = weekly_sample("2026-12-09T10:00:00Z", 0.9, "2026-12-09T11:00:00Z");
        assert!(paced("claude", &on, &over, "2026-12-09T12:00:00Z", 0).is_none(), "that week has reset");
    }

    #[test]
    fn the_guard_and_a_cap_hold_for_the_longer_of_the_two() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE managed_usage(id INTEGER PRIMARY KEY, account_id TEXT NOT NULL, recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, usage TEXT NOT NULL);").unwrap();
        // A week that runs for 3 more days; 95% used is over any weekday's cap this far in.
        let now = chrono::Utc::now().timestamp_millis();
        let resets = chrono::DateTime::from_timestamp_millis(now + 3 * 86_400_000).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let stamp = chrono::DateTime::from_timestamp_millis(now - 60_000).unwrap().format("%Y-%m-%d %H:%M:%S").to_string();
        let usage = json!({"session":{"utilization":0.1,"resetsAt":null},"weekly":{"utilization":0.95,"resetsAt":resets}}).to_string();
        db.execute("INSERT INTO managed_usage(account_id, recorded_at, usage) VALUES ('c', ?1, ?2)", rusqlite::params![stamp, usage]).unwrap();
        let day = super::super::daily_guard::state_at(0.95, iso(&resets), now, &super::super::daily_guard::host_date).unwrap().day;
        let held = |record: Value, provider: &str| block_for(&db, provider, &record, now, false);
        // Off: nothing holds it. On: the guard does (unless the week's last weekday allows everything).
        assert!(held(json!({"id":"c"}), "claude").is_none());
        let on = held(json!({"id":"c","dailyGuardEnabled":true}), "claude");
        assert_eq!(on.is_some(), day < 5, "day {day}");
        // Codex's own path applies its guard; block_for never adds one for it.
        assert!(held(json!({"id":"c","dailyGuardEnabled":true}), "codex").is_none());
        // A weekly cap already reached lasts until the week resets, which is later than a midnight.
        if day < 5 {
            let both = held(json!({"id":"c","dailyGuardEnabled":true,"usageCaps":{"weekly":90}}), "claude").unwrap();
            assert_eq!(both.window, Window::Weekly);
            let only_cap = held(json!({"id":"c","usageCaps":{"weekly":90}}), "claude").unwrap();
            assert_eq!(only_cap.window, Window::Weekly);
            // The guard alone, with a cap that is not reached: the guard holds.
            let guard_only = held(json!({"id":"c","dailyGuardEnabled":true,"usageCaps":{"weekly":99}}), "claude").unwrap();
            assert_eq!(guard_only.window, Window::Pacing);
            assert!(guard_only.pacing.is_some() && !guard_only.early);
        }
    }

    #[test]
    fn a_refusal_for_the_guard_alone_does_not_tell_the_user_to_raise_a_cap() {
        let sample = weekly_sample("2026-12-09T10:00:00Z", 0.7, "2026-12-14T00:00:00Z");
        let b = paced("claude", &json!({"id":"a","dailyGuardEnabled":true}), &sample, "2026-12-09T10:05:00Z", 0).unwrap();
        let text = refusal_message("Claude", &[("Lan".into(), b)], iso("2026-12-09T10:05:00Z"));
        assert!(text.starts_with("Every Claude account is at its usage cap.\nLan: Daily guard reached:"), "{text}");
        assert!(!text.contains("Raise a cap"), "{text}");
        assert!(is_refusal(&crate::api::Failure(REFUSAL_STATUS, text)));
    }

    #[test]
    fn antigravity_is_paced_per_group_and_a_model_it_does_not_know_is_not() {
        let db = Connection::open_in_memory().unwrap();
        crate::antigravity::usage::ensure_snapshots_table(&db).unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let resets = chrono::DateTime::from_timestamp_millis(now + 3 * 86_400_000).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let stamp = chrono::DateTime::from_timestamp_millis(now - 60_000).unwrap().format("%Y-%m-%d %H:%M:%S").to_string();
        let extra = json!({"scoped":[{"label":"Claude and GPT models · Weekly","group":"Claude and GPT models","windowHours":168,"utilization":0.0,"resetsAt":resets}]}).to_string();
        // Gemini's week is nearly spent, the Claude and GPT group's is untouched.
        db.execute(
            "INSERT INTO claude_limit_snapshots(provider,account_id,weekly_util,weekly_resets_at,extra_json,recorded_at) VALUES('antigravity','a1',0.95,?1,?2,?3)",
            rusqlite::params![resets, extra, stamp],
        )
        .unwrap();
        let day = super::super::daily_guard::state_at(0.95, iso(&resets), now, &super::super::daily_guard::host_date).unwrap().day;
        let on = json!({"id":"a1","dailyGuardEnabled":true});
        assert_eq!(agy_block_for(&db, &on, Some("gemini-3-pro"), now).is_some(), day < 5, "Gemini 95% used");
        assert!(agy_block_for(&db, &on, Some("claude-opus-4-5"), now).is_none(), "its own group is at 0%");
        assert_eq!(agy_block_for(&db, &on, None, now).is_some(), day < 5, "no model is the Gemini group");
        assert!(agy_block_for(&db, &on, Some("llama-9"), now).is_none(), "an unknown model names no group");
        assert!(agy_block_for(&db, &json!({"id":"a1"}), Some("gemini-3-pro"), now).is_none(), "off by default");
    }

    #[test]
    fn the_antigravity_usage_answer_carries_each_group_that_has_a_weekly_window() {
        let now = iso("2026-12-09T10:00:00Z");
        let usage = json!({
            "weekly":{"utilization":0.7,"windowHours":168,"resetsAt":"2026-12-14T00:00:00Z"},
            "weeklyScoped":[{"label":"Claude and GPT models · Weekly","group":"Claude and GPT models","windowHours":168,"utilization":0.1,"resetsAt":"2026-12-14T00:00:00Z"}]
        });
        let json = agy_pacing_json(&json!({"id":"a1","dailyGuardEnabled":true}), &usage, now).unwrap();
        assert_eq!(json["enabled"], true);
        assert_eq!(json["used"], 0.7);
        assert_eq!(json["groups"]["claudeGpt"]["used"], 0.1);
        assert!(json["groups"]["gemini"]["message"].as_str().unwrap().starts_with("Daily guard reached"));
        assert_eq!(agy_pacing_json(&json!({"id":"a1"}), &usage, now).unwrap()["enabled"], false);
        // No weekly window anywhere: nothing to show, so nothing is shown.
        assert!(agy_pacing_json(&json!({"id":"a1"}), &json!({"session":{"utilization":0.2,"resetsAt":"2026-12-09T15:00:00Z"}}), now).is_none());
    }
}
