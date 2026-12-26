use super::*;

const MIN: i64 = 60_000;

fn child() -> ChatFacts {
    ChatFacts { project_name: "ppm".into(), project_key: "/w/ppm".into(), parent: Some("mgr".into()), manager: Some("mgr".into()), ..Default::default() }
}

fn on_task() -> ChatFacts {
    ChatFacts { active_task: Some("ppm/371".into()), parent: None, ..child() }
}

const PROMISE_TEXT: &str = "The three Waiting e2e scripts are running one after another. I'll continue when they finish.";

#[test]
fn promises_are_found_in_english_and_vietnamese() {
    assert_eq!(promise_in(PROMISE_TEXT).as_deref(), Some("I'll continue when they finish."));
    assert!(promise_in("The Mac build runs; I’ll get notified when it ends.").is_some(), "a typographic apostrophe");
    assert!(promise_in("Focused tests pass. The full run is going; I'll report back once it completes").is_some());
    assert!(promise_in("Bản build trên Mac đang chạy, xong em sẽ tiếp tục.").is_some());
    assert!(promise_in("Chạy xong thì em làm tiếp.").is_some());
    assert!(promise_in("I'm waiting for the build on the Mac.").is_some());
    assert!(promise_in("The e2e is still running.").is_some());
    // An ordinary end-of-work summary is no promise.
    assert_eq!(promise_in("Done. The dev server is running at :5173."), None);
    assert_eq!(promise_in("Waiting for your decision on option A or B."), None);
    assert_eq!(promise_in("The installer will proceed with the gate."), None);
    assert_eq!(promise_in("Server đang chạy ở cổng 5173, em đang chờ anh quyết định."), None);
    assert_eq!(promise_in("Done: all 113 tests pass and the branch is committed."), None);
    assert_eq!(promise_in("Here is the summary you asked for."), None);
}

#[test]
fn a_delegated_chat_that_promised_is_woken_after_the_quiet_minutes() {
    let mut s = StallWakes::default();
    s.turn_ended("c", 0, false, false, false, Some(PROMISE_TEXT), Some("session"));
    assert!(s.due(9 * MIN, 10, &|_| Some(child())).is_empty(), "not yet");
    let due = s.due(10 * MIN, 10, &|_| Some(child()));
    let [StallAction::Wake { session_id, text, n, project_name, .. }] = due.as_slice() else { panic!("{due:?}") };
    assert_eq!((session_id.as_str(), *n, project_name.as_str()), ("c", 1, "ppm"));
    assert!(text.starts_with(STALL_WAKE_HEAD), "{text}");
    assert!(text.contains("saying 'I'll continue when they finish.'"), "{text}");
    assert!(text.contains("stall wake 1 of 2"), "{text}");
    assert!(s.due(30 * MIN, 10, &|_| Some(child())).is_empty(), "one wake per turn end");
}

#[test]
fn a_chat_on_an_in_progress_task_is_woken_even_without_a_promise_and_even_if_the_user_typed() {
    let mut s = StallWakes::default();
    s.turn_ended("c", 0, false, false, false, Some("Summary of the plan."), Some("ws"));
    let due = s.due(10 * MIN, 10, &|_| Some(on_task()));
    let [StallAction::Wake { text, .. }] = due.as_slice() else { panic!("{due:?}") };
    assert!(text.contains("while your task ppm/371 is In progress"), "{text}");
}

#[test]
fn a_promise_counts_only_for_a_chat_opened_by_a_chat_or_woken_by_a_schedule() {
    let user_chat = ChatFacts { parent: None, ..child() };
    // The user typed the turn: never, whoever opened the chat.
    let mut s = StallWakes::default();
    s.turn_ended("c", 0, false, false, false, Some(PROMISE_TEXT), Some("ws"));
    assert!(s.due(10 * MIN, 10, &|_| Some(child())).is_empty());
    s.turn_ended("c", 0, false, false, false, Some(PROMISE_TEXT), Some("telegram"));
    assert!(s.due(10 * MIN, 10, &|_| Some(child())).is_empty());
    // A chat the user opened, no task: no.
    s.turn_ended("c", 0, false, false, false, Some(PROMISE_TEXT), Some("ppm"));
    assert!(s.due(10 * MIN, 10, &|_| Some(user_chat.clone())).is_empty());
    // The same chat, woken by a schedule: yes.
    s.message("c", "scheduled check", "schedule", 0);
    s.turn_ended("c", 0, false, false, false, Some(PROMISE_TEXT), Some("ppm"));
    assert_eq!(s.due(10 * MIN, 10, &|_| Some(user_chat.clone())).len(), 1);
}

