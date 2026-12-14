//! The waiting-task reminder: who is due, what is said, and how the runner tells it.
use super::{
    plan::{self, due_nudge, plan, Item, ProjectNudge, Told, DAY_MS, MAX_PER_WAKE},
    read_told, record,
    runner::{Env, Runner, Snapshot, MAX_BUSY_TRIES},
};
use crate::{
    assistant::telegram::ports::BoxFut,
    tasks::{child_alerts::teller::WakeOutcome, waiting_on_me::WaitingTask},
};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

/// 2026-12-14T00:00:00Z.
const NOW: i64 = 1_797_206_400_000;
const TODAY: &str = "2026-12-14";

fn task(id: &str, project: &str, waited_days: i64) -> WaitingTask {
    WaitingTask {
        id: id.into(),
        project_key: format!("/p/{project}"),
        project: project.into(),
        number: id.trim_start_matches(|c: char| !c.is_ascii_digit()).parse().unwrap_or(0),
        title: format!("Task {id}"),
        status_id: "w".into(),
        working_session_id: None,
        due_date: None,
        due_at_ms: None,
        waited_since: Some(NOW - waited_days * DAY_MS),
        open_decision: false,
        covered: false,
    }
}

fn told(t: &WaitingTask, nudges: i64, days_ago: i64) -> Told {
    Told { nudges, last_at: NOW - days_ago * DAY_MS, waiting_key: plan::waiting_key(t) }
}

#[test]
fn first_reminder_after_three_days_and_never_for_a_covered_or_unknown_wait() {
    assert_eq!(due_nudge(&task("t1", "ppm", 2), None, NOW, TODAY), None);
    assert_eq!(due_nudge(&task("t1", "ppm", 3), None, NOW, TODAY), Some(1));
    let mut covered = task("t1", "ppm", 30);
    covered.covered = true;
    assert_eq!(due_nudge(&covered, None, NOW, TODAY), None);
    let mut unknown = task("t1", "ppm", 30);
    unknown.waited_since = None;
    assert_eq!(due_nudge(&unknown, None, NOW, TODAY), None);
}

#[test]
fn a_task_due_later_is_left_alone_and_an_overdue_one_is_not() {
    let mut t = task("t1", "ppm", 5);
    for (due, want) in [("2026-12-20", None), (TODAY, None), ("2026-12-13", Some(1))] {
        t.due_date = Some(due.into());
        assert_eq!(due_nudge(&t, None, NOW, TODAY), want, "due {due}");
    }
    t.due_date = None;
    t.due_at_ms = Some(NOW + 3_600_000);
    assert_eq!(due_nudge(&t, None, NOW, TODAY), None);
    t.due_at_ms = Some(NOW - 3_600_000);
    assert_eq!(due_nudge(&t, None, NOW, TODAY), Some(1));
}

#[test]
fn second_reminder_at_ten_days_a_week_after_the_first_then_never_again() {
    let t9 = task("t1", "ppm", 9);
    assert_eq!(due_nudge(&t9, Some(&told(&t9, 1, 6)), NOW, TODAY), None);
    let t10 = task("t1", "ppm", 10);
    assert_eq!(due_nudge(&t10, Some(&told(&t10, 1, 7)), NOW, TODAY), Some(2));
    // Ten days old the first time it was told: the second waits a week.
    let t12 = task("t1", "ppm", 12);
    assert_eq!(due_nudge(&t12, Some(&told(&t12, 1, 1)), NOW, TODAY), None);
    let t40 = task("t1", "ppm", 40);
    assert_eq!(due_nudge(&t40, Some(&told(&t40, 2, 20)), NOW, TODAY), None);
}

#[test]
fn a_new_wait_starts_the_count_again() {
    let old = task("t1", "ppm", 40);
    let told_twice = told(&old, 2, 20);
    let mut moved = task("t1", "ppm", 4);
    assert_eq!(due_nudge(&moved, Some(&told_twice), NOW, TODAY), Some(1), "the wait began again");
    moved = old.clone();
    moved.status_id = "other".into();
    assert_eq!(due_nudge(&moved, Some(&told_twice), NOW, TODAY), Some(1), "the status changed");
}

