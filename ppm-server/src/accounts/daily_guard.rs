//! TS `src/shared/codex-daily-guard.ts`: pacing for a plan that only exposes a weekly bucket, one fifth of it per
//! weekday. The week runs from `resetsAt − 7 days`; a weekday (Monday to Friday, by the machine's own calendar) opens
//! its fifth at 00:00 local, and the day the week started on counts from the start. ppm/232: the allowance used to rise
//! with 24h slots counted back from the reset and a UTC weekday, so a week that reset on Sunday 07:28Z kept its first
//! "Sunday" slot until Monday 07:28Z (14:28 in Vietnam) and refused every turn on Monday morning.
use chrono::{Datelike, NaiveDate, Weekday};
use serde_json::Value;

const WORK_DAYS: i64 = 5;
const MINUTE_MS: i64 = 60_000;
const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DailyGuardState {
    pub day: i64,
    pub cap: f64,
    pub used: f64,
    pub blocked: bool,
    /// The weekly window's reset, to the minute.
    pub resets_at: i64,
}

/// The calendar date `ms` falls on in the machine's time zone. Production reads the operating system's zone; the
/// account clock (`codex_accounts::StateStore::local_date`) hands this to the guard, and a test picks the zone.
pub(crate) fn host_date(ms: i64) -> NaiveDate {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().with_timezone(&chrono::Local).date_naive()
}

/// `dailyGuardState(bucket, now)`: `None` unless `bucket` is a 168h window that has started and not yet reset.
/// `date_of` maps an instant to its local calendar date. `day` counts the Monday-to-Friday dates from the one holding
/// the week's start up to today, at most five; the reset time is read to the nearest minute, because Codex reports it
/// a few seconds apart between reads and a start next to midnight would otherwise move a day.
pub(crate) fn state(bucket: &Value, now_ms: i64, date_of: &dyn Fn(i64) -> NaiveDate) -> Option<DailyGuardState> {
    if bucket["windowHours"].as_f64() != Some(168.0) {
        return None;
    }
    let reported = chrono::DateTime::parse_from_rfc3339(bucket["resetsAt"].as_str()?).ok()?.timestamp_millis();
    state_at(bucket["utilization"].as_f64()?, reported, now_ms, date_of)
}

/// The same from a reading already split into its figures: `used` is 0-1 and `resets_ms` the reported reset time of
/// the weekly window (Claude's and Antigravity's readings, stored as numbers, come this way).
pub(crate) fn state_at(used: f64, resets_ms: i64, now_ms: i64, date_of: &dyn Fn(i64) -> NaiveDate) -> Option<DailyGuardState> {
    let resets_at = (resets_ms + MINUTE_MS / 2).div_euclid(MINUTE_MS) * MINUTE_MS;
    if resets_at <= now_ms {
        return None;
    }
    let started_at = resets_at - WEEK_MS;
    if now_ms < started_at {
        return None;
    }
    let day = weekdays_through(started_at, date_of(now_ms), date_of);
    let cap = day as f64 / WORK_DAYS as f64;
    Some(DailyGuardState { day, cap, used, blocked: used >= cap, resets_at })
}

/// Mon-Fri dates from the one holding `started_at` up to `today`, at most five.
fn weekdays_through(started_at: i64, today: NaiveDate, date_of: &dyn Fn(i64) -> NaiveDate) -> i64 {
    let mut date = date_of(started_at);
    let mut day = 0;
    while date <= today {
        if !matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {
            day += 1;
        }
        match date.succ_opt() {
            Some(next) => date = next,
            None => break,
        }
    }
    day.min(WORK_DAYS)
}

/// When a held account may serve again: 00:00 local of the first date whose cap rises above what is used, or the
/// weekly reset when that comes first (`midnight_of` is the instant a local date begins).
pub(crate) fn frees_up_ms(state: &DailyGuardState, now_ms: i64, date_of: &dyn Fn(i64) -> NaiveDate, midnight_of: &dyn Fn(NaiveDate) -> i64) -> i64 {
    let started_at = state.resets_at - WEEK_MS;
    let mut date = date_of(now_ms);
    for _ in 0..8 {
        let Some(next) = date.succ_opt() else { break };
        date = next;
        let at = midnight_of(date);
        if at >= state.resets_at {
            break;
        }
        if weekdays_through(started_at, date, date_of) as f64 / WORK_DAYS as f64 > state.used {
            return at;
        }
    }
    state.resets_at
}

/// Whether the guard is on for `record`. A Codex account that never carried the switch is on (the way it has always
/// been), Claude and Antigravity are off until it is turned on.
pub(crate) fn enabled(provider: &str, record: &Value) -> bool {
    match record["dailyGuardEnabled"].as_bool() {
        Some(on) => on,
        None => provider == "codex", // provider-lint: allow(the Codex default of an account record that never carried the switch)
    }
}