#[test]
fn nothing_is_sent_while_something_will_wake_the_chat_or_it_waits_on_a_card() {
    for waker in ["running", "card", "queued", "background", "followup", "memory_wait", "schedule"] {
        let mut s = StallWakes::default();
        s.turn_ended("c", 0, false, false, false, Some(PROMISE_TEXT), Some("session"));
        let facts = ChatFacts { waker: Some(waker), ..child() };
        assert!(s.due(10 * MIN, 10, &|_| Some(facts.clone())).is_empty(), "{waker}");
    }
}

#[test]
fn a_stopped_or_failed_turn_an_excluded_chat_and_the_setting_at_zero_are_never_woken() {
    let mut s = StallWakes::default();
    s.turn_ended("c", 0, false, true, false, Some(PROMISE_TEXT), Some("session"));
    assert!(s.due(10 * MIN, 10, &|_| Some(on_task())).is_empty(), "the user stopped it");
    s.turn_ended("c", 0, false, false, true, Some(PROMISE_TEXT), Some("session"));
    assert!(s.due(10 * MIN, 10, &|_| Some(on_task())).is_empty(), "failed");
    s.turn_ended("c", 0, false, false, false, Some(PROMISE_TEXT), Some("session"));
    assert!(s.due(10 * MIN, 10, &|_| Some(ChatFacts { excluded: true, ..on_task() })).is_empty(), "Assistant or Design");
    s.turn_ended("c", 0, false, false, false, Some(PROMISE_TEXT), Some("session"));
    assert!(s.due(10 * MIN, 0, &|_| Some(on_task())).is_empty(), "off");
    // A turn still running (a queued message opens the next) is no end.
    let mut s = StallWakes::default();
    s.turn_ended("c", 0, true, false, false, Some(PROMISE_TEXT), Some("session"));
    assert!(s.due(10 * MIN, 10, &|_| Some(on_task())).is_empty());
}

#[test]
fn two_wakes_in_a_row_then_the_owner_is_told_once_and_ppm_stops() {
    let mut s = StallWakes::default();
    let mut t = 0;
    for n in 1..=2 {
        s.turn_ended("c", t, false, false, false, Some(PROMISE_TEXT), Some("ppm"));
        t += 10 * MIN;
        let due = s.due(t, 10, &|_| Some(child()));
        let [StallAction::Wake { n: got, text, .. }] = due.as_slice() else { panic!("{due:?}") };
        assert_eq!(*got, n);
        // The wake's own message keeps the count.
        s.message("c", text, "ppm", t);
    }
    s.turn_ended("c", t, false, false, false, Some(PROMISE_TEXT), Some("ppm"));
    t += 10 * MIN;
    let due = s.due(t, 10, &|_| Some(child()));
    let [StallAction::TellOwner { session_id, reason, .. }] = due.as_slice() else { panic!("{due:?}") };
    assert_eq!(session_id, "c");
    assert!(reason.contains("PPM woke it 2 times"), "{reason}");
    // Told once: quiet again changes nothing.
    s.turn_ended("c", t, false, false, false, Some(PROMISE_TEXT), Some("ppm"));
    assert!(s.due(t + 10 * MIN, 10, &|_| Some(child())).is_empty());
    // The owner's nudge does not start another round: the hold lasts until the user writes, or six hours.
    s.message("c", "Carry on with step 2.", "session", t);
    s.turn_ended("c", t, false, false, false, Some(PROMISE_TEXT), Some("session"));
    assert!(s.due(t + 10 * MIN, 10, &|_| Some(child())).is_empty(), "held after the owner was told");
    let later = t + TOLD_HOLD_MS;
    s.message("c", "Carry on with step 2.", "session", later);
    s.turn_ended("c", later, false, false, false, Some(PROMISE_TEXT), Some("session"));
    let due = s.due(later + 10 * MIN, 10, &|_| Some(child()));
    assert!(matches!(due.as_slice(), [StallAction::Wake { n: 1, .. }]), "six hours later: {due:?}");
}