#[test]
fn plan_names_at_most_ten_tasks_per_project_and_skips_projects_reminded_today() {
    let mut tasks: Vec<WaitingTask> = (1..=13).map(|i| task(&format!("t{i}"), "ppm", 30 - i)).collect();
    tasks.push(task("n1", "nx", 5));
    tasks.push(task("o1", "old", 5));
    let today: HashSet<String> = ["/p/old".to_owned()].into();
    let got = plan(&tasks, &HashMap::new(), &today, NOW, TODAY);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].project, "ppm");
    assert_eq!(got[0].items.len(), MAX_PER_WAKE);
    assert_eq!(got[0].more, 3);
    assert_eq!(got[0].items[0].task.id, "t1", "oldest first, as the tasks come");
    assert_eq!(got[1].project, "nx");
}

fn nudge(items: Vec<(WaitingTask, i64)>, more: usize) -> ProjectNudge {
    ProjectNudge {
        project_key: "/p/ppm".into(),
        project: "ppm".into(),
        items: items.into_iter().map(|(task, nudge)| Item { task, nudge }).collect(),
        more,
    }
}

#[test]
fn wake_lines_name_each_task_and_the_three_ways_to_settle_it() {
    let mut a = task("t12", "ppm", 9);
    a.working_session_id = Some("s".into());
    let mut b = task("t3", "ppm", 11);
    b.due_date = Some("2026-12-01".into());
    b.title = "Merge\n  the   branch".into();
    let lines = plan::wake_lines(&nudge(vec![(a, 1), (b, 2)], 4), NOW);
    assert_eq!(lines[0], "- ppm/12 \"Task t12\" — waiting on the user for 9 days");
    assert_eq!(lines[1], "- ppm/3 \"Merge the branch\" — waiting on the user for 11 days, overdue since 2026-12-01, no working chat (second and last reminder)");
    assert_eq!(lines[2], "- …and 4 more like these: call ppm_task_list with person=me");
    let rest = lines[3..].join("\n");
    for needle in ["report_to_assistant and task=<ref>", "waiting_on with ppm_task_update", "close it", "one card rather than one card per task"] {
        assert!(rest.contains(needle), "{needle}");
    }
}

#[test]
fn the_fallback_card_speaks_to_the_user() {
    let (title, body) = plan::card_text(&nudge(vec![(task("t1", "ppm", 4), 1)], 0), "No manager.", NOW);
    assert_eq!(title, "1 task in ppm waits on you with no card");
    assert!(body.starts_with("- ppm/1 \"Task t1\" — waiting on you for 4 days"));
    assert!(body.ends_with("No manager. Each of these is marked as waiting on you. Open the task to answer it, change who it waits on, or close it."));
    let (title, _) = plan::card_text(&nudge(vec![(task("t1", "ppm", 4), 1)], 2), "x", NOW);
    assert_eq!(title, "3 tasks in ppm wait on you with no card");
}

struct Fake {
    /// The tasks, whether quiet hours are on, and whether the reminder is switched on.
    snap: Mutex<Option<(Vec<WaitingTask>, bool, bool)>>,
    told: Mutex<HashMap<String, Told>>,
    today: Mutex<HashSet<String>>,
    answer: Mutex<WakeOutcome>,
    wakes: Mutex<Vec<(String, Vec<String>)>>,
    cards: Mutex<Vec<(String, Option<String>, String)>>,
}

impl Fake {
    fn new(tasks: Vec<WaitingTask>, answer: WakeOutcome) -> Arc<Self> {
        Arc::new(Self {
            snap: Mutex::new(Some((tasks, false, true))),
            told: Mutex::default(),
            today: Mutex::default(),
            answer: Mutex::new(answer),
            wakes: Mutex::default(),
            cards: Mutex::default(),
        })
    }
}

impl Env for Fake {
    fn now(&self) -> i64 {
        NOW
    }
    fn read(&self, _now: i64) -> Option<Snapshot> {
        let (tasks, quiet, enabled) = self.snap.lock().unwrap().clone()?;
        Some(Snapshot {
            tasks,
            told: self.told.lock().unwrap().clone(),
            reminded_today: self.today.lock().unwrap().clone(),
            today: TODAY.into(),
            quiet,
            enabled,
        })
    }
    fn manager_of(&self, _project_key: &str) -> Option<String> {
        Some("mgr".into())
    }
    fn wake(&self, project_key: &str, lines: Vec<String>) -> BoxFut<WakeOutcome> {
        self.wakes.lock().unwrap().push((project_key.into(), lines));
        let answer = self.answer.lock().unwrap().clone();
        Box::pin(async move { answer })
    }
    fn post_card(&self, nudge: &ProjectNudge, manager: Option<String>, title: String, _body: String) {
        self.cards.lock().unwrap().push((nudge.project_key.clone(), manager, title));
    }
    fn record(&self, nudge: &ProjectNudge, now: i64) {
        self.today.lock().unwrap().insert(nudge.project_key.clone());
        for i in &nudge.items {
            self.told.lock().unwrap().insert(i.task.id.clone(), Told { nudges: i.nudge, last_at: now, waiting_key: plan::waiting_key(&i.task) });
        }
    }
}

