//! `child-check-runner.test.ts`: the checker replayed on a fake clock against a scratch database.
use super::*;
use serde_json::json;
use std::io::Write;
use std::sync::atomic::AtomicI64;
use std::sync::Arc;

pub(super) const MIN: i64 = 60_000;
pub(super) const KEY: &str = "/p/demo";
const BENCHMARK: &str = include_str!("testdata/benchmark-memory-wait.jsonl");

fn at(iso: &str) -> i64 {
    iso.parse::<jiff::Timestamp>().unwrap().as_millisecond()
}
pub(super) fn handoff() -> i64 {
    at("2026-11-15T19:36:00Z")
}
fn last_progress() -> i64 {
    at("2026-11-15T19:37:11Z")
}

pub(super) struct St {
    pub(super) live: Option<Live>,
    pub(super) exists: bool,
    pub(super) wakes: Vec<(i64, String, Vec<String>)>,
    pub(super) wake_answer: WakeAnswer,
    pub(super) cards: Vec<(String, String, Option<String>, Vec<Value>)>,
    pub(super) emitted: Vec<Vec<String>>,
    pub(super) subagents: Option<i64>,
    pub(super) looks: usize,
    pub(super) no_looking: bool,
    /// Whose each chat is, for the chat alerts; a chat not named is unknown.
    pub(super) targets: HashMap<String, ChatTarget>,
    pub(super) waits: Vec<MemoryWait>,
    pub(super) news: Vec<MemoryWaitNews>,
    pub(super) woken: bool,
    /// What the provider renamed a chat to.
    pub(super) renamed: HashMap<String, String>,
}

#[derive(Clone)]
pub(super) struct Fake {
    pub(super) db: Arc<Mutex<Connection>>,
    clock: Arc<AtomicI64>,
    st: Arc<Mutex<St>>,
    pub(super) file: Arc<PathBuf>,
    _dir: Arc<tempfile::TempDir>,
}

pub(super) fn running() -> Option<Live> {
    Some(Live { running: true, card: false, provider_id: Some("claude".into()), turn_id: None })
}

impl Fake {
    pub(super) fn new() -> Self {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../schema.sql")).unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL); CREATE TABLE projects(name TEXT,path TEXT,sort_order INTEGER DEFAULT 0);").unwrap();
        db.execute("INSERT INTO projects(name,path) VALUES('demo',?1)", [KEY]).unwrap();
        db.execute("INSERT INTO task_projects(project_key,project_path,enabled) VALUES(?1,?1,1)", [KEY]).unwrap();
        db.execute("INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,'mgr-1','claude','user',1)", [KEY]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("child.jsonl");
        std::fs::write(&file, "").unwrap();
        Fake {
            db: Arc::new(Mutex::new(db)),
            clock: Arc::new(AtomicI64::new(handoff())),
            st: Arc::new(Mutex::new(St {
                live: running(),
                exists: true,
                wakes: vec![],
                wake_answer: WakeAnswer::Sent,
                cards: vec![],
                emitted: vec![],
                subagents: None,
                looks: 0,
                no_looking: false,
                targets: HashMap::new(),
                waits: vec![],
                news: vec![],
                woken: false,
                renamed: HashMap::new(),
            })),
            file: Arc::new(file),
            _dir: Arc::new(dir),
        }
    }
    pub(super) fn set_clock(&self, t: i64) {
        self.clock.store(t, Ordering::SeqCst);
    }
    pub(super) fn advance(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }
    pub(super) fn now_(&self) -> i64 {
        self.clock.load(Ordering::SeqCst)
    }
    pub(super) fn sql(&self, q: &str, p: impl rusqlite::Params) {
        self.db.lock().unwrap().execute(q, p).unwrap();
    }
    /// A task handed off to `child` at the hand-off time.
    pub(super) fn handed_off(&self, child: &str, title: &str) -> String {
        let db = self.db.lock().unwrap();
        let n: i64 = db.query_row("SELECT coalesce(max(number),0)+1 FROM tasks", [], |r| r.get(0)).unwrap();
        let id = format!("0f1e2d3c-4b5a-4968-8776-6554433221{n:02}");
        db.execute(
            "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at,working_session_id,handed_off_at)
             VALUES(?1,?2,?3,?4,'s','later','should',0,0,?5,?6)",
            params![id, KEY, n, title, child, handoff()],
        )
        .unwrap();
        id
    }
    pub(super) fn row(&self, task: &str) -> Option<Value> {
        self.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT session_id,state,CAST(last_progress_at AS INTEGER),alerts,transcript_offset,typeof(last_progress_at) FROM task_child_checks WHERE task_id=?",
                [task],
                |r| {
                    Ok(json!({"session_id":r.get::<_,String>(0)?,"state":r.get::<_,String>(1)?,"last_progress_at":r.get::<_,Option<i64>>(2)?,
                        "alerts":r.get::<_,i64>(3)?,"transcript_offset":r.get::<_,Option<i64>>(4)?,"type":r.get::<_,String>(5)?}))
                },
            )
            .optional()
            .unwrap()
    }
    pub(super) fn append(&self, line: &str) {
        let mut f = std::fs::OpenOptions::new().append(true).open(&*self.file).unwrap();
        writeln!(f, "{line}").unwrap();
    }
    pub(super) fn st(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap()
    }
}

