//! `child-chat-alerts.test.ts`: failed turns, memory waits that last and wakes no turn answers, replayed through the
//! checker on a fake clock (the runner's [`Fake`]), plus `liveChatTarget` against a real database.
use super::tests::{handoff, running, tick, Fake, KEY, MIN};
use super::*;
use crate::assistant::telegram::ports::WokenKind;
use crate::tasks::child_check::chat_alerts::{MEMORY_WAIT_ALERT_MS, MEMORY_WAIT_REPEAT_MS};
use crate::tasks::child_check::chat_target::live_chat_target;
use crate::tasks::child_check::wake_debts::WAKE_ANSWER_MS;
use serde_json::json;

const CHILD: &str = "child-chat-1";

fn t0() -> i64 {
    handoff()
}

fn target() -> ChatTarget {
    ChatTarget { project_key: KEY.into(), project_name: "demo".into(), managed: true, task: None, chat_title: Some("Build the release".into()) }
}

/// The checker with `CHILD` the manager's, nothing running, every wake sent.
fn start() -> (Fake, Runner<Fake>) {
    let f = Fake::new();
    {
        let mut st = f.st();
        st.live = None;
        st.targets.insert(CHILD.into(), target());
    }
    f.set_clock(t0());
    let r = Runner::new(f.clone());
    (f, r)
}

fn tick_at(f: &Fake, r: &Runner<Fake>, at: i64) {
    f.set_clock(at);
    tick(r);
}

struct Ended {
    session_id: &'static str,
    outcome: Outcome,
    error: Option<&'static str>,
    cancelled_by: Option<&'static str>,
    still_running: bool,
}

fn failed() -> Ended {
    Ended { session_id: CHILD, outcome: Outcome::Failed, error: Some("Claude Code process exited with code 1"), cancelled_by: None, still_running: false }
}

fn done() -> Ended {
    Ended { outcome: Outcome::Done, ..failed() }
}

