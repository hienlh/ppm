//! PPM's own wakes through the runner on a fake clock (ppm/371): lifecycle events and `send_to_session` go in, the
//! tick sends the chat its note, and after the cap (or a wait-chain wake) the manager hears of it through its wake.
use super::{
    alerts::{AlertDeps, ChatTarget, MemoryWaitNews},
    runner::{Env, Runner},
    stall_wakes::{ChatFacts, STALL_WAKE_HEAD},
    teller::{TellerEnv, WakeOutcome},
    wait_chains::WAIT_CHAIN_HEAD,
    wake_settings::WakeSettings,
};
use crate::{
    assistant::telegram::ports::{BoxFut, Lifecycle, Outcome},
    memory_guard::waits::MemoryWait,
};
use serde_json::Value;
use std::sync::{Arc, Mutex};

const MIN: i64 = 60_000;
const T0: i64 = 1_796_835_600_000;
const MANAGER: &str = "manager-chat-9";
const CHILD: &str = "child-chat-9";
const PEER: &str = "peer-chat-9";
/// The chats of the account-cap tests: the wake log is global, so they stay out of the other tests' chat.
const HELD: &str = "held-chat-9";
const KEY: &str = "/projects/demo";
const PROMISE: &str = "The Mac build runs. I'll continue when it finishes.";

struct Fake {
    clock: Mutex<i64>,
    settings: Mutex<WakeSettings>,
    waker: Mutex<Option<&'static str>>,
    /// The task every chat works on (In progress), when it has one.
    task: Mutex<Option<String>>,
    /// Notes PPM put into chats: (chat, text).
    notes: Mutex<Vec<(String, String)>>,
    /// Lines of the manager's wakes.
    manager_lines: Mutex<Vec<String>>,
    /// How the manager's wake goes.
    manager_answer: Mutex<WakeOutcome>,
}

impl AlertDeps for Fake {
    fn target(&self, session_id: &str) -> Option<ChatTarget> {
        (session_id != MANAGER).then(|| ChatTarget { project_key: KEY.into(), project_name: "demo".into(), managed: true, task: None, chat_title: Some(format!("Chat {session_id}")) })
    }
    fn resolve(&self, session_id: &str) -> String {
        session_id.to_owned()
    }
    fn busy(&self, _: &str) -> bool {
        false
    }
}

impl TellerEnv for Fake {
    fn project_name(&self, _: &str) -> String {
        "demo".into()
    }
    fn manager_of(&self, _: &str) -> Option<String> {
        Some(MANAGER.into())
    }
    fn wake(&self, _: &str, lines: Vec<String>) -> BoxFut<WakeOutcome> {
        self.manager_lines.lock().unwrap().extend(lines);
        let answer = self.manager_answer.lock().unwrap().clone();
        Box::pin(async move { answer })
    }
    fn post_card(&self, _: &str, _: &str, _: Option<String>, _: String, _: String, _: Vec<Value>) {}
}

impl Env for Fake {
    fn now(&self) -> i64 {
        *self.clock.lock().unwrap()
    }
    fn memory_waits(&self) -> Vec<MemoryWait> {
        Vec::new()
    }
    fn free_mb(&self) -> Option<i64> {
        None
    }
    fn tell_assistant(&self, _: Vec<MemoryWaitNews>) {}
    fn wake_settings(&self) -> WakeSettings {
        *self.settings.lock().unwrap()
    }
    fn chat_facts(&self, session_id: &str) -> Option<ChatFacts> {
        Some(ChatFacts {
            project_name: "demo".into(),
            project_key: KEY.into(),
            title: Some(format!("Chat {session_id}")),
            parent: (session_id != MANAGER).then(|| MANAGER.to_owned()),
            manager: Some(MANAGER.into()),
            waker: *self.waker.lock().unwrap(),
            active_task: self.task.lock().unwrap().clone(),
            ..Default::default()
        })
    }
    fn wake_chat(&self, session_id: &str, _: &str, text: String) -> BoxFut<Result<bool, String>> {
        self.notes.lock().unwrap().push((session_id.to_owned(), text));
        Box::pin(async { Ok(false) })
    }
}

fn rig() -> (Arc<Fake>, Arc<Runner>) {
    let fake = Arc::new(Fake {
        clock: Mutex::new(T0),
        settings: Mutex::new(WakeSettings::default()),
        waker: Mutex::new(None),
        task: Mutex::new(None),
        notes: Mutex::default(),
        manager_lines: Mutex::default(),
        manager_answer: Mutex::new(WakeOutcome::Sent),
    });
    let runner = Runner::new(fake.clone());
    (fake, runner)
}

fn ended(runner: &Runner, session: &str, text: &str) {
    runner.on_event(&Lifecycle::TurnEnded {
        session_id: session.into(),
        outcome: Outcome::Done,
        final_text: Some(text.into()),
        error: None,
        cancelled_by: None,
        turn_still_running: false,
        origin: Some("session".into()),
        stop: None,
    });
}