impl Env for Fake {
    fn now(&self) -> i64 {
        self.now_()
    }
    fn db<T: Send + 'static>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static) -> Fut<Result<T, String>> {
        let out = f(&mut self.db.lock().unwrap()).map_err(|e| e.to_string());
        Box::pin(std::future::ready(out))
    }
    fn live(&self, _id: &str) -> Option<Live> {
        let mut st = self.st();
        assert!(!st.no_looking, "looked at a chat");
        st.looks += 1;
        st.live.clone()
    }
    fn session(&self, _id: &str) -> Fut<Option<SessionFacts>> {
        let exists = self.st().exists;
        Box::pin(std::future::ready(exists.then(|| SessionFacts { provider_id: "claude".into(), title: Some("Child chat".into()), project_path: KEY.into() })))
    }
    fn locate(&self, _id: &str, _f: &SessionFacts, _retry: i64) -> Fut<Option<Location>> {
        Box::pin(std::future::ready(Some(Location { path: (*self.file).clone(), subagents_dir: Some(self._dir.path().join("subagents")) })))
    }
    fn subagent_activity(&self, _dir: PathBuf) -> Fut<Option<i64>> {
        Box::pin(std::future::ready(self.st().subagents))
    }
    fn wake(&self, key: &str, lines: Vec<String>) -> Fut<WakeAnswer> {
        let mut st = self.st();
        st.wakes.push((self.now_(), key.to_owned(), lines));
        Box::pin(std::future::ready(st.wake_answer.clone()))
    }
    fn post_card(&self, _k: &str, _n: &str, manager: Option<String>, title: String, body: String, tasks: Vec<Value>) -> Fut<()> {
        self.st().cards.push((title, body, manager, tasks));
        Box::pin(std::future::ready(()))
    }
    fn emit(&self, keys: Vec<String>) {
        self.st().emitted.push(keys);
    }
    fn resolve(&self, id: &str) -> String {
        self.st().renamed.get(id).cloned().unwrap_or_else(|| id.to_owned())
    }
    fn chat_target(&self, id: &str) -> Fut<Option<ChatTarget>> {
        Box::pin(std::future::ready(self.st().targets.get(id).cloned()))
    }
    fn memory_waits(&self) -> Vec<MemoryWait> {
        self.st().waits.clone()
    }
    fn recently_woken(&self, _id: &str) -> bool {
        self.st().woken
    }
    fn free_mb(&self) -> Option<i64> {
        Some(7 * 1024 + 512)
    }
    fn tell_assistant(&self, news: Vec<MemoryWaitNews>) {
        self.st().news.extend(news);
    }
}

pub(super) fn tick(r: &Runner<Fake>) {
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(r.tick());
}

