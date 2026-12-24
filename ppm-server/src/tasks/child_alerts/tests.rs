//! The chat alerts replayed on a fake clock: lifecycle events go straight to the runner, and each tick is awaited.
use super::{
    alerts::{AlertDeps, ChatTarget, MemoryWaitNews, MEMORY_WAIT_ALERT_MS, MEMORY_WAIT_REPEAT_MS},
    background_wake_detail,
    findings::{card_text, Finding, FindingState, FindingTask},
    runner::{Env, Runner},
    teller::{TellerEnv, WakeOutcome},
    wake_debts::WAKE_ANSWER_MS,
};
use crate::{
    assistant::telegram::ports::{BoxFut, Lifecycle, Outcome, WokenBy},
    memory_guard::waits::MemoryWait,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

const MIN: i64 = 60_000;
/// 2026-12-09T17:00:00Z.
const T0: i64 = 1_796_835_600_000;
const MANAGER: &str = "manager-chat-1";
const CHILD: &str = "child-chat-1";
const KEY: &str = "/projects/demo";

struct Fake {
    clock: Mutex<i64>,
    running: Mutex<bool>,
    targets: Mutex<HashMap<String, ChatTarget>>,
    waits: Mutex<Vec<MemoryWait>>,
    answer: Mutex<WakeOutcome>,
    wakes: Mutex<Vec<(i64, String, Vec<String>)>>,
    cards: Mutex<Vec<(String, String, Vec<Value>)>>,
    news: Mutex<Vec<MemoryWaitNews>>,
}

impl AlertDeps for Fake {
    fn target(&self, session_id: &str) -> Option<ChatTarget> {
        self.targets.lock().unwrap().get(session_id).cloned()
    }
    fn resolve(&self, session_id: &str) -> String {
        session_id.to_owned()
    }
    fn busy(&self, _: &str) -> bool {
        *self.running.lock().unwrap()
    }
}

impl TellerEnv for Fake {
    fn project_name(&self, _: &str) -> String {
        "demo".into()
    }
    fn manager_of(&self, _: &str) -> Option<String> {
        Some(MANAGER.into())
    }
    fn wake(&self, project_key: &str, lines: Vec<String>) -> BoxFut<WakeOutcome> {
        self.wakes.lock().unwrap().push((*self.clock.lock().unwrap(), project_key.to_owned(), lines));
        let answer = self.answer.lock().unwrap().clone();
        Box::pin(async move { answer })
    }
    fn post_card(&self, _: &str, _: &str, _: Option<String>, title: String, body: String, tasks: Vec<Value>) {
        self.cards.lock().unwrap().push((title, body, tasks));
    }
}

impl Env for Fake {
    fn now(&self) -> i64 {
        *self.clock.lock().unwrap()
    }
    fn memory_waits(&self) -> Vec<MemoryWait> {
        self.waits.lock().unwrap().clone()
    }
    fn free_mb(&self) -> Option<i64> {
        Some(7 * 1024 + 512)
    }
    fn tell_assistant(&self, news: Vec<MemoryWaitNews>) {
        self.news.lock().unwrap().extend(news);
    }
}

fn target() -> ChatTarget {
    ChatTarget { project_key: KEY.into(), project_name: "demo".into(), managed: true, task: None, chat_title: Some("Build the release".into()) }
}

struct Rig {
    fake: Arc<Fake>,
    runner: Arc<Runner>,
}

fn rig() -> Rig {
    let fake = Arc::new(Fake {
        clock: Mutex::new(T0),
        running: Mutex::new(false),
        targets: Mutex::new(HashMap::from([(CHILD.to_owned(), target())])),
        waits: Mutex::default(),
        answer: Mutex::new(WakeOutcome::Sent),
        wakes: Mutex::default(),
        cards: Mutex::default(),
        news: Mutex::default(),
    });
    let runner = Runner::new(fake.clone());
    Rig { fake, runner }
}

struct Ended {
    session_id: &'static str,
    outcome: Outcome,
    error: Option<&'static str>,
    cancelled_by: Option<&'static str>,
    still_running: bool,
}

impl Default for Ended {
    fn default() -> Self {
        Self { session_id: CHILD, outcome: Outcome::Failed, error: Some("Claude Code process exited with code 1"), cancelled_by: None, still_running: false }
    }
}

fn done() -> Ended {
    Ended { outcome: Outcome::Done, error: None, ..Default::default() }
}

fn wait(since: i64, note: Option<&str>) -> MemoryWait {
    MemoryWait {
        session_id: CHILD.into(),
        project_name: "demo".into(),
        provider_id: "claude".into(),
        free_gb: 12.0,
        note: note.map(str::to_owned),
        since,
        expires_at: since + 4 * 60 * MIN,
    }
}

impl Rig {
    fn ended(&self, e: Ended) {
        self.runner.on_event(&Lifecycle::TurnEnded {
            session_id: e.session_id.into(),
            outcome: e.outcome,
            final_text: None,
            error: e.error.map(str::to_owned),
            cancelled_by: e.cancelled_by.map(str::to_owned),
            turn_still_running: e.still_running,
            origin: None,
            stop: None,
        });
    }
    fn wrote(&self) {
        self.runner.on_event(&Lifecycle::UserMessage {
            session_id: CHILD.into(),
            project_name: "demo".into(),
            text: "go on".into(),
            origin: "ws".into(),
            trace_origin: None,
            image_count: 0,
        });
    }
    fn woken(&self, session_id: &str, by: WokenBy, detail: &str, queued: bool, sent_at: Option<i64>) {
        self.runner.on_event(&Lifecycle::Woken {
            session_id: session_id.into(),
            by,
            detail: detail.into(),
            queued,
            sent_at,
        });
    }
    fn memory_woken(&self) {
        self.woken(CHILD, WokenBy::Memory, "memory came back (12 GB free asked)", false, None);
    }
    fn at(&self, at: i64) {
        *self.fake.clock.lock().unwrap() = at;
    }
    async fn tick_at(&self, at: i64) {
        self.at(at);
        self.runner.tick().await;
    }
    fn wakes(&self) -> Vec<(i64, String, Vec<String>)> {
        self.fake.wakes.lock().unwrap().clone()
    }
    fn set_target(&self, id: &str, t: ChatTarget) {
        self.fake.targets.lock().unwrap().insert(id.into(), t);
    }
    fn set_answer(&self, answer: WakeOutcome) {
        *self.fake.answer.lock().unwrap() = answer;
    }
    fn set_waits(&self, waits: Vec<MemoryWait>) {
        *self.fake.waits.lock().unwrap() = waits;
    }
}

fn ship_task() -> FindingTask {
    FindingTask { id: "task-1".into(), number: 1, title: "Ship 0.27.2".into(), project_key: KEY.into() }
}

// ---- a failed turn of a manager's chat ----

#[tokio::test]
async fn a_failed_turn_wakes_the_manager_once_at_the_next_tick_naming_the_chat_and_the_error() {
    let r = rig();
    r.ended(Ended::default());
    r.tick_at(T0 + MIN).await;
    let wakes = r.wakes();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].1, KEY);
    assert_eq!(
        wakes[0].2[0],
        format!("- chat \"Build the release\" ({CHILD}): its turn failed (an error: Claude Code process exited with code 1); it stopped there and nothing will restart it")
    );
    assert_eq!(wakes[0].2.last().unwrap(), super::findings::WAKE_GUIDANCE_LINE);
    r.tick_at(T0 + 2 * MIN).await;
    r.tick_at(T0 + 60 * MIN).await;
    assert_eq!(r.wakes().len(), 1);
}