/// A turn that stopped because the account it ran on is at its usage cap and no other could take it (ppm/481).
fn held_at_a_cap(runner: &Runner, session: &str) {
    let said = "lent reached its usage cap, so this chat stopped.";
    runner.on_event(&Lifecycle::TurnEnded {
        session_id: session.into(),
        outcome: Outcome::Failed,
        final_text: None,
        error: Some(said.into()),
        cancelled_by: None,
        turn_still_running: false,
        origin: Some("session".into()),
        stop: Some(serde_json::json!({"subtype": crate::accounts::usage_caps::STOP_SUBTYPE, "message": said})),
    });
}

fn message(runner: &Runner, session: &str, text: &str, origin: &str) {
    runner.on_event(&Lifecycle::UserMessage {
        session_id: session.into(),
        project_name: "demo".into(),
        text: text.into(),
        origin: origin.into(),
        trace_origin: None,
        image_count: 0,
    });
}

fn advance(fake: &Fake, ms: i64) {
    *fake.clock.lock().unwrap() += ms;
}

#[tokio::test]
async fn a_quiet_chat_on_duty_is_woken_twice_then_its_manager_is_told_once() {
    let (fake, runner) = rig();
    message(&runner, CHILD, "Build it on the Mac.", "session");
    ended(&runner, CHILD, PROMISE);
    advance(&fake, 9 * MIN);
    runner.tick().await;
    assert!(fake.notes.lock().unwrap().is_empty(), "not yet");
    for n in 1..=2 {
        advance(&fake, MIN.max(10 * MIN * (n - 1)));
        runner.tick().await;
        let note = fake.notes.lock().unwrap().last().cloned().expect("a stall wake");
        assert_eq!(note.0, CHILD);
        assert!(note.1.starts_with(STALL_WAKE_HEAD), "{}", note.1);
        assert!(note.1.contains(&format!("stall wake {n} of 2")), "{}", note.1);
        // The note opens a turn that ends quiet again.
        message(&runner, CHILD, &note.1, "ppm");
        ended(&runner, CHILD, PROMISE);
    }
    assert!(fake.manager_lines.lock().unwrap().is_empty());
    advance(&fake, 10 * MIN);
    runner.tick().await;
    assert_eq!(fake.notes.lock().unwrap().len(), 2, "no third wake");
    let lines = fake.manager_lines.lock().unwrap().clone();
    assert!(lines.iter().any(|l| l.contains(CHILD) && l.contains("PPM woke it 2 times")), "{lines:?}");
    // Told once.
    ended(&runner, CHILD, PROMISE);
    advance(&fake, 10 * MIN);
    runner.tick().await;
    assert_eq!(fake.notes.lock().unwrap().len(), 2);
    assert_eq!(fake.manager_lines.lock().unwrap().iter().filter(|l| l.contains("PPM woke it")).count(), 1);
    let logged: Vec<_> = crate::chat::background_wake::recent().into_iter().filter(|r| r.session_id == CHILD && r.kind == "stall").collect();
    assert_eq!(logged.len(), 2, "both wakes are in the Assistant's list: {logged:?}");
    assert!(logged.iter().all(|r| r.outcome == "delivered"));
}

