//! A reserve of each Codex account's weekly window, kept for work only Codex can do (images, video, screenplay and
//! video scripts). Ordinary work (code, tests, review, ops) may spend the weekly bucket only up to `100 - percent`;
//! reserved work may spend all of it. The reserve is a share of the week, unlike the daily guard's per-weekday pacing.
//!
//! The reserve is waived for the last two days before a reset when more than `percent` of the week is still left. The
//! waiver is a latch: it is decided once, from the first reading taken inside those two days, and then holds until the
//! week resets. Read continuously, "more than the reserve is left" would hand the reserve back and take it again as
//! soon as ordinary work had spent down to it, which is no waiver at all.
//!
//! A chat the user opened by hand is never blocked (`WorkClass::UserOwned`); it only gets a notice.
use rusqlite::Connection;
use serde_json::{json, Value};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// The share of the weekly window kept for reserved work when an account does not say otherwise: none. A reserve is a
/// choice one person makes about their own week, so nothing is held back, moved or refused until an account sets one.
pub(crate) const DEFAULT_PERCENT: u8 = 0;
/// How long before the reset the waiver is decided.
pub(crate) const WAIVE_DAYS: i64 = 2;
/// A reset time this close to another names the same week (readings give it to the millisecond, but not always the
/// same one).
const SAME_WEEK_MS: i64 = 90_000;
/// Slack for comparing a share of the week held as a float against a whole percent.
const EPSILON: f64 = 1e-9;

/// What kind of work a chat does, as far as the reserve cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkClass {
    /// Images, video, screenplay or video scripts, or something only Codex can do: may spend the whole week.
    Reserved,
    /// Code, tests, review, ops, and a chat that says nothing: stops at the reserve line.
    Ordinary,
    /// A chat a person opened: never blocked by the reserve.
    UserOwned,
}

/// The reserve a record asks for, in whole percent of the week. `0` switches it off. A missing or bad value is the
/// default (off), so an account nobody configured is never held back.
pub(crate) fn percent_of(record: &Value) -> u8 {
    record["codexReserve"]["percent"].as_u64().filter(|v| *v <= 100).map_or(DEFAULT_PERCENT, |v| v as u8)
}

/// Whether any Codex account has a reserve set, i.e. whether PPM is keeping part of a Codex week for anything.
pub(crate) fn any_account_has_one(db: &Connection) -> bool {
    super::store::all(db, "codex").is_ok_and(|all| all.iter().any(|a| percent_of(a) > 0))
}

/// Merges `{"percent": 40}` into the record's `codexReserve`.
pub(crate) fn apply_patch(record: &mut Value, patch: &Value) -> Result<(), String> {
    let Some(percent) = patch["percent"].as_u64().filter(|v| *v <= 100) else {
        return Err("codexReserve.percent must be a whole number from 0 to 100".to_owned());
    };
    if !record["codexReserve"].is_object() {
        record["codexReserve"] = json!({});
    }
    record["codexReserve"]["percent"] = json!(percent);
    Ok(())
}

pub(crate) struct ReserveState {
    /// Share of the week used, 0.0 to 1.0.
    pub used: f64,
    /// The share ordinary work may spend up to, 0.0 to 1.0.
    pub line: f64,
    pub blocked: bool,
    pub waived: bool,
}

/// When the week ends, in ms: any `weekly` bucket that has not reset yet. The bucket's name already says it is the
/// long window; its `windowHours` is not asked, because a reading that arrives with no duration carries 0 there and
/// would switch the reserve off without a word.
fn week_end_ms(bucket: &Value, now_ms: i64) -> Option<i64> {
    let ends = chrono::DateTime::parse_from_rfc3339(bucket["resetsAt"].as_str()?).ok()?.timestamp_millis();
    (ends > now_ms).then_some(ends)
}

/// `used` of the weekly bucket and when its week ends.
fn weekly(quota: &Value, now_ms: i64) -> Option<(f64, i64)> {
    let bucket = &quota["weekly"];
    Some((bucket["utilization"].as_f64()?, week_end_ms(bucket, now_ms)?))
}

/// When a stored reading was taken. A fresh one carries no stamp and was taken just now.
fn reading_at_ms(quota: &Value) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(quota["lastFetchedAt"].as_str()?).ok().map(|d| d.timestamp_millis())
}