/// `dailyGuardMessage(state)`.
pub(crate) fn message(state: &DailyGuardState) -> String {
    format!(
        "Daily guard reached: {}% used; weekday {}/5 allows {}%. The cap increases on weekdays only. Turn off Daily guard on this account to continue.",
        (state.used * 100.0).round(),
        state.day,
        (state.cap * 100.0).round()
    )
}

/// The guard's verdict on one account's usage (`quota`'s shape): any account that reports a weekly window is paced, a
/// separate five-hour window beside it or not.
pub(crate) fn verdict(quota: &Value, now_ms: i64, date_of: &dyn Fn(i64) -> NaiveDate) -> Option<DailyGuardState> {
    state(&quota["weekly"], now_ms, date_of)
}

/// The `dailyGuard` object of a usage answer (the same keys for every provider; Android and the web read them).
pub(crate) fn usage_json(enabled: bool, state: &DailyGuardState) -> Value {
    serde_json::json!({"enabled":enabled,"day":state.day,"cap":state.cap,"used":state.used,"blocked":state.blocked,"message":message(state)})
}

/// The log line for a turn the guard refused (ppm/232): which chat and account, never the account's label or e-mail.
pub(crate) fn refusal_log(session: &str, account: &str, state: &DailyGuardState) -> String {
    let short = |s: &str| s.chars().take(8).collect::<String>();
    format!(
        "session={} refused by daily guard: account={} used={}% cap={}% weekday={}/5",
        if session.is_empty() { "-".to_owned() } else { short(session) },
        short(account),
        (state.used * 100.0).round(),
        (state.cap * 100.0).round(),
        state.day
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(iso: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(iso).unwrap().timestamp_millis()
    }

    /// The date `ms` falls on in a zone `hours` east of UTC.
    fn zone(hours: i32) -> impl Fn(i64) -> NaiveDate {
        let offset = chrono::FixedOffset::east_opt(hours * 3600).unwrap();
        move |ms| chrono::DateTime::from_timestamp_millis(ms).unwrap().with_timezone(&offset).date_naive()
    }

    fn weekly(resets_at: &str, utilization: f64) -> Value {
        json!({"utilization":utilization,"windowHours":168.0,"resetsAt":resets_at})
    }

    /// The week started Monday 2026-12-07 00:00Z: Monday allows 20%, Friday 100%, the weekend stays at 100%.
    #[test]
    fn the_cap_rises_by_a_fifth_on_each_weekday() {
        let utc = zone(0);
        let bucket = weekly("2026-12-14T00:00:00Z", 0.2);
        let monday = state(&bucket, at("2026-12-07T10:00:00Z"), &utc).unwrap();
        assert_eq!((monday.day, monday.cap, monday.blocked), (1, 0.2, true));
        let tuesday = state(&bucket, at("2026-12-08T10:00:00Z"), &utc).unwrap();
        assert_eq!((tuesday.day, tuesday.blocked), (2, false));
        let saturday = state(&weekly("2026-12-14T00:00:00Z", 0.99), at("2026-12-12T10:00:00Z"), &utc).unwrap();
        assert_eq!((saturday.day, saturday.cap, saturday.blocked), (5, 1.0, false));
    }

    /// A week that starts on a Saturday spends its first two dates on the weekend: the cap is 0 until Monday.
    #[test]
    fn a_weekend_start_allows_nothing_until_monday() {
        let utc = zone(0);
        let bucket = weekly("2026-12-12T00:00:00Z", 0.0);
        let saturday = state(&bucket, at("2026-12-05T12:00:00Z"), &utc).unwrap();
        assert_eq!((saturday.day, saturday.cap, saturday.blocked), (0, 0.0, true));
        assert_eq!(state(&bucket, at("2026-12-06T23:59:59Z"), &utc).unwrap().day, 0);
        let monday = state(&bucket, at("2026-12-07T00:00:00Z"), &utc).unwrap();
        assert_eq!((monday.day, monday.blocked), (1, false));
    }

    /// ppm/232, 21/12: the week resets Sunday 07:28:49Z (14:28 in Vietnam). Monday morning there was still the first
    /// 24h slot, a "Sunday", with a cap of 0%; by the calendar Monday opens its fifth at 00:00 local.
    #[test]
    fn monday_morning_in_vietnam_allows_a_fifth_in_the_week_that_resets_on_sunday_afternoon() {
        let vn = zone(7);
        let bucket = weekly("2026-12-27T07:28:49Z", 0.08);
        let session = state(&bucket, at("2026-12-21T03:17:00Z"), &vn).unwrap();
        assert_eq!((session.day, session.cap, session.blocked), (1, 0.2, false), "Monday 10:17 local");
        assert_eq!(state(&bucket, at("2026-12-20T16:59:59Z"), &vn).unwrap().day, 0, "Sunday 23:59:59 local");
        assert!(state(&bucket, at("2026-12-20T16:59:59Z"), &vn).unwrap().blocked);
        assert_eq!(state(&bucket, at("2026-12-20T17:00:00Z"), &vn).unwrap().day, 1, "Monday 00:00 local");
        for (iso, day) in [("2026-12-22T12:00:00Z", 2), ("2026-12-23T12:00:00Z", 3), ("2026-12-24T12:00:00Z", 4), ("2026-12-25T12:00:00Z", 5), ("2026-12-27T07:00:00Z", 5)] {
            assert_eq!(state(&bucket, at(iso), &vn).unwrap().day, day, "{iso}");
        }
    }

    /// A week that starts on Wednesday afternoon holds six weekday dates before it resets: the sixth keeps Friday's
    /// 100%, never a sixth fifth.
    #[test]
    fn a_midweek_start_stops_at_five_fifths() {
        let vn = zone(7);
        // Starts Wednesday 2026-12-09 14:28 local, resets Wednesday 2026-12-16 14:28 local.
        let bucket = weekly("2026-12-16T07:28:00Z", 0.5);
        let days: Vec<i64> = ["2026-12-09T08:00:00Z", "2026-12-10T08:00:00Z", "2026-12-11T08:00:00Z", "2026-12-12T08:00:00Z", "2026-12-14T08:00:00Z", "2026-12-15T08:00:00Z", "2026-12-16T05:00:00Z"]
            .iter()
            .map(|iso| state(&bucket, at(iso), &vn).unwrap().day)
            .collect();
        assert_eq!(days, [1, 2, 3, 3, 4, 5, 5]);
    }

    /// The date the week starts on counts from the start even when little of it is left.
    #[test]
    fn the_first_date_counts_from_the_start_even_late_in_the_day() {
        let vn = zone(7);
        // Starts Friday 2026-12-11 23:50 local.
        let bucket = weekly("2026-12-18T16:50:00Z", 0.0);
        assert_eq!(state(&bucket, at("2026-12-11T16:50:00Z"), &vn).unwrap().day, 1);
        assert_eq!(state(&bucket, at("2026-12-13T12:00:00Z"), &vn).unwrap().day, 1, "the weekend adds nothing");
    }

    /// Codex reads `resetsAt` a few seconds apart; a start next to local midnight must not move a day.
    #[test]
    fn a_reset_a_few_seconds_off_gives_the_same_day() {
        let vn = zone(7);
        // The week starts Thursday 2026-12-24 00:00 local; read 3 s early, the start would fall on Wednesday.
        let now = at("2026-12-23T17:30:00Z");
        for reset in ["2026-12-30T16:59:57Z", "2026-12-30T17:00:00Z", "2026-12-30T17:00:03Z"] {
            let st = state(&weekly(reset, 0.0), now, &vn).unwrap();
            assert_eq!(st.day, 1, "{reset}");
        }
    }

    /// A zone whose offset changes in the week still counts calendar dates, never 24h blocks.
    #[test]
    fn a_clock_change_inside_the_week_still_gives_five_fifths() {
        // East 0 until Wednesday 2026-12-09 12:00Z, then east 1 (a spring-forward).
        let shifting = |ms: i64| {
            let offset = if ms < at("2026-12-09T12:00:00Z") { 0 } else { 3600 };
            chrono::DateTime::from_timestamp_millis(ms).unwrap().with_timezone(&chrono::FixedOffset::east_opt(offset).unwrap()).date_naive()
        };
        let bucket = weekly("2026-12-14T00:00:00Z", 0.0);
        assert_eq!(state(&bucket, at("2026-12-07T01:00:00Z"), &shifting).unwrap().day, 1);
        assert_eq!(state(&bucket, at("2026-12-09T23:30:00Z"), &shifting).unwrap().day, 4, "Thursday 00:30 local");
        assert_eq!(state(&bucket, at("2026-12-13T23:00:00Z"), &shifting).unwrap().day, 5);
    }

    #[test]
    fn the_host_date_is_the_operating_systems_local_date() {
        let ms = at("2026-12-20T17:30:00Z");
        let expected = chrono::TimeZone::timestamp_millis_opt(&chrono::Local, ms).unwrap().date_naive();
        assert_eq!(host_date(ms), expected);
    }

    #[test]
    fn only_a_running_168h_window_is_paced() {
        let utc = zone(0);
        let now = at("2026-12-08T10:00:00Z");
        assert!(state(&json!({"utilization":1.0,"windowHours":5.0,"resetsAt":"2026-12-14T00:00:00Z"}), now, &utc).is_none());
        assert!(state(&weekly("2026-12-08T09:00:00Z", 1.0), now, &utc).is_none(), "already reset");
        assert!(state(&weekly("2026-12-20T00:00:00Z", 1.0), now, &utc).is_none(), "not started");
        assert!(state(&weekly("", 1.0), now, &utc).is_none());
        assert!(state(&Value::Null, now, &utc).is_none());
    }

    /// Anh's choice (ppm/232): every account that reports a weekly window is paced, a five-hour window beside it or not.
    #[test]
    fn a_plan_with_a_five_hour_window_is_paced_too() {
        let utc = zone(0);
        let now = at("2026-12-07T10:00:00Z");
        let weekly_only = json!({"weekly":weekly("2026-12-14T00:00:00Z", 1.0)});
        assert!(verdict(&weekly_only, now, &utc).unwrap().blocked);
        let plus = json!({"session":{"utilization":0.1,"windowHours":5.0},"weekly":weekly("2026-12-14T00:00:00Z", 1.0)});
        assert!(verdict(&plus, now, &utc).unwrap().blocked);
        assert!(verdict(&json!({"session":{"utilization":0.1,"windowHours":5.0}}), now, &utc).is_none(), "no weekly bucket, no guard");
    }

    /// Claude and Antigravity are off until switched on; a Codex account that never carried the switch stays on.
    #[test]
    fn the_switch_defaults_by_provider() {
        let none = json!({"id":"a"});
        assert!(enabled("codex", &none));
        assert!(!enabled("claude", &none));
        assert!(!enabled("antigravity", &none));
        assert!(enabled("claude", &json!({"dailyGuardEnabled":true})));
        assert!(!enabled("codex", &json!({"dailyGuardEnabled":false})));
    }

    fn midnight_utc(zone_hours: i64) -> impl Fn(NaiveDate) -> i64 {
        move |d| d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp_millis() - zone_hours * 3_600_000
    }

    /// The account is free at 00:00 local of the first weekday whose cap is above what is used, not the next midnight.
    #[test]
    fn it_frees_up_at_the_first_midnight_whose_cap_is_above_the_use() {
        let utc = zone(0);
        // Week from Monday 2026-12-07 00:00Z; Wednesday 40% allowed... Monday 20, Tuesday 40, Wednesday 60.
        let bucket = weekly("2026-12-14T00:00:00Z", 0.7);
        let now = at("2026-12-08T10:00:00Z"); // Tuesday: cap 40%, used 70%
        let st = state(&bucket, now, &utc).unwrap();
        assert!(st.blocked);
        // Wednesday 60% and Thursday 80%: used 70% is still blocked on Wednesday, free from Thursday 00:00.
        assert_eq!(frees_up_ms(&st, now, &utc, &midnight_utc(0)), at("2026-12-10T00:00:00Z"));
        let near = state(&weekly("2026-12-14T00:00:00Z", 0.5), now, &utc).unwrap();
        assert_eq!(frees_up_ms(&near, now, &utc, &midnight_utc(0)), at("2026-12-09T00:00:00Z"), "50% is below Wednesday's 60%");
    }

    /// With no weekday left, the weekly reset is what frees the account.
    #[test]
    fn the_weekly_reset_frees_it_when_it_comes_first() {
        let utc = zone(0);
        let now = at("2026-12-11T10:00:00Z"); // Friday: 100%
        let st = state(&weekly("2026-12-14T00:00:00Z", 1.0), now, &utc).unwrap();
        assert_eq!(frees_up_ms(&st, now, &utc, &midnight_utc(0)), at("2026-12-14T00:00:00Z"));
    }

    #[test]
    fn the_message_is_ts_dailyguardmessage() {
        let state = state(&weekly("2026-12-14T00:00:00Z", 0.6), at("2026-12-09T10:00:00Z"), &zone(0)).unwrap();
        assert_eq!(
            message(&state),
            "Daily guard reached: 60% used; weekday 3/5 allows 60%. The cap increases on weekdays only. Turn off Daily guard on this account to continue."
        );
    }

    /// ppm/232: the line names the chat and the account by their first eight characters and carries no label.
    #[test]
    fn the_refusal_log_line_names_no_label_or_e_mail() {
        let st = DailyGuardState { day: 0, cap: 0.0, used: 0.08, blocked: true, resets_at: 0 };
        let line = refusal_log("3b70514b-1cb8-41e8-90d5-922dbfc9f970", "cffcf3bc-6d2c-4077-9f36-554184b4ec01", &st);
        assert_eq!(line, "session=3b70514b refused by daily guard: account=cffcf3bc used=8% cap=0% weekday=0/5");
        assert_eq!(refusal_log("", "cffcf3bc-6d2c", &st), "session=- refused by daily guard: account=cffcf3bc used=8% cap=0% weekday=0/5");
    }
}