fn turn_ended(r: &Runner<Fake>, e: Ended) {
    r.on_lifecycle(&Lifecycle::TurnEnded {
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

fn user_message(r: &Runner<Fake>, text: &str, origin: &str) {
    r.on_lifecycle(&Lifecycle::UserMessage {
        session_id: CHILD.into(),
        project_name: "demo".into(),
        text: text.into(),
        origin: origin.into(),
        trace_origin: None,
        image_count: 0,
    });
}

fn woken(r: &Runner<Fake>, session_id: &str, kind: WokenKind, detail: &str, queued: bool, sent_at: Option<i64>) {
    r.on_lifecycle(&Lifecycle::Woken {
        session_id: session_id.into(),
        kind,
        detail: detail.into(),
        queued,
        sent_at,
        project_name: "demo".into(),
        provider_id: "claude".into(),
    });
}

fn memory_woken(r: &Runner<Fake>) {
    woken(r, CHILD, WokenKind::Memory, "memory came back (12 GB free asked)", false, None);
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

/// A task handed off to the child at T0, its transcript last written a minute later.
fn hand_off(f: &Fake, title: &str) -> String {
    let task = f.handed_off(CHILD, title);
    let ts = jiff::Timestamp::from_millisecond(t0() + MIN).unwrap();
    f.append(&json!({"type":"assistant","timestamp":ts.to_string(),"message":{"content":[{"type":"text","text":"Working."}]}}).to_string());
    std::fs::File::options().write(true).open(&*f.file).unwrap().set_modified(std::time::SystemTime::from(ts)).unwrap();
    task
}

fn task_target(f: &Fake, task: &str) -> ChatTarget {
    let (number, title): (i64, String) = f.db.lock().unwrap().query_row("SELECT number,title FROM tasks WHERE id=?", [task], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    ChatTarget { task: Some(FindingTask { id: task.into(), number, title, project_key: KEY.into() }), ..target() }
}

fn wake_count(f: &Fake) -> usize {
    f.st().wakes.len()
}

fn first_line(f: &Fake, i: usize) -> String {
    f.st().wakes[i].2[0].clone()
}

// ---- a failed turn of a manager's chat ----

#[test]
fn a_failed_turn_wakes_the_manager_once_at_the_next_tick_naming_the_chat_and_the_error() {
    let (f, r) = start();
    turn_ended(&r, failed());
    tick_at(&f, &r, t0() + MIN);
    assert_eq!(wake_count(&f), 1);
    assert_eq!(f.st().wakes[0].1, KEY);
    assert_eq!(
        first_line(&f, 0),
        format!("- chat \"Build the release\" ({CHILD}): its turn failed (an error: Claude Code process exited with code 1); it stopped there and nothing will restart it")
    );
    tick_at(&f, &r, t0() + 2 * MIN);
    tick_at(&f, &r, t0() + 60 * MIN);
    assert_eq!(wake_count(&f), 1);
}

#[test]
fn a_failed_turn_is_told_once_more_if_it_fails_again_after_the_nudge_then_not_until_a_turn_ends_normally() {
    let (f, r) = start();
    turn_ended(&r, failed());
    tick_at(&f, &r, t0() + MIN);
    turn_ended(&r, failed());
    tick_at(&f, &r, t0() + 2 * MIN);
    turn_ended(&r, failed());
    tick_at(&f, &r, t0() + 3 * MIN);
    assert_eq!(wake_count(&f), 2);
    turn_ended(&r, done());
    turn_ended(&r, failed());
    tick_at(&f, &r, t0() + 4 * MIN);
    assert_eq!(wake_count(&f), 3);
}

#[test]
fn a_failed_turn_is_not_told_for_a_chat_the_manager_did_not_hand_work_to_nor_for_an_assistant_session() {
    let (f, r) = start();
    f.st().targets.insert(CHILD.into(), ChatTarget { managed: false, ..target() });
    turn_ended(&r, failed());
    turn_ended(&r, Ended { session_id: "assistant-session-1", ..failed() });
    tick_at(&f, &r, t0() + MIN);
    assert_eq!(wake_count(&f), 0);
}

#[test]
fn a_failed_turn_is_not_told_when_the_user_stopped_it_or_the_provider_was_only_busy() {
    let (f, r) = start();
    turn_ended(&r, Ended { outcome: Outcome::Stopped, cancelled_by: Some("ws"), ..failed() });
    turn_ended(&r, Ended { error: Some("429 rate limit exceeded"), ..failed() });
    turn_ended(&r, Ended { still_running: true, ..failed() });
    tick_at(&f, &r, t0() + MIN);
    assert_eq!(wake_count(&f), 0);
}

#[test]
fn a_failed_turn_is_dropped_when_someone_writes_to_the_chat_before_the_tick() {
    let (f, r) = start();
    turn_ended(&r, failed());
    user_message(&r, "go on", "ws");
    tick_at(&f, &r, t0() + MIN);
    assert_eq!(wake_count(&f), 0);
}

#[test]
fn a_failed_turn_asks_a_busy_manager_again_at_the_next_tick() {
    let (f, r) = start();
    f.st().wake_answer = WakeAnswer::Again;
    turn_ended(&r, failed());
    tick_at(&f, &r, t0() + MIN);
    f.st().wake_answer = WakeAnswer::Sent;
    tick_at(&f, &r, t0() + 2 * MIN);
    tick_at(&f, &r, t0() + 3 * MIN);
    assert_eq!(wake_count(&f), 2);
    assert!(first_line(&f, 1).contains("its turn failed"));
}

#[test]
fn a_failed_turn_of_a_handed_off_task_is_told_with_the_task_and_the_checker_then_says_nothing_more_about_it() {
    let (f, r) = start();
    let task = hand_off(&f, "Ship 0.27.2");
    let t = task_target(&f, &task);
    f.st().targets.insert(CHILD.into(), t);
    turn_ended(&r, failed());
    tick_at(&f, &r, t0() + 2 * MIN);
    assert_eq!(wake_count(&f), 1);
    assert!(first_line(&f, 0).contains("demo/1 \"Ship 0.27.2\" — chat \"Build the release\""), "{}", first_line(&f, 0));
    assert!(first_line(&f, 0).contains("its turn failed"));
    // Idle with no result: the checker would say "went idle" from here, about the same stop.
    let mut at = t0() + 3 * MIN;
    while at <= t0() + 4 * 60 * MIN {
        tick_at(&f, &r, at);
        at += MIN;
    }
    assert_eq!(wake_count(&f), 1);
}

#[test]
fn after_a_failure_went_idle_stays_quiet_but_a_stall_once_the_manager_nudged_it_is_told() {
    let (f, r) = start();
    hand_off(&f, "Ship 0.27.2");
    turn_ended(&r, failed());
    tick_at(&f, &r, t0() + 2 * MIN);
    assert_eq!(wake_count(&f), 1);
    // The manager nudges; the new turn runs and then writes nothing for a whole interval.
    user_message(&r, "retry", "session");
    f.st().live = running();
    let mut at = t0() + 3 * MIN;
    while at <= t0() + 40 * MIN {
        tick_at(&f, &r, at);
        at += MIN;
    }
    assert_eq!(wake_count(&f), 2);
    assert!(first_line(&f, 1).contains("demo/1"), "{}", first_line(&f, 1));
    assert!(first_line(&f, 1).contains("stalled, no new output"), "{}", first_line(&f, 1));
}

#[test]
fn a_failed_turn_goes_on_a_card_when_the_manager_cannot_be_woken() {
    let (f, r) = start();
    f.st().wake_answer = WakeAnswer::Budget;
    turn_ended(&r, failed());
    tick_at(&f, &r, t0() + MIN);
    {
        let st = f.st();
        assert_eq!(st.cards.len(), 1);
        assert_eq!(st.cards[0].0, "1 handed-off chat needs a look");
        assert!(st.cards[0].1.contains("its turn failed"));
        assert!(st.cards[0].3.is_empty());
    }
    tick_at(&f, &r, t0() + 2 * MIN);
    assert_eq!(f.st().cards.len(), 1);
}

// ---- a memory wait that lasts ----

#[test]
fn a_lasting_memory_wait_is_told_to_the_manager_and_the_assistant_once_at_30_minutes() {
    let (f, r) = start();
    f.st().waits = vec![wait(t0(), Some("run the full tsc"))];
    tick_at(&f, &r, t0() + MEMORY_WAIT_ALERT_MS - MIN);
    assert_eq!(wake_count(&f), 0);
    assert!(f.st().news.is_empty());
    tick_at(&f, &r, t0() + MEMORY_WAIT_ALERT_MS);
    let line = "waiting for free memory (memory_wait) for 30 min: needs 12 GB free, 7.5 GB free now; its note: 'run the full tsc'";
    assert_eq!(wake_count(&f), 1);
    assert_eq!(first_line(&f, 0), format!("- chat \"Build the release\" ({CHILD}): {line}"));
    assert_eq!(
        f.st().news,
        vec![MemoryWaitNews {
            key: format!("memwait:{CHILD}:{}:1", t0()),
            session_id: CHILD.into(),
            project_name: "demo".into(),
            text: format!("Chat \"Build the release\" ({CHILD}): {line}"),
            at: t0() + MEMORY_WAIT_ALERT_MS,
        }]
    );
    let mut at = t0() + MEMORY_WAIT_ALERT_MS + MIN;
    while at < t0() + 3 * 60 * MIN {
        tick_at(&f, &r, at);
        at += 10 * MIN;
    }
    assert_eq!(wake_count(&f), 1);
    assert_eq!(f.st().news.len(), 1);
}

#[test]
fn a_wait_asked_again_right_after_its_wake_is_one_wait_told_again_only_past_an_hour_then_never() {
    let (f, r) = start();
    f.st().waits = vec![wait(t0(), Some("run the full tsc"))];
    tick_at(&f, &r, t0() + 30 * MIN);
    tick_at(&f, &r, t0() + 40 * MIN);
    f.st().waits = vec![];
    tick_at(&f, &r, t0() + 42 * MIN);
    f.st().waits = vec![wait(t0() + 45 * MIN, Some("run the full tsc"))];
    tick_at(&f, &r, t0() + MEMORY_WAIT_REPEAT_MS - MIN);
    assert_eq!(wake_count(&f), 1);
    tick_at(&f, &r, t0() + MEMORY_WAIT_REPEAT_MS);
    assert_eq!(wake_count(&f), 2);
    assert!(first_line(&f, 1).contains("for 60 min"), "{}", first_line(&f, 1));
    assert_eq!(f.st().news.len(), 2);
    f.st().waits = vec![wait(t0() + 65 * MIN, Some("run the full tsc"))];
    let mut at = t0() + 66 * MIN;
    while at < t0() + 5 * 60 * MIN {
        tick_at(&f, &r, at);
        at += 10 * MIN;
    }
    assert_eq!(wake_count(&f), 2);
    assert_eq!(f.st().news.len(), 2);
}

#[test]
fn a_handed_off_tasks_memory_wait_goes_on_a_card_after_the_manager_stayed_busy_for_15_ticks() {
    let (f, r) = start();
    let task = hand_off(&f, "Run the tests");
    let t = task_target(&f, &task);
    {
        let mut st = f.st();
        st.targets.insert(CHILD.into(), t);
        st.wake_answer = WakeAnswer::Again;
        st.waits = vec![wait(t0(), Some("run the full tsc"))];
    }
    let mut at = t0() + 30 * MIN;
    while at <= t0() + 46 * MIN {
        tick_at(&f, &r, at);
        at += MIN;
    }
    let st = f.st();
    assert_eq!(st.cards.len(), 1);
    assert!(st.cards[0].1.contains("busy for 15 minutes"), "{}", st.cards[0].1);
    assert!(st.cards[0].1.contains("waiting for free memory"), "{}", st.cards[0].1);
}

#[test]
fn a_memory_wait_of_a_chat_that_is_not_the_managers_is_news_for_the_assistant_only() {
    let (f, r) = start();
    {
        let mut st = f.st();
        st.targets.insert(CHILD.into(), ChatTarget { managed: false, ..target() });
        st.waits = vec![wait(t0(), None)];
    }
    tick_at(&f, &r, t0() + 30 * MIN);
    assert_eq!(wake_count(&f), 0);
    let news = f.st().news.clone();
    assert_eq!(news.len(), 1);
    assert_eq!(
        news[0].text,
        format!("Chat \"Build the release\" ({CHILD}): waiting for free memory (memory_wait) for 30 min: needs 12 GB free, 7.5 GB free now")
    );
}

#[test]
fn a_handed_off_chat_is_not_reported_as_went_idle_while_it_waits_for_memory() {
    let (f, r) = start();
    let task = hand_off(&f, "Run the tests");
    // The wait is short: the chat alerts say nothing yet, and the checker must not either.
    f.st().waits = vec![wait(t0() + 2 * MIN, Some("run the full tsc"))];
    tick_at(&f, &r, t0() + 31 * MIN);
    assert_eq!(wake_count(&f), 0);
    assert_eq!(f.row(&task).unwrap()["state"], "running");
    // Just woken: its wake message is on the way, so it is still not idle.
    {
        let mut st = f.st();
        st.waits = vec![];
        st.woken = true;
    }
    let r = Runner::new(f.clone());
    tick_at(&f, &r, t0() + 32 * MIN);
    assert_eq!(wake_count(&f), 0);
    // Woken a while ago, and idle again with no result: now it went idle.
    f.st().woken = false;
    tick_at(&f, &r, t0() + 33 * MIN);
    assert_eq!(wake_count(&f), 1);
    assert!(first_line(&f, 0).contains("finished without a result (went idle)"), "{}", first_line(&f, 0));
}

// ---- a wake no turn answers ----

#[test]
fn an_unanswered_wake_is_told_to_the_manager_once_5_minutes_after_it() {
    let (f, r) = start();
    memory_woken(&r);
    tick_at(&f, &r, t0() + WAKE_ANSWER_MS - MIN);
    assert_eq!(wake_count(&f), 0);
    tick_at(&f, &r, t0() + WAKE_ANSWER_MS);
    assert_eq!(wake_count(&f), 1);
    assert_eq!(
        first_line(&f, 0),
        format!("- chat \"Build the release\" ({CHILD}): PPM woke it 5 min ago (memory came back (12 GB free asked)) and no turn has answered; it may be stuck")
    );
    let mut at = t0() + WAKE_ANSWER_MS + MIN;
    while at < t0() + 60 * MIN {
        tick_at(&f, &r, at);
        at += 5 * MIN;
    }
    memory_woken(&r);
    tick_at(&f, &r, t0() + 70 * MIN);
    assert_eq!(wake_count(&f), 1);
}

#[test]
fn a_wake_is_answered_by_the_turn_that_ends_after_it_a_card_or_a_turn_still_running_at_the_deadline() {
    let (f, r) = start();
    memory_woken(&r);
    turn_ended(&r, done());
    woken(&r, "other-chat-1", WokenKind::Memory, "memory came back (12 GB free asked)", false, None);
    f.st().targets.insert("other-chat-1".into(), target());
    r.on_lifecycle(&Lifecycle::ApprovalShown {
        session_id: "other-chat-1".into(),
        request_id: "r1".into(),
        card: json!({"requestId":"r1","tool":"AskUserQuestion","input":{},"isQuestion":true}),
    });
    tick_at(&f, &r, t0() + 6 * MIN);
    assert_eq!(wake_count(&f), 0);
    memory_woken(&r);
    f.st().live = running();
    tick_at(&f, &r, t0() + 12 * MIN);
    assert_eq!(wake_count(&f), 0);
    f.st().live = None;
    turn_ended(&r, done());
    tick_at(&f, &r, t0() + 13 * MIN);
    assert_eq!(wake_count(&f), 0);
}

#[test]
fn a_wake_queued_behind_a_running_turn_is_not_answered_by_that_turns_end() {
    let (f, r) = start();
    woken(&r, CHILD, WokenKind::Memory, "memory came back (12 GB free asked)", true, None);
    turn_ended(&r, done());
    tick_at(&f, &r, t0() + 5 * MIN);
    assert_eq!(wake_count(&f), 1);
    assert!(first_line(&f, 0).contains("no turn has answered"));
}

#[test]
fn a_wake_queued_while_the_running_turn_was_ending_is_answered_by_its_own_turn() {
    let (f, r) = start();
    // The memory guard sent at T0; the turn it queued behind ended before the send returned.
    turn_ended(&r, done());
    woken(&r, CHILD, WokenKind::Memory, "memory came back (12 GB free asked)", true, Some(t0()));
    turn_ended(&r, done());
    tick_at(&f, &r, t0() + 10 * MIN);
    assert_eq!(wake_count(&f), 0);
}

#[test]
fn after_missed_lifecycle_events_an_idle_chats_wake_is_not_told_since_its_answer_may_be_among_them() {
    let (f, r) = start();
    memory_woken(&r);
    // The turn that answered it ended while the listener lagged: its `turn_ended` never arrived.
    assert_eq!(r.on_lagged(), 1);
    tick_at(&f, &r, t0() + WAKE_ANSWER_MS + MIN);
    assert_eq!(wake_count(&f), 0);
    // A wake after the lag is tracked as before.
    memory_woken(&r);
    tick_at(&f, &r, t0() + 2 * WAKE_ANSWER_MS + 2 * MIN);
    assert_eq!(wake_count(&f), 1);
}

#[test]
fn after_missed_lifecycle_events_a_running_chats_wake_is_kept_and_answered_by_that_turns_end() {
    let (f, r) = start();
    woken(&r, CHILD, WokenKind::Memory, "memory came back (12 GB free asked)", true, None);
    f.st().live = running();
    // Running at the lag: whether it is the turn the wake queued behind is unknown, so its end answers it.
    assert_eq!(r.on_lagged(), 0);
    f.st().live = None;
    turn_ended(&r, done());
    tick_at(&f, &r, t0() + 2 * WAKE_ANSWER_MS);
    assert_eq!(wake_count(&f), 0);

    // Kept, and told when no turn ends.
    memory_woken(&r);
    f.st().live = running();
    r.on_lagged();
    f.st().live = None;
    tick_at(&f, &r, t0() + 3 * WAKE_ANSWER_MS);
    assert_eq!(wake_count(&f), 1);
}

#[test]
fn a_wake_queued_behind_a_long_turn_gets_its_5_minutes_from_that_turns_end() {
    let (f, r) = start();
    woken(&r, CHILD, WokenKind::Memory, "memory came back (12 GB free asked)", true, Some(t0()));
    f.set_clock(t0() + 8 * MIN);
    turn_ended(&r, done());
    tick_at(&f, &r, t0() + 8 * MIN);
    tick_at(&f, &r, t0() + 12 * MIN);
    assert_eq!(wake_count(&f), 0);
    tick_at(&f, &r, t0() + 13 * MIN);
    assert_eq!(wake_count(&f), 1);
}

#[test]
fn a_wake_is_answered_under_the_id_its_provider_renamed_the_chat_to() {
    let (f, r) = start();
    memory_woken(&r);
    r.on_lifecycle(&Lifecycle::Migrated { old_session_id: CHILD.into(), new_session_id: "renamed-chat-1".into() });
    turn_ended(&r, Ended { session_id: "renamed-chat-1", ..done() });
    f.st().targets.insert("renamed-chat-1".into(), target());
    tick_at(&f, &r, t0() + 10 * MIN);
    assert_eq!(wake_count(&f), 0);
}

#[test]
fn a_background_task_ending_is_a_wake_too_except_right_after_the_user_stopped_the_chat() {
    let (f, r) = start();
    let detail = "its background task `sleep 7200` ended (killed)";
    turn_ended(&r, Ended { outcome: Outcome::Stopped, cancelled_by: Some("ws"), ..failed() });
    woken(&r, CHILD, WokenKind::Background, detail, false, None);
    tick_at(&f, &r, t0() + 6 * MIN);
    assert_eq!(wake_count(&f), 0);
    f.set_clock(t0() + 10 * MIN);
    woken(&r, CHILD, WokenKind::Background, detail, false, None);
    tick_at(&f, &r, t0() + 15 * MIN);
    assert_eq!(wake_count(&f), 1);
    assert!(
        first_line(&f, 0).contains("its background task `sleep 7200` ended (killed) 5 min ago and no turn has answered; it may be stuck"),
        "{}",
        first_line(&f, 0)
    );
}

#[test]
fn an_unanswered_wake_of_a_chat_the_manager_did_not_hand_work_to_is_not_told() {
    let (f, r) = start();
    f.st().targets.insert(CHILD.into(), ChatTarget { managed: false, ..target() });
    memory_woken(&r);
    tick_at(&f, &r, t0() + 10 * MIN);
    assert_eq!(wake_count(&f), 0);
}

#[test]
fn a_turn_that_fails_after_the_wake_is_told_as_the_failure_not_twice() {
    let (f, r) = start();
    memory_woken(&r);
    turn_ended(&r, failed());
    tick_at(&f, &r, t0() + 6 * MIN);
    assert_eq!(wake_count(&f), 1);
    assert!(first_line(&f, 0).contains("its turn failed"));
}

// ---- liveChatTarget ----

struct ProjectDb {
    _dir: tempfile::TempDir,
    db: crate::storage::Db,
    key: String,
}

fn project_db() -> ProjectDb {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let proj = dir.path().join("demo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    let db = crate::storage::open(&home).unwrap();
    let path = proj.to_string_lossy().into_owned();
    let key = crate::chat::remembered_approvals::project_key(&path);
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&path]).unwrap();
    db.execute("INSERT INTO task_projects(project_key,project_path,enabled) VALUES(?1,?2,1)", [&key, &path]).unwrap();
    db.execute(
        "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?2,'manager-chat-1','claude','user',1)",
        [&key, &path],
    )
    .unwrap();
    ProjectDb { _dir: dir, db, key }
}

fn chat_of(d: &ProjectDb, id: &str) {
    d.db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','New Chat','2026-12-09T00:00:00.000Z')", [id]).unwrap();
}

fn task_worked_by(d: &ProjectDb, id: &str, title: &str, chat: &str) {
    let n: i64 = d.db.query_row("SELECT coalesce(max(number),0)+1 FROM tasks", [], |r| r.get(0)).unwrap();
    d.db.execute(
        "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at,working_session_id)
         VALUES(?1,?2,?3,?4,'s','later','should',0,0,?5)",
        params![id, d.key, n, title, chat],
    )
    .unwrap();
}

#[test]
fn a_chat_is_the_managers_when_it_opened_it_through_another_or_the_chat_works_an_open_task() {
    let d = project_db();
    for id in ["manager-chat-1", "middle-chat-1", CHILD, "user-chat-1"] {
        chat_of(&d, id);
    }
    d.db.execute("INSERT INTO chat_spawns(child,parent) VALUES('middle-chat-1','manager-chat-1'),(?1,'middle-chat-1')", [CHILD]).unwrap();
    let child = live_chat_target(&d.db, CHILD).unwrap();
    assert_eq!((child.project_key.as_str(), child.managed, child.task.is_none()), (d.key.as_str(), true, true));
    assert_eq!(child.project_name, "demo");
    assert!(!live_chat_target(&d.db, "user-chat-1").unwrap().managed);
    assert!(!live_chat_target(&d.db, "manager-chat-1").unwrap().managed);
    task_worked_by(&d, "task-fix-1", "Fix it", "user-chat-1");
    let user = live_chat_target(&d.db, "user-chat-1").unwrap();
    assert!(user.managed);
    let task = user.task.unwrap();
    assert_eq!((task.id.as_str(), task.title.as_str()), ("task-fix-1", "Fix it"));
    assert!(live_chat_target(&d.db, "unknown-chat-9").is_none());
}

#[test]
fn finds_the_task_of_a_chat_that_was_renamed_after_the_task_named_it() {
    let d = project_db();
    chat_of(&d, "draft-chat-01");
    task_worked_by(&d, "task-port-1", "Port it", "draft-chat-01");
    chat_of(&d, "thread-chat-01");
    d.db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('draft-chat-01','thread-chat-01')", []).unwrap();
    let t = live_chat_target(&d.db, "thread-chat-01").unwrap();
    assert!(t.managed);
    assert_eq!(t.task.unwrap().id, "task-port-1");
}

#[test]
fn works_for_another_chat_only_when_one_opened_it_or_it_works_a_task_never_the_manager() {
    let d = project_db();
    for id in ["manager-chat-1", "parent-chat-1", CHILD, "plain-chat-1", "user-chat-1"] {
        chat_of(&d, id);
    }
    d.db.execute("INSERT INTO chat_spawns(child,parent) VALUES(?1,'parent-chat-1'),('manager-chat-1','parent-chat-1')", [CHILD]).unwrap();
    task_worked_by(&d, "task-x-1", "Do it", "user-chat-1");
    use crate::tasks::child_check::chat_target::works_for_another_chat;
    assert!(works_for_another_chat(&d.db, CHILD));
    assert!(works_for_another_chat(&d.db, "user-chat-1"));
    assert!(!works_for_another_chat(&d.db, "plain-chat-1"));
    assert!(!works_for_another_chat(&d.db, "manager-chat-1"));
}