#[test]
fn the_benchmark_wait_loop_is_reported_stalled_exactly_at_last_progress_plus_30_and_90_min_never_again() {
    let f = Fake::new();
    let records: Vec<&str> = BENCHMARK.trim().split('\n').collect();
    let mut next = 0;
    let task = f.handed_off("child-1", "Run the benchmark");
    let runner = Runner::new(f.clone());
    let mut clock = handoff();
    while clock <= handoff() + 4 * 60 * MIN {
        f.set_clock(clock);
        while next < records.len() && at(serde_json::from_str::<Value>(records[next]).unwrap()["timestamp"].as_str().unwrap()) <= clock {
            f.append(records[next]);
            next += 1;
        }
        tick(&runner);
        clock += MIN;
    }
    let st = f.st();
    assert_eq!(st.wakes.len(), 2);
    assert!(st.wakes[0].0 >= last_progress() + 30 * MIN && st.wakes[0].0 < last_progress() + 31 * MIN);
    assert!(st.wakes[1].0 >= last_progress() + 90 * MIN && st.wakes[1].0 < last_progress() + 91 * MIN);
    let first = &st.wakes[0].2;
    assert!(first[0].contains("demo/1 \"Run the benchmark\""), "{}", first[0]);
    assert!(first[0].contains("stalled, no new output for 30 min") || first[0].contains("stalled, no new output for 31 min"), "{}", first[0]);
    // The child's own tool call is quoted; the tool's output (text it read) never is.
    let quoted: Vec<&String> = first.iter().filter(|l| l.contains("quoted output")).collect();
    assert!(quoted.iter().any(|l| l.contains("Bash tail -n 1")));
    assert!(!quoted.iter().any(|l| l.contains("committed; waiting")));
    drop(st);
    let row = f.row(&task).unwrap();
    assert_eq!(row["state"], "stalled");
    assert_eq!(row["last_progress_at"], last_progress());
    assert_eq!(row["alerts"], 2);
    assert_eq!(row["transcript_offset"], std::fs::metadata(&*f.file).unwrap().len());
}

#[test]
fn a_child_showing_a_card_is_waiting_card_and_wakes_nobody() {
    let f = Fake::new();
    let task = f.handed_off("child-1", "Run the benchmark");
    f.st().live = Some(Live { running: true, card: true, provider_id: None, turn_id: None });
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 31 * MIN);
    tick(&runner);
    assert_eq!(f.row(&task).unwrap()["state"], "waiting_card");
    assert!(f.st().wakes.is_empty());
    assert_eq!(f.st().emitted, vec![vec![KEY.to_owned()]]);
}

#[test]
fn an_idle_child_with_no_result_wakes_the_manager_once_with_a_finished_no_report_line() {
    let f = Fake::new();
    let task = f.handed_off("child-1", "Run the benchmark");
    let ts = jiff::Timestamp::from_millisecond(handoff() + MIN).unwrap();
    f.append(&json!({"type":"assistant","timestamp":ts.to_string(),"message":{"content":[{"type":"text","text":"All done."}]}}).to_string());
    std::fs::File::options().write(true).open(&*f.file).unwrap().set_modified(std::time::SystemTime::from(ts)).unwrap();
    f.st().live = None;
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 30 * MIN);
    tick(&runner);
    assert_eq!(f.row(&task).unwrap()["state"], "finished_no_report");
    assert_eq!(f.st().wakes.len(), 1);
    assert!(f.st().wakes[0].2[0].contains("finished without a result (went idle)"));
    f.advance(10 * MIN);
    tick(&runner);
    f.advance(30 * MIN);
    tick(&runner);
    assert_eq!(f.st().wakes.len(), 1);
}

#[test]
fn stops_checking_once_the_task_has_a_result_and_its_row_is_gone() {
    let f = Fake::new();
    let task = f.handed_off("child-1", "Run the benchmark");
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 30 * MIN);
    tick(&runner);
    assert!(f.row(&task).is_some());
    f.sql("UPDATE tasks SET result_text='Benchmark done: 4 runs' WHERE id=?", [&task]);
    f.advance(30 * MIN);
    tick(&runner);
    assert!(f.row(&task).is_none());
}

#[test]
fn a_deleted_child_is_reported_as_no_longer_existing() {
    let f = Fake::new();
    f.handed_off("child-1", "Run the benchmark");
    f.st().exists = false;
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 30 * MIN);
    tick(&runner);
    assert!(f.st().wakes[0].2[0].contains("session no longer exists"));
}

