//! `child-check-classifier.test.ts`.
use super::*;

const MIN: i64 = 60_000;
const N: i64 = 30 * MIN;

fn obs(f: impl FnOnce(&mut Observation)) -> Observation {
    let mut o = Observation {
        exists: true,
        card: false,
        running: true,
        memory_wait: false,
        last_progress_at: None,
        last_activity_at: None,
        handed_off_at: 0,
        now: 0,
        interval_ms: N,
    };
    f(&mut o);
    o
}

#[test]
fn a_card_on_screen_is_waiting_card_whatever_else() {
    assert_eq!(classify(&obs(|o| (o.card, o.now) = (true, 5 * N))).state, State::WaitingCard);
}

#[test]
fn a_running_turn_is_running_until_an_interval_passes_without_progress_then_stalled() {
    assert_eq!(classify(&obs(|o| (o.last_progress_at, o.now) = (Some(10 * MIN), 39 * MIN))).state, State::Running);
    let v = classify(&obs(|o| (o.last_progress_at, o.now) = (Some(10 * MIN), 40 * MIN)));
    assert_eq!(v, Verdict { state: State::Stalled, since: 10 * MIN, reason: "no new output" });
}

#[test]
fn an_idle_chat_waiting_for_memory_is_waiting_memory_which_is_never_alerted_not_went_idle() {
    let v = classify(&obs(|o| (o.running, o.memory_wait, o.last_activity_at, o.now) = (false, true, Some(10 * MIN), 5 * N)));
    assert_eq!(v.state, State::WaitingMemory);
    assert!(!should_alert(&v, &AlertMemory::default(), 5 * N, N));
    // Stored as `running` (the column takes the four states the UI shows), so it is looked at again at the next tick
    // and reported as usual once the wait is over.
    assert_eq!(v.state.stored(), State::Running);
    // A card still comes first: the user is needed either way.
    assert_eq!(classify(&obs(|o| (o.card, o.memory_wait) = (true, true))).state, State::WaitingCard);
}

#[test]
fn an_idle_chat_that_worked_after_the_hand_off_is_finished_no_report_5_minutes_after_its_last_write() {
    assert_eq!(classify(&obs(|o| (o.running, o.last_activity_at, o.now) = (false, Some(10 * MIN), 14 * MIN))).state, State::Running);
    assert_eq!(classify(&obs(|o| (o.running, o.last_activity_at, o.now) = (false, Some(10 * MIN), 15 * MIN))).state, State::FinishedNoReport);
}

#[test]
fn a_chat_that_never_started_is_finished_no_report_after_one_interval() {
    assert_eq!(classify(&obs(|o| (o.running, o.last_activity_at, o.now) = (false, Some(-5 * MIN), 29 * MIN))).state, State::Running);
    assert_eq!(
        classify(&obs(|o| (o.running, o.now) = (false, 30 * MIN))),
        Verdict { state: State::FinishedNoReport, since: 0, reason: "never started on the task" }
    );
}

#[test]
fn a_deleted_chat_is_finished_no_report_with_its_reason() {
    assert_eq!(classify(&obs(|o| (o.exists, o.now) = (false, MIN))).reason, "session no longer exists");
}

fn stalled(since: i64) -> Verdict {
    Verdict { state: State::Stalled, since, reason: "" }
}

fn told(alerts: i64, at: i64, state: State) -> AlertMemory {
    AlertMemory { alerts, last_alert_at: Some(at), last_alert_state: Some(state) }
}

#[test]
fn never_alerts_running_or_waiting_card() {
    let none = AlertMemory::default();
    assert!(!should_alert(&Verdict { state: State::Running, ..stalled(0) }, &none, N, N));
    assert!(!should_alert(&Verdict { state: State::WaitingCard, ..stalled(0) }, &none, N, N));
}

#[test]
fn alerts_when_a_state_starts_again_after_3_intervals_then_stays_silent() {
    assert!(should_alert(&stalled(0), &AlertMemory::default(), N, N));
    let once = told(1, N, State::Stalled);
    assert!(!should_alert(&stalled(0), &once, 2 * N, N));
    assert!(should_alert(&stalled(0), &once, 3 * N, N));
    assert!(!should_alert(&stalled(0), &told(2, 3 * N, State::Stalled), 10 * N, N));
}

#[test]
fn alerts_again_when_the_state_changes_or_progress_resumed_and_stopped_again() {
    let twice = told(2, 3 * N, State::Stalled);
    assert!(should_alert(&Verdict { state: State::FinishedNoReport, ..stalled(0) }, &twice, 4 * N, N));
    assert!(should_alert(&stalled(4 * N), &twice, 5 * N, N));
}

#[test]
fn stops_at_four_alerts_per_hand_off() {
    assert!(!should_alert(&stalled(9 * N), &told(MAX_ALERTS_PER_HANDOFF, 3 * N, State::Stalled), 10 * N, N));
}

#[test]
fn first_looks_one_interval_after_the_hand_off() {
    assert!(!check_due(None, 0, N - 1, N));
    assert!(check_due(None, 0, N, N));
}

#[test]
fn looks_again_an_interval_after_the_last_check_or_when_a_running_child_reaches_an_interval_without_progress() {
    let running = CheckMemory { state: State::Running, checked_at: N, last_progress_at: Some(20 * MIN), alert: AlertMemory::default() };
    assert!(!check_due(Some(&running), 0, 49 * MIN, N));
    assert!(check_due(Some(&running), 0, 50 * MIN, N));
}

#[test]
fn looks_again_when_a_repeat_alert_falls_due() {
    let m = CheckMemory { state: State::Stalled, checked_at: 80 * MIN, last_progress_at: Some(0), alert: told(1, N, State::Stalled) };
    assert!(!check_due(Some(&m), 0, 89 * MIN, N));
    assert!(check_due(Some(&m), 0, 90 * MIN, N));
}

#[test]
fn every_state_reads_back_as_written_and_an_unknown_one_as_running() {
    for s in [State::WaitingCard, State::Running, State::Stalled, State::FinishedNoReport] {
        assert_eq!(State::parse(s.as_str()), s);
    }
    assert_eq!(State::parse("waiting_memory"), State::Running);
}