#[tokio::test]
async fn a_failed_turn_is_told_once_more_after_the_nudge_then_not_again_until_a_turn_ends_normally() {
    let r = rig();
    r.ended(Ended::default());
    r.tick_at(T0 + MIN).await;
    r.ended(Ended::default());
    r.tick_at(T0 + 2 * MIN).await;
    r.ended(Ended::default());
    r.tick_at(T0 + 3 * MIN).await;
    assert_eq!(r.wakes().len(), 2);
    r.ended(done());
    r.ended(Ended::default());
    r.tick_at(T0 + 4 * MIN).await;
    assert_eq!(r.wakes().len(), 3);
}

#[tokio::test]
async fn a_failed_turn_is_not_told_for_a_chat_the_manager_did_not_hand_work_to_nor_for_an_assistant_session() {
    let r = rig();
    r.set_target(CHILD, ChatTarget { managed: false, ..target() });
    r.ended(Ended::default());
    r.ended(Ended { session_id: "assistant-session-1", ..Default::default() });
    r.tick_at(T0 + MIN).await;
    assert!(r.wakes().is_empty());
}

#[tokio::test]
async fn a_failed_turn_is_not_told_when_the_user_stopped_it_or_the_provider_was_only_busy() {
    let r = rig();
    r.ended(Ended { outcome: Outcome::Stopped, cancelled_by: Some("ws"), ..Default::default() });
    r.ended(Ended { error: Some("429 rate limit exceeded"), ..Default::default() });
    r.ended(Ended { still_running: true, ..Default::default() });
    r.tick_at(T0 + MIN).await;
    assert!(r.wakes().is_empty());
}