#[test]
fn posts_one_card_instead_when_the_wake_budget_is_spent_naming_every_task() {
    let f = Fake::new();
    f.handed_off("child-1", "First");
    f.handed_off("child-2", "Second");
    f.st().wake_answer = WakeAnswer::Budget;
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 31 * MIN);
    tick(&runner);
    let st = f.st();
    assert_eq!(st.wakes.len(), 1);
    assert_eq!(st.wakes[0].2.iter().filter(|l| l.starts_with("- demo/")).count(), 2);
    assert_eq!(st.cards.len(), 1);
    let (title, body, manager, tasks) = &st.cards[0];
    assert_eq!(title, "2 handed-off tasks need a look");
    assert!(body.contains("\"First\"") && body.contains("\"Second\""));
    assert_eq!(manager.as_deref(), Some("mgr-1"));
    // Each task travels with its chat, so the card can offer "Open chat" per task.
    let pairs: Vec<(&str, &str)> = tasks.iter().map(|t| (t["sessionId"].as_str().unwrap(), t["ref"].as_str().unwrap())).collect();
    assert_eq!(pairs, [("child-1", "demo/1"), ("child-2", "demo/2")]);
    assert!(tasks.iter().all(|t| t["taskId"].as_str().unwrap().len() == 36));
}

#[test]
fn a_project_with_no_manager_chat_gets_a_card_naming_no_manager() {
    let f = Fake::new();
    f.handed_off("child-1", "First");
    f.st().wake_answer = WakeAnswer::NoSession;
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 31 * MIN);
    tick(&runner);
    let st = f.st();
    assert_eq!(st.cards[0].2, None);
    assert!(st.cards[0].1.ends_with("\n\nThis project has no manager chat to look into it."));
}

#[test]
fn the_card_with_no_manager_chat_still_names_the_chat_to_open_and_is_posted_once() {
    // ppm/148: such a card has no manager session to answer to, so the web draws Dismiss and the row "Open chat" on the
    // task's own chat instead of an answer box. That row reads `tasks[].sessionId`/`ref` from the card, and the card must
    // not be posted again at the next ticks (a dismissed card would come back).
    let f = Fake::new();
    f.handed_off("child-1", "First");
    f.st().wake_answer = WakeAnswer::NoSession;
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 31 * MIN);
    tick(&runner);
    f.set_clock(handoff() + 32 * MIN);
    tick(&runner);
    let st = f.st();
    assert_eq!(st.cards.len(), 1);
    let (title, _, manager, tasks) = &st.cards[0];
    assert_eq!(title, "1 handed-off task needs a look");
    assert_eq!(*manager, None);
    let pairs: Vec<(&str, &str)> = tasks.iter().map(|t| (t["sessionId"].as_str().unwrap(), t["ref"].as_str().unwrap())).collect();
    assert_eq!(pairs, [("child-1", "demo/1")]);
}

#[test]
fn asks_a_busy_manager_again_at_the_next_tick_and_counts_one_alert() {
    let f = Fake::new();
    let task = f.handed_off("child-1", "Run the benchmark");
    f.st().wake_answer = WakeAnswer::Again;
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 31 * MIN);
    tick(&runner);
    assert_eq!(f.row(&task).unwrap()["alerts"], 0);
    f.st().wake_answer = WakeAnswer::Sent;
    f.advance(MIN);
    tick(&runner);
    assert_eq!(f.st().wakes.len(), 2);
    assert_eq!(f.row(&task).unwrap()["alerts"], 1);
    assert!(f.st().cards.is_empty());
}

#[test]
fn forgets_a_pending_retry_once_the_child_makes_progress_again() {
    let f = Fake::new();
    let task = f.handed_off("child-1", "Run the benchmark");
    f.st().wake_answer = WakeAnswer::Again;
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 31 * MIN);
    tick(&runner);
    assert_eq!(f.st().looks, 1);
    let ts = jiff::Timestamp::from_millisecond(f.now_() + 30_000).unwrap();
    f.append(&json!({"type":"assistant","timestamp":ts.to_string(),"message":{"content":[{"type":"text","text":"Step 2 of 5"}]}}).to_string());
    f.advance(MIN);
    tick(&runner);
    assert_eq!(f.st().looks, 2);
    assert_eq!(f.row(&task).unwrap()["state"], "running");
    f.advance(MIN);
    tick(&runner);
    // Not looked at again until a decision falls due: the retry is gone.
    assert_eq!(f.st().looks, 2);
    assert_eq!(f.st().wakes.len(), 1);
}

#[test]
fn posts_the_card_instead_after_the_manager_stayed_busy_for_15_ticks() {
    let f = Fake::new();
    let task = f.handed_off("child-1", "Run the benchmark");
    f.st().wake_answer = WakeAnswer::Again;
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 31 * MIN);
    for _ in 0..=MAX_BUSY_TRIES {
        tick(&runner);
        f.advance(MIN);
    }
    assert_eq!(f.st().wakes.len(), MAX_BUSY_TRIES as usize);
    assert_eq!(f.st().cards.len(), 1);
    assert!(f.st().cards[0].1.contains("busy for 15 minutes"));
    assert_eq!(f.row(&task).unwrap()["alerts"], 1);
}