/// The latch's value for this reading: `Some(waived)` once the last two days of the week have begun, `None` before.
/// Waived means more than `percent` of the week was still left when the window opened.
pub(crate) fn latch_value(quota: &Value, percent: u8, now_ms: i64) -> Option<bool> {
    let (used, ends) = weekly(quota, now_ms)?;
    let opens = ends - WAIVE_DAYS * DAY_MS;
    if now_ms < opens {
        return None;
    }
    // Only a reading taken inside the window may decide it: a stored one that is older (the reads have been failing
    // since) says nothing about how much was left when the window opened. Left undecided, the reserve stays in force.
    if reading_at_ms(quota).is_some_and(|at| at < opens) {
        return None;
    }
    // Whole-percent figures are floats: 70% used leaves 0.30000000000000004, which is not "more than 30%".
    Some(1.0 - used - EPSILON > f64::from(percent) / 100.0)
}

/// The stored latch for this account's current week, `Some(waived)`, or `None` when none was decided for it yet.
fn stored_latch(db: &Connection, id: &str, ends_ms: i64) -> Option<bool> {
    let v = crate::basic::settings_store::get(db, &format!("codex_reserve_waiver/{id}")).ok().flatten()?;
    let at = v["endsAtMs"].as_i64()?;
    ((at - ends_ms).abs() <= SAME_WEEK_MS).then(|| v["waived"].as_bool()).flatten()
}

/// The stored latch for the account's current week, without deciding anything: what a status read may show.
pub(crate) fn stored_waiver(db: &Connection, id: &str, quota: &Value, now_ms: i64) -> Option<bool> {
    let (_, ends) = weekly(quota, now_ms)?;
    stored_latch(db, id, ends)
}

/// Reads the latch, deciding and keeping it from this reading when the waiver window has opened and none is stored
/// for this week. Before the window opens the reserve is not waived. Called with every reading of the account and
/// before every verdict, so the value is fixed by the first reading inside the window.
pub(crate) fn waived(db: &Connection, id: &str, quota: &Value, percent: u8, now_ms: i64) -> bool {
    let Some((_, ends)) = weekly(quota, now_ms) else { return false };
    if let Some(stored) = stored_latch(db, id, ends) {
        return stored;
    }
    let Some(decided) = latch_value(quota, percent, now_ms) else { return false };
    let _ = crate::basic::settings_store::put(db, &format!("codex_reserve_waiver/{id}"), &json!({"endsAtMs": ends, "waived": decided}));
    decided
}

/// The reserve's verdict on one account's usage for a chat of this class. `None` when the reserve does not apply:
/// switched off, no running weekly window, or the class is not ordinary.
pub(crate) fn verdict(quota: &Value, percent: u8, waived: bool, class: WorkClass, now_ms: i64) -> Option<ReserveState> {
    if class != WorkClass::Ordinary || percent == 0 {
        return None;
    }
    let (used, _) = weekly(quota, now_ms)?;
    let line = 1.0 - f64::from(percent) / 100.0;
    Some(ReserveState { used, line, blocked: !waived && used + EPSILON >= line, waived })
}

pub(crate) fn message(state: &ReserveState, percent: u8) -> String {
    format!(
        "Codex reserve reached: {}% of the week used. The last {percent}% is kept for images, video and scripts, so ordinary work (code, tests, review, ops) stops here. Start it on Claude, or lower the reserve on the account's card in Settings → Accounts → Codex.",
        (state.used * 100.0).round(),
    )
}