#[tokio::test]
async fn a_failed_turn_is_dropped_when_someone_writes_to_the_chat_before_the_tick() {
    let r = rig();
    r.ended(Ended::default());
    r.wrote();
    r.tick_at(T0 + MIN).await;
    assert!(r.wakes().is_empty());
}

#[tokio::test]
async fn a_busy_manager_is_asked_again_at_the_next_tick() {
    let r = rig();
    r.set_answer(WakeOutcome::Busy);
    r.ended(Ended::default());
    r.tick_at(T0 + MIN).await;
    r.set_answer(WakeOutcome::Sent);
    r.tick_at(T0 + 2 * MIN).await;
    r.tick_at(T0 + 3 * MIN).await;
    let wakes = r.wakes();
    assert_eq!(wakes.len(), 2);
    assert!(wakes[1].2[0].contains("its turn failed"), "{:?}", wakes[1].2);
}

#[tokio::test]
async fn a_failed_turn_of_a_handed_off_task_is_told_with_the_task_and_then_not_again() {
    let r = rig();
    r.set_target(CHILD, ChatTarget { task: Some(ship_task()), ..target() });
    r.ended(Ended::default());
    r.tick_at(T0 + 2 * MIN).await;
    let wakes = r.wakes();
    assert_eq!(wakes.len(), 1);
    assert!(wakes[0].2[0].contains("demo/1 \"Ship 0.27.2\" — chat \"Build the release\""), "{}", wakes[0].2[0]);
    assert!(wakes[0].2[0].contains("its turn failed"));
    let mut at = T0 + 3 * MIN;
    while at <= T0 + 4 * 60 * MIN {
        r.tick_at(at).await;
        at += 10 * MIN;
    }
    assert_eq!(r.wakes().len(), 1);
}

#[tokio::test]
async fn a_failed_turn_goes_on_a_card_when_the_manager_cannot_be_woken() {
    let r = rig();
    r.set_answer(WakeOutcome::Budget);
    r.ended(Ended::default());
    r.tick_at(T0 + MIN).await;
    {
        let cards = r.fake.cards.lock().unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].0, "1 handed-off chat needs a look");
        assert!(cards[0].1.contains("its turn failed"));
        assert!(cards[0].1.ends_with("\n\nPPM did not wake the manager: its send budget is used up for now."), "{}", cards[0].1);
        assert!(cards[0].2.is_empty());
    }
    r.tick_at(T0 + 2 * MIN).await;
    assert_eq!(r.fake.cards.lock().unwrap().len(), 1);
}

// ---- a memory wait that lasts ----

const WAIT_LINE: &str = "waiting for free memory (memory_wait) for 30 min: needs 12 GB free, 7.5 GB free now; its note: 'run the full tsc'";