#[test]
fn a_subagent_still_writing_keeps_a_quiet_child_from_reading_as_stalled() {
    let f = Fake::new();
    let task = f.handed_off("child-1", "Run the benchmark");
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 31 * MIN);
    f.st().subagents = Some(f.now_() - MIN);
    tick(&runner);
    assert_eq!(f.row(&task).unwrap()["state"], "running");
    assert!(f.st().wakes.is_empty());
}

#[test]
fn starts_the_count_over_when_the_task_is_handed_to_another_chat() {
    let f = Fake::new();
    let task = f.handed_off("child-1", "Run the benchmark");
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 31 * MIN);
    tick(&runner);
    assert_eq!(f.row(&task).unwrap()["alerts"], 1);
    f.sql("UPDATE tasks SET working_session_id='child-2', handed_off_at=?1 WHERE id=?2", params![f.now_(), task]);
    f.advance(31 * MIN);
    tick(&runner);
    let row = f.row(&task).unwrap();
    assert_eq!(row["session_id"], "child-2");
    assert_eq!(row["alerts"], 1);
}

#[test]
fn does_nothing_when_no_task_is_handed_off() {
    let f = Fake::new();
    f.sql(
        "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at) VALUES('t-own',?1,1,'Manager''s own','s','later','should',0,0)",
        [KEY],
    );
    // Handed to the manager chat itself: not handed off.
    f.sql(
        "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at,working_session_id,handed_off_at) VALUES('t-mgr',?1,2,'Mine','s','later','should',0,0,'mgr-1',1)",
        [KEY],
    );
    f.st().no_looking = true;
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 300 * MIN);
    tick(&runner);
    assert!(f.row("t-own").is_none() && f.row("t-mgr").is_none());
    assert!(f.st().wakes.is_empty());
}

#[test]
fn a_snoozed_task_is_not_checked_until_its_snooze_runs_out() {
    let f = Fake::new();
    let task = f.handed_off("child-1", "Run the benchmark");
    f.sql("UPDATE tasks SET snoozed_until='2999-01-01' WHERE id=?", [&task]);
    f.st().no_looking = true;
    let runner = Runner::new(f.clone());
    f.set_clock(handoff() + 31 * MIN);
    tick(&runner);
    assert!(f.row(&task).is_none());
    f.sql("UPDATE tasks SET snoozed_until='2000-01-01' WHERE id=?", [&task]);
    f.st().no_looking = false;
    tick(&runner);
    assert!(f.row(&task).is_some());
}

/// A database the reference wrote: its integer columns may hold a REAL (a subagent file's mtime carries a fraction),
/// and its recent forms keep that fraction too. The row reads back, keeps its alert memory and is written on.
#[test]
fn a_row_the_reference_wrote_with_fractional_times_reads_back_and_is_carried_on() {
    let f = Fake::new();
    let task = f.handed_off("child-1", "Run the benchmark");
    let progress = handoff() as f64 + 5.0 * MIN as f64 + 0.4567;
    f.sql(
        "INSERT INTO task_child_checks (task_id, session_id, state, checked_at, last_progress_at, transcript_offset, recent_forms_json, alerts, last_alert_at, last_alert_state)
         VALUES (?1, 'child-1', 'stalled', ?2, ?3, 0, ?4, 1, ?2, 'stalled')",
        params![task, handoff() + 40 * MIN, progress, format!("[[\"memory # committed; waiting\",{progress}]]")],
    );
    assert_eq!(f.row(&task).unwrap()["type"], "real");
    let runner = Runner::new(f.clone());
    // The repeat alert falls due three intervals after the last progress, not before.
    f.set_clock(handoff() + 94 * MIN);
    tick(&runner);
    assert!(f.st().wakes.is_empty());
    f.set_clock(handoff() + 95 * MIN);
    tick(&runner);
    assert_eq!(f.st().wakes.len(), 1);
    let row = f.row(&task).unwrap();
    assert_eq!(row["last_progress_at"], handoff() + 5 * MIN);
    assert_eq!(row["alerts"], 2);
    assert_eq!(row["state"], "stalled");
}