#[tokio::test]
async fn a_sent_wake_is_recorded_and_not_repeated_the_same_day() {
    let fake = Fake::new(vec![task("t1", "ppm", 5)], WakeOutcome::Sent);
    let runner = Runner::new(fake.clone());
    runner.tick().await;
    runner.tick().await;
    assert_eq!(fake.wakes.lock().unwrap().len(), 1);
    assert_eq!(fake.told.lock().unwrap()["t1"].nudges, 1);
    assert!(fake.cards.lock().unwrap().is_empty());
}

#[tokio::test]
async fn quiet_hours_hold_the_reminder() {
    let fake = Fake::new(vec![task("t1", "ppm", 5)], WakeOutcome::Sent);
    fake.snap.lock().unwrap().as_mut().unwrap().1 = true;
    Runner::new(fake.clone()).tick().await;
    assert!(fake.wakes.lock().unwrap().is_empty());
    assert!(fake.told.lock().unwrap().is_empty());
}

#[tokio::test]
async fn switched_off_it_reminds_nobody() {
    let fake = Fake::new(vec![task("t1", "ppm", 5)], WakeOutcome::NoSession);
    fake.snap.lock().unwrap().as_mut().unwrap().2 = false;
    Runner::new(fake.clone()).tick().await;
    assert!(fake.wakes.lock().unwrap().is_empty());
    assert!(fake.cards.lock().unwrap().is_empty());
    assert!(fake.told.lock().unwrap().is_empty());
}

#[tokio::test]
async fn no_manager_or_no_budget_sends_one_card_instead() {
    for (answer, manager) in [(WakeOutcome::NoSession, None), (WakeOutcome::Budget, Some("mgr".to_owned()))] {
        let fake = Fake::new(vec![task("t1", "ppm", 5), task("t2", "ppm", 6)], answer);
        Runner::new(fake.clone()).tick().await;
        let cards = fake.cards.lock().unwrap().clone();
        assert_eq!(cards, vec![("/p/ppm".to_owned(), manager, "2 tasks in ppm wait on you with no card".to_owned())]);
        assert_eq!(fake.told.lock().unwrap().len(), 2, "told by the card");
    }
}

#[tokio::test]
async fn a_busy_manager_is_asked_again_then_the_card_goes_out() {
    let fake = Fake::new(vec![task("t1", "ppm", 5)], WakeOutcome::Busy);
    let runner = Runner::new(fake.clone());
    for _ in 0..MAX_BUSY_TRIES {
        runner.tick().await;
    }
    assert_eq!(fake.wakes.lock().unwrap().len(), MAX_BUSY_TRIES as usize);
    assert!(fake.cards.lock().unwrap().is_empty());
    runner.tick().await;
    assert_eq!(fake.cards.lock().unwrap().len(), 1);
    assert_eq!(fake.told.lock().unwrap()["t1"].nudges, 1);
}

#[test]
fn record_and_read_back_what_was_told() {
    let db = crate::tasks::waiting_on_me::tests::db();
    crate::tasks::waiting_on_me::tests::task(&db, "t1", "/p/ppm", 1, "w", Some("me"), NOW - 5 * DAY_MS);
    crate::tasks::waiting_on_me::tests::task(&db, "t2", "/p/ppm", 2, "w", Some("me"), NOW - 5 * DAY_MS);
    let t1 = task("t1", "ppm", 5);
    record(&db, &nudge(vec![(t1.clone(), 1)], 0), NOW - DAY_MS).unwrap();
    let (told, today) = read_told(&db, "UTC", TODAY).unwrap();
    assert_eq!(told["t1"], Told { nudges: 1, last_at: NOW - DAY_MS, waiting_key: plan::waiting_key(&t1) });
    assert!(today.is_empty(), "yesterday's reminder");
    record(&db, &nudge(vec![(t1.clone(), 2), (task("t2", "ppm", 5), 1)], 0), NOW + 3_600_000).unwrap();
    let (told, today) = read_told(&db, "UTC", TODAY).unwrap();
    assert_eq!((told["t1"].nudges, told["t2"].nudges), (2, 1));
    assert_eq!(today, ["/p/ppm".to_owned()].into());
}
