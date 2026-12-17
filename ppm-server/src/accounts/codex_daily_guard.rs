//! TS `src/shared/codex-daily-guard.ts`: pacing for a plan that only exposes a weekly bucket, one fifth of it per
//! weekday. The week is cut into 24h slots counted back from the bucket's reset, and a slot's weekday is its UTC
//! weekday on every client, so the cap rises only on Monday to Friday slots.
use serde_json::Value;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const WEEK_DAYS: i64 = 7;
const WORK_DAYS: i64 = 5;

pub(crate) struct DailyGuardState {
    pub day: i64,
    pub cap: f64,
    pub used: f64,
    pub blocked: bool,
}

/// `dailyGuardState(bucket, now)`: `None` unless `bucket` is a 168h window that has started and not yet reset.
pub(crate) fn state(bucket: &Value, now_ms: i64) -> Option<DailyGuardState> {
    if bucket["windowHours"].as_f64() != Some(168.0) {
        return None;
    }
    let resets_at = chrono::DateTime::parse_from_rfc3339(bucket["resetsAt"].as_str()?).ok()?.timestamp_millis();
    if resets_at <= now_ms {
        return None;
    }
    let started_at = resets_at - WEEK_DAYS * DAY_MS;
    if now_ms < started_at {
        return None;
    }
    let elapsed_slot = (WEEK_DAYS - 1).min((now_ms - started_at).div_euclid(DAY_MS));
    // 1970-01-01 was a Thursday; `getUTCDay()` counts Sunday as 0.
    let day = (0..=elapsed_slot)
        .filter(|slot| !matches!((started_at + slot * DAY_MS).div_euclid(DAY_MS).wrapping_add(4).rem_euclid(7), 0 | 6))
        .count() as i64;
    let cap = day as f64 / WORK_DAYS as f64;
    let used = bucket["utilization"].as_f64()?;
    Some(DailyGuardState { day, cap, used, blocked: used >= cap })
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

/// The guard's verdict on one account's usage (`quota`'s shape). By default pacing is for plans that only expose the
/// weekly bucket: a Plus account's separate five-hour window is already the short-term control and must not gain this
/// row. An account whose record sets `paceWithSession` paces its week even beside a five-hour window, because that
/// window protects an afternoon, not the week.
pub(crate) fn verdict(quota: &Value, now_ms: i64, pace_with_session: bool) -> Option<DailyGuardState> {
    if !pace_with_session && !quota["session"].is_null() {
        return None;
    }
    state(&quota["weekly"], now_ms)
}

/// Whether the account's record asks the guard to pace the week even when the account also reports a five-hour window.
pub(crate) fn paces_with_session(record: &Value) -> bool {
    record["paceWithSession"] == true
}

/// Why a guard that is switched on does nothing for this reading: the account reports a five-hour window and has not
/// asked to be paced beside it. `None` when the guard is off, applies, or has no weekly reading to pace.
pub(crate) fn inactive_reason(record: &Value, quota: &Value) -> Option<&'static str> {
    if record["dailyGuardEnabled"] == false || paces_with_session(record) {
        return None;
    }
    if !quota["session"].is_null() && !quota["weekly"].is_null() {
        return Some("Daily guard is on but not applied: this account reports a 5-hour window, which the guard leaves alone. Turn on \"Pace the week beside the 5-hour window\" to apply it.");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(iso: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(iso).unwrap().timestamp_millis()
    }

    fn weekly(resets_at: &str, utilization: f64) -> Value {
        json!({"utilization":utilization,"windowHours":168.0,"resetsAt":resets_at})
    }

    /// The week started Monday 2026-12-07 00:00Z: Monday allows 20%, Friday 100%, the weekend stays at 100%.
    #[test]
    fn the_cap_rises_by_a_fifth_on_each_weekday() {
        let bucket = weekly("2026-12-14T00:00:00Z", 0.2);
        let monday = state(&bucket, at("2026-12-07T10:00:00Z")).unwrap();
        assert_eq!((monday.day, monday.cap, monday.blocked), (1, 0.2, true));
        let tuesday = state(&bucket, at("2026-12-08T10:00:00Z")).unwrap();
        assert_eq!((tuesday.day, tuesday.blocked), (2, false));
        let saturday = state(&weekly("2026-12-14T00:00:00Z", 0.99), at("2026-12-12T10:00:00Z")).unwrap();
        assert_eq!((saturday.day, saturday.cap, saturday.blocked), (5, 1.0, false));
    }

    /// A week that starts on a Saturday spends its first two slots on the weekend: the cap is 0 until Monday.
    #[test]
    fn a_weekend_start_allows_nothing_until_monday() {
        let bucket = weekly("2026-12-12T00:00:00Z", 0.0);
        let saturday = state(&bucket, at("2026-12-05T12:00:00Z")).unwrap();
        assert_eq!((saturday.day, saturday.cap, saturday.blocked), (0, 0.0, true));
        let monday = state(&bucket, at("2026-12-07T12:00:00Z")).unwrap();
        assert_eq!((monday.day, monday.blocked), (1, false));
    }

    #[test]
    fn only_a_running_168h_window_is_paced() {
        let now = at("2026-12-08T10:00:00Z");
        assert!(state(&json!({"utilization":1.0,"windowHours":5.0,"resetsAt":"2026-12-14T00:00:00Z"}), now).is_none());
        assert!(state(&weekly("2026-12-08T09:00:00Z", 1.0), now).is_none(), "already reset");
        assert!(state(&weekly("2026-12-20T00:00:00Z", 1.0), now).is_none(), "not started");
        assert!(state(&weekly("", 1.0), now).is_none());
        assert!(state(&Value::Null, now).is_none());
    }

    #[test]
    fn a_plan_with_a_five_hour_window_is_not_paced() {
        let now = at("2026-12-07T10:00:00Z");
        let weekly_only = json!({"weekly":weekly("2026-12-14T00:00:00Z", 1.0)});
        assert!(verdict(&weekly_only, now, false).unwrap().blocked);
        let plus = json!({"session":{"utilization":0.1,"windowHours":5.0},"weekly":weekly("2026-12-14T00:00:00Z", 1.0)});
        assert!(verdict(&plus, now, false).is_none());
    }

    /// `paceWithSession` makes the guard hold the week beside a five-hour window, with the same cap table.
    #[test]
    fn pacing_with_a_session_window_applies_the_same_cap_table() {
        let monday = at("2026-12-07T10:00:00Z");
        let two_windows = |used: f64| json!({"session":{"utilization":0.1,"windowHours":5.0},"weekly":weekly("2026-12-14T00:00:00Z", used)});
        let blocked = verdict(&two_windows(0.3), monday, true).unwrap();
        assert_eq!((blocked.day, blocked.cap, blocked.blocked), (1, 0.2, true));
        assert!(!verdict(&two_windows(0.1), monday, true).unwrap().blocked);
        let friday = at("2026-12-11T10:00:00Z");
        assert!(!verdict(&two_windows(0.99), friday, true).unwrap().blocked);
        // A weekly-only account is paced the same with or without the flag.
        let weekly_only = json!({"weekly":weekly("2026-12-14T00:00:00Z", 0.3)});
        assert_eq!(verdict(&weekly_only, monday, true).unwrap().blocked, verdict(&weekly_only, monday, false).unwrap().blocked);
    }

    #[test]
    fn the_flag_is_read_from_the_record_and_missing_means_off() {
        assert!(!paces_with_session(&json!({})));
        assert!(!paces_with_session(&json!({"paceWithSession":false})));
        assert!(paces_with_session(&json!({"paceWithSession":true})));
    }

    /// The notice appears only when the guard is on, the account has both windows and the flag is off.
    #[test]
    fn an_inert_guard_is_named_and_an_active_or_off_one_is_not() {
        let both = json!({"session":{"utilization":0.1},"weekly":weekly("2026-12-14T00:00:00Z", 0.3)});
        let weekly_only = json!({"weekly":weekly("2026-12-14T00:00:00Z", 0.3)});
        let on = json!({"dailyGuardEnabled":true});
        assert!(inactive_reason(&on, &both).unwrap().contains("not applied"));
        assert!(inactive_reason(&json!({}), &both).is_some(), "a record with no field counts as on");
        assert!(inactive_reason(&on, &weekly_only).is_none());
        assert!(inactive_reason(&json!({"dailyGuardEnabled":false}), &both).is_none());
        assert!(inactive_reason(&json!({"dailyGuardEnabled":true,"paceWithSession":true}), &both).is_none());
        assert!(inactive_reason(&on, &json!({"session":{"utilization":0.1}})).is_none(), "nothing weekly to pace");
    }

    #[test]
    fn the_message_is_ts_dailyguardmessage() {
        let state = state(&weekly("2026-12-14T00:00:00Z", 0.6), at("2026-12-09T10:00:00Z")).unwrap();
        assert_eq!(
            message(&state),
            "Daily guard reached: 60% used; weekday 3/5 allows 60%. The cap increases on weekdays only. Turn off Daily guard on this account to continue."
        );
    }
}