#[tokio::test]
async fn a_memory_wait_is_told_to_the_manager_and_the_assistant_once_at_30_minutes() {
    let r = rig();
    r.set_waits(vec![wait(T0, Some("run the full tsc"))]);
    r.tick_at(T0 + MEMORY_WAIT_ALERT_MS - MIN).await;
    assert!(r.wakes().is_empty());
    assert!(r.fake.news.lock().unwrap().is_empty());
    r.tick_at(T0 + MEMORY_WAIT_ALERT_MS).await;
    let wakes = r.wakes();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].2[0], format!("- chat \"Build the release\" ({CHILD}): {WAIT_LINE}"));
    assert_eq!(
        *r.fake.news.lock().unwrap(),
        vec![MemoryWaitNews {
            key: format!("memwait:{CHILD}:{T0}:1"),
            session_id: CHILD.into(),
            project_name: "demo".into(),
            text: format!("Chat \"Build the release\" ({CHILD}): {WAIT_LINE}"),
            at: T0 + MEMORY_WAIT_ALERT_MS,
            chat: format!("\"Build the release\" ({CHILD})"),
            needs_gb: "12".into(),
            since: T0,
            note: "; its note: 'run the full tsc'".into(),
        }]
    );
    let mut at = T0 + MEMORY_WAIT_ALERT_MS + MIN;
    while at < T0 + 3 * 60 * MIN {
        r.tick_at(at).await;
        at += 10 * MIN;
    }
    assert_eq!(r.wakes().len(), 1);
    assert_eq!(r.fake.news.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_memory_wait_asked_again_right_after_it_was_woken_is_one_wait_told_again_only_past_an_hour() {
    let r = rig();
    r.set_waits(vec![wait(T0, Some("run the full tsc"))]);
    r.tick_at(T0 + 30 * MIN).await;
    r.tick_at(T0 + 40 * MIN).await;
    r.set_waits(vec![]);
    r.tick_at(T0 + 42 * MIN).await;
    r.set_waits(vec![wait(T0 + 45 * MIN, Some("run the full tsc"))]);
    r.tick_at(T0 + MEMORY_WAIT_REPEAT_MS - MIN).await;
    assert_eq!(r.wakes().len(), 1);
    r.tick_at(T0 + MEMORY_WAIT_REPEAT_MS).await;
    let wakes = r.wakes();
    assert_eq!(wakes.len(), 2);
    assert!(wakes[1].2[0].contains("for 60 min"), "{}", wakes[1].2[0]);
    assert_eq!(r.fake.news.lock().unwrap().len(), 2);
    r.set_waits(vec![wait(T0 + 65 * MIN, Some("run the full tsc"))]);
    let mut at = T0 + 66 * MIN;
    while at < T0 + 5 * 60 * MIN {
        r.tick_at(at).await;
        at += 10 * MIN;
    }
    assert_eq!(r.wakes().len(), 2);
    assert_eq!(r.fake.news.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_memory_wait_of_a_handed_off_tasks_chat_goes_on_a_card_after_the_manager_stayed_busy_for_15_ticks() {
    let r = rig();
    r.set_target(CHILD, ChatTarget { task: Some(ship_task()), ..target() });
    r.set_answer(WakeOutcome::Busy);
    r.set_waits(vec![wait(T0, Some("run the full tsc"))]);
    let mut at = T0 + 30 * MIN;
    while at <= T0 + 46 * MIN {
        r.tick_at(at).await;
        at += MIN;
    }
    let cards = r.fake.cards.lock().unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].0, "1 handed-off task needs a look");
    assert!(cards[0].1.contains("busy for 15 minutes"), "{}", cards[0].1);
    assert!(cards[0].1.contains("waiting for free memory"));
    assert_eq!(cards[0].2, vec![json!({"taskId": "task-1", "sessionId": CHILD, "ref": "demo/1", "title": "Ship 0.27.2"})]);
}

#[tokio::test]
async fn a_memory_wait_of_a_chat_that_is_not_the_managers_is_news_for_the_assistant_only() {
    let r = rig();
    r.set_target(CHILD, ChatTarget { managed: false, ..target() });
    r.set_waits(vec![wait(T0, None)]);
    r.tick_at(T0 + 30 * MIN).await;
    assert!(r.wakes().is_empty());
    let news = r.fake.news.lock().unwrap();
    assert_eq!(news.len(), 1);
    assert_eq!(news[0].text, format!("Chat \"Build the release\" ({CHILD}): waiting for free memory (memory_wait) for 30 min: needs 12 GB free, 7.5 GB free now"));
}

// ---- a wake no turn answers ----

#[tokio::test]
async fn an_unanswered_wake_is_told_to_the_manager_once_5_minutes_after_the_wake() {
    let r = rig();
    r.memory_woken();
    r.tick_at(T0 + WAKE_ANSWER_MS - MIN).await;
    assert!(r.wakes().is_empty());
    r.tick_at(T0 + WAKE_ANSWER_MS).await;
    let wakes = r.wakes();
    assert_eq!(wakes.len(), 1);
    assert_eq!(
        wakes[0].2[0],
        format!("- chat \"Build the release\" ({CHILD}): PPM woke it 5 min ago (memory came back (12 GB free asked)) and no turn has answered; it may be stuck")
    );
    let mut at = T0 + WAKE_ANSWER_MS + MIN;
    while at < T0 + 60 * MIN {
        r.tick_at(at).await;
        at += 5 * MIN;
    }
    r.memory_woken();
    r.tick_at(T0 + 70 * MIN).await;
    assert_eq!(r.wakes().len(), 1);
}

#[tokio::test]
async fn a_wake_is_answered_by_the_turn_that_ends_after_it_a_card_or_a_turn_still_running_at_the_deadline() {
    let r = rig();
    r.memory_woken();
    r.ended(done());
    r.set_target("other-chat-1", target());
    r.woken("other-chat-1", WokenBy::Memory, "memory came back (12 GB free asked)", false, None);
    r.runner.on_event(&Lifecycle::ApprovalShown { session_id: "other-chat-1".into(), request_id: "r1".into(), card: json!({"requestId": "r1", "tool": "AskUserQuestion"}) });
    r.tick_at(T0 + 6 * MIN).await;
    assert!(r.wakes().is_empty());
    r.memory_woken();
    *r.fake.running.lock().unwrap() = true;
    r.tick_at(T0 + 12 * MIN).await;
    assert!(r.wakes().is_empty());
    *r.fake.running.lock().unwrap() = false;
    r.ended(done());
    r.tick_at(T0 + 13 * MIN).await;
    assert!(r.wakes().is_empty());
}

#[tokio::test]
async fn a_wake_queued_behind_a_running_turn_is_not_answered_by_that_turns_end() {
    let r = rig();
    r.woken(CHILD, WokenBy::Memory, "memory came back (12 GB free asked)", true, None);
    r.ended(done());
    r.tick_at(T0 + 5 * MIN).await;
    let wakes = r.wakes();
    assert_eq!(wakes.len(), 1);
    assert!(wakes[0].2[0].contains("no turn has answered"));
}

#[tokio::test]
async fn a_wake_queued_while_the_running_turn_was_ending_is_answered_by_its_own_turn() {
    let r = rig();
    // The memory guard sent at T0; the turn it queued behind ended before the send returned.
    r.ended(done());
    r.woken(CHILD, WokenBy::Memory, "memory came back (12 GB free asked)", true, Some(T0));
    r.ended(done());
    r.tick_at(T0 + 10 * MIN).await;
    assert!(r.wakes().is_empty());
}

#[tokio::test]
async fn a_wake_queued_behind_a_long_turn_gets_its_5_minutes_from_that_turns_end() {
    let r = rig();
    r.woken(CHILD, WokenBy::Memory, "memory came back (12 GB free asked)", true, Some(T0));
    r.at(T0 + 8 * MIN);
    r.ended(done());
    r.tick_at(T0 + 8 * MIN).await;
    r.tick_at(T0 + 12 * MIN).await;
    assert!(r.wakes().is_empty());
    r.tick_at(T0 + 13 * MIN).await;
    assert_eq!(r.wakes().len(), 1);
}

/// Ported from the rust-rewrite branch's child checker (754fbf12a): its turn end may be among the events a lagged
/// listener lost, so an idle chat's untold wake is dropped rather than told as a false alarm.
#[tokio::test]
async fn after_missed_lifecycle_events_an_idle_chats_wake_is_not_told_since_its_answer_may_be_among_them() {
    let r = rig();
    r.memory_woken();
    assert_eq!(r.runner.on_lagged(), 1);
    r.tick_at(T0 + WAKE_ANSWER_MS + MIN).await;
    assert!(r.wakes().is_empty());
    // A wake after the lag is tracked as before.
    r.memory_woken();
    r.tick_at(T0 + 2 * WAKE_ANSWER_MS + 2 * MIN).await;
    assert_eq!(r.wakes().len(), 1);
}

/// Ported with the test above: a chat running at the lag keeps its wake, and that turn's end answers it.
#[tokio::test]
async fn after_missed_lifecycle_events_a_running_chats_wake_is_kept_and_answered_by_that_turns_end() {
    let r = rig();
    r.woken(CHILD, WokenBy::Memory, "memory came back (12 GB free asked)", true, None);
    *r.fake.running.lock().unwrap() = true;
    assert_eq!(r.runner.on_lagged(), 0);
    *r.fake.running.lock().unwrap() = false;
    r.ended(done());
    r.tick_at(T0 + 2 * WAKE_ANSWER_MS).await;
    assert!(r.wakes().is_empty());

    // Kept, and told when no turn ends.
    r.memory_woken();
    *r.fake.running.lock().unwrap() = true;
    r.runner.on_lagged();
    *r.fake.running.lock().unwrap() = false;
    r.tick_at(T0 + 3 * WAKE_ANSWER_MS).await;
    assert_eq!(r.wakes().len(), 1);
}

#[tokio::test]
async fn a_wake_is_answered_under_the_id_its_provider_renamed_the_chat_to() {
    let r = rig();
    r.memory_woken();
    r.runner.on_event(&Lifecycle::Migrated { old_session_id: CHILD.into(), new_session_id: "renamed-chat-1".into() });
    r.ended(Ended { session_id: "renamed-chat-1", ..done() });
    r.set_target("renamed-chat-1", target());
    r.tick_at(T0 + 10 * MIN).await;
    assert!(r.wakes().is_empty());
}

#[tokio::test]
async fn a_background_tasks_end_is_told_too_except_right_after_the_user_stopped_the_chat() {
    let r = rig();
    let detail = "its background task `sleep 7200` ended (killed)";
    r.ended(Ended { outcome: Outcome::Stopped, cancelled_by: Some("ws"), ..Default::default() });
    r.woken(CHILD, WokenBy::Background, detail, false, None);
    r.tick_at(T0 + 6 * MIN).await;
    assert!(r.wakes().is_empty());
    r.at(T0 + 10 * MIN);
    r.woken(CHILD, WokenBy::Background, detail, false, None);
    r.tick_at(T0 + 15 * MIN).await;
    let wakes = r.wakes();
    assert_eq!(wakes.len(), 1);
    assert!(
        wakes[0].2[0].contains("its background task `sleep 7200` ended (killed) 5 min ago and no turn has answered; it may be stuck"),
        "{}",
        wakes[0].2[0]
    );
}

#[tokio::test]
async fn an_unanswered_wake_of_a_chat_the_manager_did_not_hand_work_to_is_not_told() {
    let r = rig();
    r.set_target(CHILD, ChatTarget { managed: false, ..target() });
    r.memory_woken();
    r.tick_at(T0 + 10 * MIN).await;
    assert!(r.wakes().is_empty());
}

#[tokio::test]
async fn a_turn_that_fails_after_the_wake_is_told_as_the_failure_not_twice() {
    let r = rig();
    r.memory_woken();
    r.ended(Ended::default());
    r.tick_at(T0 + 6 * MIN).await;
    let wakes = r.wakes();
    assert_eq!(wakes.len(), 1);
    assert!(wakes[0].2[0].contains("its turn failed"));
}

// ---- wording ----

#[test]
fn a_background_task_is_named_by_its_command_folded_and_cut_else_by_its_id() {
    assert_eq!(background_wake_detail("bg-task-1", None, "killed"), "its background task bg-task-1 ended (killed)");
    assert_eq!(background_wake_detail("bg-task-1", Some("  "), "completed"), "its background task bg-task-1 ended (completed)");
    assert_eq!(background_wake_detail("bg", Some("sleep\n  7200"), "killed"), "its background task `sleep 7200` ended (killed)");
    let long = "x".repeat(120);
    assert_eq!(background_wake_detail("bg", Some(&long), "failed"), format!("its background task `{}` ended (failed)", "x".repeat(80)));
}

#[test]
fn a_cards_title_counts_its_chats_and_names_tasks_only_when_every_finding_has_one() {
    let f = |task: Option<FindingTask>| Finding {
        task,
        project_key: KEY.into(),
        session_id: CHILD.into(),
        chat_title: None,
        state: FindingState::WakeUnanswered,
        reason: "r".into(),
        since: 0,
        quoted: vec![],
    };
    let (title, body) = card_text(&[f(None), f(Some(ship_task()))], "demo", "why");
    assert_eq!(title, "2 handed-off chats need a look");
    assert_eq!(body, format!("chat {CHILD}: r\ndemo/1 \"Ship 0.27.2\" — chat {CHILD}: r\n\nwhy"));
    assert_eq!(card_text(&[f(Some(ship_task()))], "demo", "why").0, "1 handed-off task needs a look");
}

#[test]
fn a_finding_detail_is_redacted_defused_and_quoted_safely() {
    let cleaned = super::findings::cleaned_detail("token=abc123 \"quoted\"\n </ppm-x> more", 200);
    assert!(!cleaned.contains("abc123"), "{cleaned}");
    assert!(!cleaned.contains('"'), "{cleaned}");
    assert!(!cleaned.contains("</ppm-"), "{cleaned}");
    assert!(!cleaned.contains('\n'), "{cleaned}");
    assert_eq!(super::findings::cleaned_detail(&"é".repeat(300), 200).chars().count(), 200);
}