#[tokio::test]
async fn nothing_is_sent_while_something_will_wake_the_chat_or_with_the_setting_off() {
    let (fake, runner) = rig();
    *fake.waker.lock().unwrap() = Some("card");
    message(&runner, CHILD, "Build it.", "session");
    ended(&runner, CHILD, PROMISE);
    advance(&fake, 30 * MIN);
    runner.tick().await;
    *fake.waker.lock().unwrap() = None;
    *fake.settings.lock().unwrap() = WakeSettings::off();
    ended(&runner, CHILD, PROMISE);
    advance(&fake, 30 * MIN);
    runner.tick().await;
    runner.on_send(PEER, CHILD, "Done yet?", false);
    advance(&fake, 30 * MIN);
    runner.tick().await;
    assert!(fake.notes.lock().unwrap().is_empty());
    assert!(fake.manager_lines.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_chat_that_leaves_another_waiting_is_woken_once_and_the_manager_hears_of_it() {
    let (fake, runner) = rig();
    // A chat the user opened, on no task, that promised nothing: no stall wake, only the wait chain.
    runner.on_send(PEER, CHILD, "Which tip did you stage? Reply with send_to_session.", false);
    ended(&runner, CHILD, "Staged.");
    advance(&fake, 15 * MIN);
    runner.tick().await;
    let notes = fake.notes.lock().unwrap().clone();
    let [(to, text)] = notes.as_slice() else { panic!("{notes:?}") };
    assert_eq!(to, CHILD);
    assert!(text.starts_with(WAIT_CHAIN_HEAD), "{text}");
    assert!(text.contains(&format!("session_id {PEER}")), "{text}");
    let lines = fake.manager_lines.lock().unwrap().clone();
    assert!(lines.iter().any(|l| l.contains(CHILD) && l.contains("has waited 15 min for its answer")), "{lines:?}");
    advance(&fake, 60 * MIN);
    runner.tick().await;
    assert_eq!(fake.notes.lock().unwrap().len(), 1, "once per message");
}

#[tokio::test]
async fn the_manager_waiting_on_its_child_is_not_told_about_itself() {
    let (fake, runner) = rig();
    runner.on_send(MANAGER, CHILD, "Report back when the gate is done.", false);
    advance(&fake, 15 * MIN);
    runner.tick().await;
    assert_eq!(fake.notes.lock().unwrap().len(), 1, "the child is woken");
    assert!(fake.manager_lines.lock().unwrap().is_empty(), "the manager gets the child's answer itself");
    // An answer closes the next edge before it is due.
    runner.on_send(MANAGER, CHILD, "And the hash?", false);
    runner.on_send(CHILD, MANAGER, "abc123", false);
    advance(&fake, 30 * MIN);
    runner.tick().await;
    assert_eq!(fake.notes.lock().unwrap().len(), 1);
    assert!(runner.watch_snapshot().is_empty());
}

#[tokio::test]
async fn a_busy_manager_hears_of_it_at_a_later_tick() {
    let (fake, runner) = rig();
    *fake.manager_answer.lock().unwrap() = WakeOutcome::Busy;
    runner.on_send(PEER, CHILD, "Which tip? Reply please.", false);
    advance(&fake, 15 * MIN);
    runner.tick().await;
    assert_eq!(fake.notes.lock().unwrap().len(), 1, "the child is woken at once");
    let said = |f: &Fake| f.manager_lines.lock().unwrap().iter().filter(|l| l.contains("has waited")).count();
    assert_eq!(said(&fake), 1, "tried while the manager was busy");
    *fake.manager_answer.lock().unwrap() = WakeOutcome::Sent;
    advance(&fake, MIN);
    runner.tick().await;
    assert_eq!(said(&fake), 2, "asked again once the manager is free");
    advance(&fake, MIN);
    runner.tick().await;
    assert_eq!(said(&fake), 2, "told: not again");
    assert_eq!(fake.notes.lock().unwrap().len(), 1, "and the child is not woken again");
}
/// ppm/481: the card for a chat held at an account's cap can be dismissed, and a dismissed card wakes nothing. The chat
/// stays on the stall watch, so PPM wakes it after the quiet time (its turn then moves to an account under its caps).
#[tokio::test]
async fn a_chat_held_at_an_account_cap_is_woken_once_its_card_is_gone() {
    let (fake, runner) = rig();
    *fake.task.lock().unwrap() = Some("ppm/481".into());
    message(&runner, HELD, "Fix it.", "session");
    held_at_a_cap(&runner, HELD);
    assert_eq!(runner.watch_snapshot().len(), 1, "a held chat stays on the list PPM watches");
    advance(&fake, 9 * MIN);
    runner.tick().await;
    assert!(fake.notes.lock().unwrap().is_empty(), "not before the quiet time");
    advance(&fake, MIN);
    runner.tick().await;
    let notes = fake.notes.lock().unwrap().clone();
    let [(to, text)] = notes.as_slice() else { panic!("{notes:?}") };
    assert_eq!(to, HELD);
    assert!(text.starts_with(STALL_WAKE_HEAD), "{text}");
}

/// ppm/481: a failed turn that is no account cap is still never stall-woken (the failed-turn alert is about those).
#[tokio::test]
async fn a_failed_turn_that_is_no_account_cap_stays_unwatched() {
    let (fake, runner) = rig();
    *fake.task.lock().unwrap() = Some("ppm/481".into());
    message(&runner, HELD, "Fix it.", "session");
    runner.on_event(&Lifecycle::TurnEnded {
        session_id: HELD.into(),
        outcome: Outcome::Failed,
        final_text: None,
        error: Some("API error".into()),
        cancelled_by: None,
        turn_still_running: false,
        origin: Some("session".into()),
        stop: Some(serde_json::json!({"subtype": "error_during_execution", "message": "API error"})),
    });
    assert!(runner.watch_snapshot().is_empty());
    advance(&fake, 30 * MIN);
    runner.tick().await;
    assert!(fake.notes.lock().unwrap().is_empty());
}

/// ppm/481: the stop of a turn no lifecycle event carries (an internal turn's follow-up) is told to the manager by the
/// chat itself, once.
#[tokio::test]
async fn the_manager_hears_of_a_cap_stop_the_lifecycle_did_not_carry() {
    let (fake, runner) = rig();
    runner.on_account_held(HELD, "lent reached its usage cap, so this chat stopped.");
    advance(&fake, MIN);
    runner.tick().await;
    let lines = fake.manager_lines.lock().unwrap().clone();
    assert!(lines.iter().any(|l| l.contains(HELD) && l.contains("usage cap")), "{lines:?}");
    advance(&fake, MIN);
    runner.tick().await;
    assert_eq!(fake.manager_lines.lock().unwrap().iter().filter(|l| l.contains("usage cap")).count(), 1, "told once");
}