/// What a chat the user opened is told, once a day, when its account has passed the line: a heads-up, since the
/// reserve never holds such a chat back.
pub(crate) fn notice(state: &ReserveState, percent: u8) -> String {
    format!(
        "Heads-up: this Codex account has used {}% of its week. The last {percent}% is kept for images, video and scripts, and PPM's own helper chats may not spend it. This chat is yours, so nothing is stopped; you may want to leave that share alone.",
        (state.used * 100.0).round(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(iso: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(iso).unwrap().timestamp_millis()
    }
    /// A week that resets on 2026-12-23 03:32Z; its last two days begin 2026-12-21 03:32Z.
    fn week(used: f64) -> Value {
        json!({"weekly":{"utilization":used,"windowHours":168.0,"resetsAt":"2026-12-23T03:32:00Z"}})
    }
    const MID: &str = "2026-12-18T10:00:00Z";

    #[test]
    fn ordinary_work_stops_at_the_reserve_line_and_reserved_work_does_not() {
        let now = at(MID);
        assert!(!verdict(&week(0.69), 30, false, WorkClass::Ordinary, now).unwrap().blocked);
        assert!(verdict(&week(0.70), 30, false, WorkClass::Ordinary, now).unwrap().blocked);
        assert!(verdict(&week(0.71), 30, false, WorkClass::Ordinary, now).unwrap().blocked);
        assert!(verdict(&week(1.0), 30, false, WorkClass::Reserved, now).is_none());
        assert!(verdict(&week(1.0), 30, false, WorkClass::UserOwned, now).is_none(), "a chat the user opened is never blocked");
    }

    #[test]
    fn the_percent_comes_from_the_record_and_zero_switches_it_off() {
        assert_eq!(percent_of(&json!({})), 0, "an account nobody configured has no reserve");
        assert_eq!(percent_of(&json!({"codexReserve":{}})), 0);
        assert_eq!(percent_of(&json!({"codexReserve":{"percent":40}})), 40);
        assert_eq!(percent_of(&json!({"codexReserve":{"percent":30}})), 30);
        assert_eq!(percent_of(&json!({"codexReserve":{"percent":0}})), 0);
        assert_eq!(percent_of(&json!({"codexReserve":{"percent":250}})), 0, "an out-of-range value is the default: off");
        // Off means no verdict at all, so nothing downstream can hold work back or move it.
        for class in [WorkClass::Ordinary, WorkClass::Reserved, WorkClass::UserOwned] {
            assert!(verdict(&week(0.99), percent_of(&json!({})), false, class, at(MID)).is_none());
        }
        assert!(verdict(&week(0.99), 0, false, WorkClass::Ordinary, at(MID)).is_none());
        let at_40 = verdict(&week(0.61), 40, false, WorkClass::Ordinary, at(MID)).unwrap();
        assert!(at_40.blocked && (at_40.line - 0.6).abs() < 1e-9);
    }

    #[test]
    fn only_a_running_weekly_window_has_a_reserve() {
        let now = at(MID);
        // A reading that arrives with no duration is the weekly one all the same: the reserve does not go quiet.
        let no_duration = json!({"weekly":{"utilization":0.99,"windowHours":0.0,"resetsAt":"2026-12-23T03:32:00Z"}});
        assert!(verdict(&no_duration, 30, false, WorkClass::Ordinary, now).unwrap().blocked);
        let none_given = json!({"weekly":{"utilization":0.99,"resetsAt":"2026-12-23T03:32:00Z"}});
        assert!(verdict(&none_given, 30, false, WorkClass::Ordinary, now).unwrap().blocked);
        assert!(verdict(&week(0.99), 30, false, WorkClass::Ordinary, at("2026-12-23T04:00:00Z")).is_none(), "already reset");
        assert!(verdict(&json!({}), 30, false, WorkClass::Ordinary, now).is_none());
    }

    #[test]
    fn the_latch_is_decided_only_inside_the_last_two_days() {
        assert_eq!(latch_value(&week(0.5), 30, at("2026-12-21T03:31:00Z")), None);
        assert_eq!(latch_value(&week(0.5), 30, at("2026-12-21T03:32:00Z")), Some(true));
        assert_eq!(latch_value(&week(0.69), 30, at("2026-12-22T00:00:00Z")), Some(true), "31% left is more than 30%");
        assert_eq!(latch_value(&week(0.70), 30, at("2026-12-22T00:00:00Z")), Some(false), "exactly 30% left is not more");
        assert_eq!(latch_value(&week(0.75), 30, at("2026-12-22T00:00:00Z")), Some(false));
    }

    #[test]
    fn a_waived_reserve_lets_ordinary_work_past_the_line() {
        let now = at("2026-12-22T00:00:00Z");
        assert!(!verdict(&week(0.9), 30, true, WorkClass::Ordinary, now).unwrap().blocked);
        assert!(verdict(&week(0.9), 30, false, WorkClass::Ordinary, now).unwrap().blocked);
    }

    /// A stored reading from before the window opened (reads have been failing since) cannot decide the waiver: left
    /// undecided, the reserve stays in force. A reading from inside the window, or a fresh one with no stamp, can.
    #[test]
    fn only_a_reading_taken_inside_the_window_can_decide_the_latch() {
        let quota_at = |stamp: Option<&str>, used: f64| {
            let mut quota = week(used);
            if let Some(stamp) = stamp {
                quota["lastFetchedAt"] = json!(stamp);
            }
            quota
        };
        let now = at("2026-12-22T00:00:00Z");
        assert_eq!(latch_value(&quota_at(Some("2026-12-18T10:00:00Z"), 0.5), 30, now), None, "three days old: before the window");
        assert_eq!(latch_value(&quota_at(Some("2026-12-21T03:31:00Z"), 0.5), 30, now), None, "a minute before it opened");
        assert_eq!(latch_value(&quota_at(Some("2026-12-21T04:00:00Z"), 0.5), 30, now), Some(true));
        assert_eq!(latch_value(&quota_at(None, 0.5), 30, now), Some(true), "a fresh reading has no stamp and is current");
        let db = scratch();
        assert!(!waived(&db, "a", &quota_at(Some("2026-12-18T10:00:00Z"), 0.5), 30, now), "a stale reading leaves it undecided");
        assert!(db.query_row("SELECT count(*) FROM settings", [], |r| r.get::<_, i64>(0)).unwrap() == 0, "and stores nothing");
        assert!(waived(&db, "a", &quota_at(Some("2026-12-21T04:00:00Z"), 0.5), 30, now), "a reading from inside the window decides it");
    }

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        db
    }

    /// The first reading inside the window fixes the answer for the week; spending afterwards does not take it back.
    #[test]
    fn the_latch_holds_after_ordinary_work_spends_below_the_reserve() {
        let db = scratch();
        assert!(!waived(&db, "a", &week(0.5), 30, at("2026-12-20T00:00:00Z")), "before the window: not waived, nothing stored");
        assert!(waived(&db, "a", &week(0.5), 30, at("2026-12-21T05:00:00Z")), "50% used when the window opens: waived");
        assert!(waived(&db, "a", &week(0.95), 30, at("2026-12-22T12:00:00Z")), "still waived at 95%");
        assert!(!verdict(&week(0.95), 30, waived(&db, "a", &week(0.95), 30, at("2026-12-22T12:00:00Z")), WorkClass::Ordinary, at("2026-12-22T12:00:00Z")).unwrap().blocked);
    }

    #[test]
    fn a_latch_refused_at_the_window_start_stays_refused() {
        let db = scratch();
        assert!(!waived(&db, "a", &week(0.8), 30, at("2026-12-21T05:00:00Z")), "20% left: not waived");
        assert!(!waived(&db, "a", &week(0.1), 30, at("2026-12-22T12:00:00Z")), "a later low reading cannot grant it");
    }

    #[test]
    fn a_new_week_is_decided_again_and_each_account_has_its_own_latch() {
        let db = scratch();
        assert!(waived(&db, "a", &week(0.4), 30, at("2026-12-21T05:00:00Z")));
        let next_week = json!({"weekly":{"utilization":0.9,"windowHours":168.0,"resetsAt":"2026-12-30T03:32:00Z"}});
        assert!(!waived(&db, "a", &next_week, 30, at("2026-12-24T00:00:00Z")), "the old latch names the old week");
        assert!(!waived(&db, "b", &week(0.9), 30, at("2026-12-22T00:00:00Z")), "another account has none");
        let shifted = json!({"weekly":{"utilization":0.9,"windowHours":168.0,"resetsAt":"2026-12-23T03:32:00.400Z"}});
        assert!(waived(&db, "a", &shifted, 30, at("2026-12-22T00:00:00Z")), "a reset time off by milliseconds is the same week");
    }

    #[test]
    fn the_refusal_names_the_percent_and_the_way_out() {
        let state = verdict(&week(0.71), 30, false, WorkClass::Ordinary, at(MID)).unwrap();
        let text = message(&state, 30);
        assert!(text.contains("71% of the week used") && text.contains("last 30%") && text.contains("Start it on Claude") && !text.contains("goes to Claude"), "{text}");
    }

    #[test]
    fn a_patch_sets_the_percent_and_rejects_nonsense() {
        let mut record = json!({"id":"a"});
        apply_patch(&mut record, &json!({"percent":20})).unwrap();
        assert_eq!(percent_of(&record), 20);
        assert!(apply_patch(&mut record, &json!({"percent":101})).is_err());
        assert!(apply_patch(&mut record, &json!({"percent":"x"})).is_err());
        assert_eq!(percent_of(&record), 20);
    }
}