#[test]
fn the_users_own_message_lifts_the_hold_at_once() {
    let mut s = StallWakes::default();
    for n in 0..3 {
        s.turn_ended("c", n * 10 * MIN, false, false, false, Some(PROMISE_TEXT), Some("ppm"));
        let _ = s.due((n + 1) * 10 * MIN, 10, &|_| Some(child()));
    }
    s.turn_ended("c", 30 * MIN, false, false, false, Some(PROMISE_TEXT), Some("ppm"));
    assert!(s.due(40 * MIN, 10, &|_| Some(child())).is_empty(), "held");
    s.message("c", "Go on please.", "ws", 41 * MIN);
    s.turn_ended("c", 41 * MIN, false, false, false, Some(PROMISE_TEXT), Some("session"));
    assert_eq!(s.due(51 * MIN, 10, &|_| Some(child())).len(), 1);
}

#[test]
fn a_turn_the_user_typed_that_ends_asking_the_user_waits_on_the_user() {
    let mut s = StallWakes::default();
    s.turn_ended("c", 0, false, false, false, Some("Option A or B?"), Some("ws"));
    assert!(s.due(10 * MIN, 10, &|_| Some(on_task())).is_empty());
    // A delegated turn that ends with a question is not the user's to answer: the task signal still counts.
    s.turn_ended("c", 0, false, false, false, Some("Option A or B?"), Some("session"));
    assert_eq!(s.due(10 * MIN, 10, &|_| Some(on_task())).len(), 1);
}

#[test]
fn a_background_end_or_memory_wake_starts_the_count_again() {
    let mut s = StallWakes::default();
    s.turn_ended("c", 0, false, false, false, Some(PROMISE_TEXT), Some("ppm"));
    let due = s.due(10 * MIN, 10, &|_| Some(child()));
    assert!(matches!(due.as_slice(), [StallAction::Wake { n: 1, .. }]));
    s.woken("c");
    s.turn_ended("c", 20 * MIN, false, false, false, Some(PROMISE_TEXT), Some("ppm"));
    let due = s.due(30 * MIN, 10, &|_| Some(child()));
    assert!(matches!(due.as_slice(), [StallAction::Wake { n: 1, .. }]), "{due:?}");
}

#[test]
fn an_unknown_chat_is_dropped_and_the_watch_follows_a_renamed_chat() {
    let mut s = StallWakes::default();
    s.turn_ended("old", 0, false, false, false, Some(PROMISE_TEXT), Some("session"));
    s.migrated("old", "new");
    assert_eq!(s.watched()[0].0, "new");
    assert!(s.due(10 * MIN, 10, &|_| None).is_empty());
    assert!(s.watched().is_empty(), "looked at once");
}

/// ppm/481: a turn held for want of an account under its caps keeps its chat on the watch; a failed turn does not.
#[test]
fn a_chat_held_at_an_account_cap_is_watched_and_woken_when_on_duty() {
    let mut s = StallWakes::default();
    s.turn_held("c", 0, false);
    assert_eq!(s.watched().len(), 1);
    assert!(s.due(9 * MIN, 10, &|_| Some(on_task())).is_empty(), "not yet");
    let due = s.due(10 * MIN, 10, &|_| Some(on_task()));
    assert!(matches!(due.as_slice(), [StallAction::Wake { n: 1, .. }]), "{due:?}");
    // A chat on no duty is left alone, and a turn that is still running is no end.
    let mut s = StallWakes::default();
    s.turn_held("d", 0, false);
    s.turn_held("e", 0, true);
    assert_eq!(s.watched().len(), 1);
    assert!(s.due(10 * MIN, 10, &|_| Some(child())).is_empty());
}
