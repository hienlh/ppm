//! The job's rules, run against a scratch home with made-up chats and a model that answers from a script.

use super::*;
use crate::assistant::telegram::ports::BoxFut;
use crate::learn::one_shot::OneShotResult;
use rusqlite::{params, Connection};
use std::sync::Mutex;

const DAY: i64 = 86_400_000;
const SAID: &str = "Always deploy the web app on Friday mornings from now on.";

type Answer = Result<String, OneShotError>;

#[derive(Default)]
struct Model {
    answers: Mutex<std::collections::VecDeque<Answer>>,
    prompts: Mutex<Vec<String>>,
    /// Answers as a CLI that gives no price does.
    no_price: std::sync::atomic::AtomicBool,
}

impl Provider for Model {
    fn id(&self) -> &str {
        "claude"
    }
    fn has_one_shot(&self) -> bool {
        true
    }
    fn complete_once(&self, input: OneShotInput) -> BoxFut<Result<OneShotResult, OneShotError>> {
        self.prompts.lock().unwrap().push(input.prompt);
        let next = self.answers.lock().unwrap().pop_front().unwrap_or_else(|| Ok(r#"{"entries":[]}"#.into()));
        let cost = if self.no_price.load(std::sync::atomic::Ordering::Relaxed) { 0.0 } else { 0.01 };
        Box::pin(async move { next.map(|text| OneShotResult { text, input_tokens: 1000, output_tokens: 100, cost_usd: Some(cost) }) })
    }
    fn list_models(&self) -> BoxFut<Result<Vec<crate::learn::one_shot::ModelOption>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// Finds a "secret" in any text holding `marker`.
struct Scan {
    missing: bool,
    marker: &'static str,
}

impl clean::Scanner for Scan {
    fn available(&self) -> BoxFut<Result<(), String>> {
        let missing = self.missing;
        Box::pin(async move { if missing { Err("gitleaks is not installed.".into()) } else { Ok(()) } })
    }
    fn has_secret(&self, text: String) -> BoxFut<Result<bool, String>> {
        let found = text.contains(self.marker);
        Box::pin(async move { Ok(found) })
    }
}

struct Held(bool);

impl save::Checker for Held {
    fn duplicate(&self, _: String, _: review::Entry) -> BoxFut<Result<bool, String>> {
        let held = self.0;
        Box::pin(async move { Ok(held) })
    }
}

struct Home {
    dir: tempfile::TempDir,
    s: Server,
    model: Arc<Model>,
    project: String,
    seq: std::cell::Cell<i64>,
}

impl Home {
    fn new() -> Home {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let project = dir.path().join("demo").to_string_lossy().into_owned();
        std::fs::create_dir_all(&project).unwrap();
        let home = Home { dir, s, model: Arc::default(), project, seq: 0.into() };
        home.db().execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&home.project]).unwrap();
        home.trace()
            .execute_batch(
                "CREATE TABLE session_events (trace_id TEXT NOT NULL, seq INTEGER NOT NULL, turn_id TEXT, ts INTEGER NOT NULL, source TEXT NOT NULL,
                   origin TEXT NOT NULL, provider_id TEXT, ref_id TEXT, type TEXT NOT NULL, payload_json TEXT NOT NULL, PRIMARY KEY (trace_id, seq));
                 CREATE TABLE trace_aliases (alias_id TEXT PRIMARY KEY, trace_id TEXT NOT NULL, ts INTEGER NOT NULL);",
            )
            .unwrap();
        home.configure(|c| {
            c.enabled = true;
            c.included_projects = vec!["demo".into()];
            c.enabled_at = 1000;
            c.project_since.insert("demo".into(), 1000);
        });
        home
    }
    fn db(&self) -> Connection {
        Connection::open(self.dir.path().join("ppm-rs.db")).unwrap()
    }
    fn trace(&self) -> Connection {
        Connection::open(self.dir.path().join("session-trace.db")).unwrap()
    }
    fn configure(&self, change: impl FnOnce(&mut Config)) {
        let db = self.db();
        let mut c = config(&db);
        change(&mut c);
        crate::basic::settings_store::put(&db, SETTINGS_KEY, &serde_json::to_value(&c).unwrap()).unwrap();
    }
    fn chat(&self, id: &str) {
        self.db().execute("INSERT OR IGNORE INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','t',0)", [id]).unwrap();
    }
    fn event(&self, chat: &str, turn: &str, origin: &str, kind: &str, payload: Value, ts: i64) {
        self.seq.set(self.seq.get() + 1);
        self.trace()
            .execute(
                "INSERT INTO session_events VALUES(?1,?2,?3,?4,'agent',?5,'claude',NULL,?6,?7)",
                params![chat, self.seq.get(), turn, ts, origin, kind, payload.to_string()],
            )
            .unwrap();
    }
    /// A finished turn opened by one message.
    fn turn(&self, chat: &str, turn: &str, origin: &str, text: &str, ts: i64) {
        self.chat(chat);
        self.event(chat, turn, origin, "user_message", json!({"text": text}), ts);
        self.event(chat, turn, "session", "done", json!({}), ts + 1);
    }
    fn answer(&self, answer: Answer) {
        self.model.answers.lock().unwrap().push_back(answer);
    }
    fn deps(&self, now: i64, day: &str) -> Deps {
        Deps {
            provider: self.model.clone(),
            scanner: Arc::new(Scan { missing: false, marker: "hunter2-marker" }),
            checker: Arc::new(Held(false)),
            now,
            day: day.into(),
        }
    }
    async fn go(&self, now: i64) -> Report {
        run(&self.s, &self.deps(now, "d1")).await.unwrap()
    }
    fn calls(&self) -> usize {
        self.model.prompts.lock().unwrap().len()
    }
    fn state(&self) -> state::State {
        state::open(self.dir.path()).unwrap()
    }
    fn proposals(&self) -> Vec<state::Proposal> {
        self.state().proposals(None, 100).unwrap()
    }
    fn done(&self, turn: &str) -> Option<String> {
        self.state().db().query_row("SELECT outcome FROM done WHERE turn=?1", [turn], |r| r.get(0)).ok()
    }
}

fn entry(name: &str, quote: Option<&str>) -> Answer {
    Ok(json!({"entries": [{"name": name, "description": "When the web app is deployed", "type": "project", "body": "The web app is deployed on Friday mornings.", "quote": quote}]}).to_string())
}

#[tokio::test]
async fn with_no_project_chosen_or_no_scanner_nothing_is_read_or_sent() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    h.configure(|c| c.included_projects.clear());
    assert!(h.go(3000).await.stopped.is_some());
    h.configure(|c| c.included_projects = vec!["demo".into()]);
    let mut deps = h.deps(3000, "d1");
    deps.scanner = Arc::new(Scan { missing: true, marker: "x" });
    assert_eq!(run(&h.s, &deps).await.unwrap().stopped.as_deref(), Some("gitleaks is not installed."));
    assert_eq!(h.calls(), 0);
    assert_eq!(h.done("t1"), None);
}

#[tokio::test]
async fn the_first_week_only_proposes_and_later_only_the_persons_own_words_are_saved() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    h.answer(entry("Deploy day", Some(SAID)));
    let first = h.go(3000).await;
    assert_eq!((first.proposed, first.saved), (1, 0));
    assert_eq!(h.proposals()[0].status, "proposed");
    assert_eq!(h.proposals()[0].quote.as_deref(), Some(SAID));

    h.turn("chat-0001", "t2", "ws", "Never merge on a Friday afternoon, please remember that.", 8 * DAY);
    h.turn("chat-0001", "t3", "ws", "Show me the deploy log", 8 * DAY + 10);
    h.answer(entry("No Friday merge", Some("Never merge on a Friday afternoon, please remember that.")));
    h.answer(entry("Deploy log", None));
    let later = h.go(8 * DAY + 100).await;
    assert_eq!((later.proposed, later.saved), (2, 1));
    let all = h.proposals();
    let saved = all.iter().find(|p| p.status == "saved").unwrap();
    let file = std::fs::read_to_string(
        crate::memory::store::dir(&h.dir.path().join("memory"), "project", Some(&h.project)).unwrap().join(format!("{}.md", saved.memory_id.as_ref().unwrap())),
    )
    .unwrap();
    assert!(file.contains("Confirmed by the user: \"Never merge on a Friday"), "{file}");
    assert!(file.contains("chat: chat-0001"), "{file}");
}

#[tokio::test]
async fn words_the_person_did_not_type_confirm_nothing() {
    let h = Home::new();
    let pasted = format!("Read this log for me please <pasted_content id=\"1\">\n{SAID}\n</pasted_content id=\"1\">");
    h.turn("chat-0001", "t1", "ws", &pasted, 2000);
    h.answer(entry("Deploy day", Some(SAID)));
    h.go(8 * DAY).await;
    assert_eq!(h.proposals()[0].quote, None);
    assert_eq!(h.proposals()[0].status, "proposed");
}

#[tokio::test]
async fn a_turn_nobody_typed_costs_nothing_unless_it_committed() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "session", SAID, 2000);
    let from_chat = "<ppm-from-session-v1 id=\"x\" title=\"t\">\nx\n</ppm-from-session-v1>\n";
    let wrapped = crate::ai_messages::block::START.to_owned() + from_chat + crate::ai_messages::block::END;
    h.turn("chat-0001", "t2", "ws", &wrapped, 2010);
    h.go(3000).await;
    assert_eq!(h.calls(), 0);
    assert_eq!((h.done("t1").as_deref(), h.done("t2").as_deref()), (Some("machine"), Some("machine")));

    h.chat("chat-0001");
    h.event("chat-0001", "t3", "session", "user_message", json!({"text": "go on"}), 2100);
    h.event("chat-0001", "t3", "session", "tool_use", json!({"tool": "Bash", "input": {"command": "git commit -m x"}, "toolUseId": "u1"}), 2101);
    h.event("chat-0001", "t3", "session", "tool_result", json!({"toolUseId": "u1", "isError": false}), 2102);
    h.event("chat-0001", "t3", "session", "done", json!({}), 2103);
    h.go(3000).await;
    assert_eq!(h.calls(), 1);
}

#[tokio::test]
async fn excluded_chats_their_children_and_private_tools_are_never_sent() {
    let h = Home::new();
    h.turn("68f5c150-aaaa", "t1", "ws", SAID, 2000);
    h.turn("child-0001", "t2", "ws", SAID, 2010);
    h.db().execute("INSERT INTO chat_spawns(child,parent) VALUES('child-0001','68f5c150-aaaa')", []).unwrap();
    for (turn, tool, input) in
        [("t3", "mcp__ppm-sessions__vault_read", json!({})), ("t4", "mcp__slack-x__conversations_history", json!({})), ("t5", "Bash", json!({"command": "curl https://slack.com/api"}))]
    {
        h.chat("chat-0001");
        h.event("chat-0001", turn, "ws", "user_message", json!({"text": SAID}), 2100);
        h.event("chat-0001", turn, "session", "tool_use", json!({"tool": tool, "input": input, "toolUseId": turn}), 2101);
        h.event("chat-0001", turn, "session", "done", json!({}), 2102);
    }
    h.go(3000).await;
    assert_eq!(h.calls(), 0);
    assert_eq!(h.done("t1").as_deref(), Some("excluded"));
    assert_eq!(h.done("t2").as_deref(), Some("excluded"));
    assert_eq!((h.done("t3").as_deref(), h.done("t4").as_deref(), h.done("t5").as_deref()), (Some("private"), Some("private"), Some("private")));
}

#[tokio::test]
async fn only_finished_turns_from_after_the_project_was_chosen_are_read() {
    let h = Home::new();
    h.turn("chat-0001", "old", "ws", SAID, 500);
    h.chat("chat-0001");
    h.event("chat-0001", "open", "ws", "user_message", json!({"text": SAID}), 2000);
    h.go(3000).await;
    assert_eq!(h.calls(), 0);

    let on = changed(&Config::default(), true, vec!["a".into()], vec![], 10);
    let more = changed(&on, true, vec!["a".into(), "b".into()], vec![], 50);
    assert_eq!((more.enabled_at, more.project_since["a"], more.project_since["b"]), (10, 10, 50));
    let again = changed(&changed(&more, false, more.included_projects.clone(), vec![], 60), true, vec!["a".into()], vec![], 90);
    assert_eq!((again.enabled_at, again.project_since["a"]), (90, 90));
}

#[tokio::test]
async fn a_turn_the_scan_flags_is_dropped_and_blocks_are_cut_before_the_model_sees_them() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", "The password is hunter2-marker, keep it in mind for later.", 2000);
    let block = format!("Here it is -----BEGIN AGE ENCRYPTED FILE-----\nabc\n-----END AGE ENCRYPTED FILE----- and {} too.", "Q".repeat(200));
    h.turn("chat-0001", "t2", "ws", &block, 2010);
    let report = h.go(3000).await;
    assert_eq!((report.dropped, report.calls), (1, 1));
    assert_eq!(h.done("t1").as_deref(), Some("dropped"));
    let sent = h.model.prompts.lock().unwrap()[0].clone();
    assert!(!sent.contains("hunter2") && !sent.contains("AGE ENCRYPTED") && !sent.contains("QQQQQQQQQQ"), "{sent}");
}

#[tokio::test]
async fn the_card_says_how_many_turns_are_still_unread() {
    let h = Home::new();
    for i in 0..6 {
        h.turn("chat-0001", &format!("t{i}"), "ws", SAID, 2000 + i * 10);
    }
    // Three entries a turn, so the fourth turn fills the day and two are left.
    for i in 0..4 {
        let entries: Vec<Value> = (0..3)
            .map(|j| json!({"name": format!("Fact {i}{j}"), "description": "d", "type": "project", "body": format!("Fact number {i}{j}.")}))
            .collect();
        h.answer(Ok(json!({"entries": entries}).to_string()));
    }
    assert!(h.go(3000).await.stopped.is_some());
    let body: String = h.db().query_row("SELECT body FROM assistant_cards", [], |r| r.get(0)).unwrap();
    assert!(body.contains("\nFinished turns not read yet: 2."), "{body}");
}

#[tokio::test]
async fn a_call_that_would_pass_the_days_cap_is_not_made() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    h.state().spend("d1", USD_PER_DAY - 0.000_001).unwrap();
    assert!(h.go(3000).await.stopped.is_some());
    assert_eq!(h.calls(), 0);
    assert_eq!(h.done("t1"), None);
}

#[tokio::test]
async fn no_model_means_stop_and_an_unusable_answer_does_not_hold_up_the_next_turn() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    h.turn("chat-0001", "t2", "ws", SAID, 2010);
    h.answer(Err(OneShotError::new("RATE_LIMITED", "later")));
    assert!(h.go(3000).await.stopped.is_some());
    assert_eq!((h.calls(), h.done("t1")), (1, None));
    assert_eq!(h.state().spent_on("d1").unwrap(), 0.0);

    for (day, calls) in [("d1", 3), ("d2", 4), ("d3", 5)] {
        h.answer(Ok("no json here".into()));
        run(&h.s, &h.deps(3000, day)).await.unwrap();
        assert_eq!(h.calls(), calls, "{day}");
    }
    assert_eq!(h.done("t2").as_deref(), Some("read"));
    assert_eq!(h.done("t1").as_deref(), Some("skipped"));
}

struct Broken;

impl clean::Scanner for Broken {
    fn available(&self) -> BoxFut<Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn has_secret(&self, _: String) -> BoxFut<Result<bool, String>> {
        Box::pin(async { Err("gitleaks crashed".to_owned()) })
    }
}

#[tokio::test]
async fn a_turn_the_scan_cannot_check_is_not_sent() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    let mut deps = h.deps(3000, "d1");
    deps.scanner = Arc::new(Broken);
    let report = run(&h.s, &deps).await.unwrap();
    assert_eq!((report.dropped, h.calls()), (1, 0));
    assert_eq!(h.done("t1").as_deref(), Some("dropped"));
}

#[tokio::test]
async fn evidence_ppm_found_labels_a_proposal_but_never_saves_it() {
    let h = Home::new();
    std::fs::write(std::path::Path::new(&h.project).join("a.txt"), "x").unwrap();
    h.turn("chat-0001", "t1", "ws", SAID, 8 * DAY);
    h.answer(Ok(json!({"entries": [{"name": "Deploy day", "description": "When the web app is deployed", "type": "project", "body": "The web app is deployed on Friday mornings.", "evidence": "file:a.txt"}]}).to_string()));
    let report = h.go(8 * DAY + 100).await;
    assert_eq!((report.proposed, report.saved), (1, 0));
    assert_eq!(h.proposals()[0].evidence.as_deref(), Some("file:a.txt"));
}

#[tokio::test]
async fn the_assistants_chats_are_never_read() {
    let h = Home::new();
    let assistant = crate::assistant::ASSISTANT_PROJECT;
    h.db().execute("INSERT OR IGNORE INTO projects(name,path,sort_order) VALUES(?1,?2,9)", params![assistant, format!("{}-assistant", h.project)]).unwrap();
    h.db().execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('asst-0001',?1,'t',0)", [assistant]).unwrap();
    h.event("asst-0001", "t1", "ws", "user_message", json!({"text": SAID}), 2000);
    h.event("asst-0001", "t1", "session", "done", json!({}), 2001);
    h.configure(|c| {
        c.included_projects.push(assistant.into());
        c.project_since.insert(assistant.into(), 1000);
    });
    h.go(3000).await;
    assert_eq!(h.calls(), 0);
}

#[tokio::test]
async fn what_memory_already_holds_is_not_proposed() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    h.answer(entry("Deploy day", Some(SAID)));
    let mut deps = h.deps(8 * DAY, "d1");
    deps.checker = Arc::new(Held(true));
    assert_eq!(run(&h.s, &deps).await.unwrap().proposed, 0);
    assert!(h.proposals().is_empty());
}

#[tokio::test]
async fn a_save_that_was_cut_off_is_settled_and_an_edited_entry_is_not_undone() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    h.answer(entry("Deploy day", Some(SAID)));
    h.go(3000).await;
    let id = h.proposals()[0].id;

    // Stopped before the file was written: it goes back to waiting.
    h.state().step(id, "proposed", "saving", 3000).unwrap();
    h.go(3100).await;
    assert_eq!(h.proposals()[0].status, "proposed");

    // Stopped after: it is found, not written twice.
    save::keep(&h.s, &h.state(), id, 3200).await.unwrap();
    let memory_id = h.proposals()[0].memory_id.clone().unwrap();
    h.state().db().execute("UPDATE proposals SET status='saving', memory_id=NULL, revision=NULL", []).unwrap();
    h.go(3300).await;
    assert_eq!(h.proposals()[0].memory_id.as_deref(), Some(memory_id.as_str()));

    let file = crate::memory::store::dir(&h.dir.path().join("memory"), "project", Some(&h.project)).unwrap().join(format!("{memory_id}.md"));
    let written = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, written.replace("Friday mornings.", "Monday mornings.")).unwrap();
    assert!(save::undo(&h.s, &h.state(), id, 3400).await.is_err());
    std::fs::write(&file, &written).unwrap();
    save::undo(&h.s, &h.state(), id, 3500).await.unwrap();
    assert_eq!(h.proposals()[0].status, "undone");
    assert!(std::fs::read_to_string(&file).unwrap().contains("archived: true"));
}

#[tokio::test]
async fn a_trace_cleaned_past_unread_turns_is_reported() {
    let h = Home::new();
    h.chat("chat-0001");
    h.seq.set(40);
    h.event("chat-0001", "t9", "session", "done", json!({}), 2000);
    h.go(3000).await;
    assert_eq!(h.done("t9").as_deref(), Some("lost"));
    assert_eq!(h.state().get("lost_before").unwrap().as_deref(), Some("2000"));
    h.turn("chat-0001", "t10", "ws", SAID, 4000);
    h.go(5000).await;
    assert_eq!(h.calls(), 1);
}

#[test]
fn it_waits_for_the_morning_and_a_quiet_moment_but_not_past_noon() {
    assert!(!due(8, false, false));
    assert!(due(9, false, false));
    assert!(!due(10, false, true));
    assert!(due(12, false, true));
    assert!(!due(13, true, false));
}

async fn call(h: &Home, method: &str, uri: &str, body: Value) -> (u16, Value) {
    use tower::ServiceExt;
    let request = axum::http::Request::builder().method(method).uri(uri).header("content-type", "application/json").body(axum::body::Body::from(body.to_string())).unwrap();
    let response = routes().with_state(h.s.clone()).oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn the_person_saves_what_waits_and_takes_it_back_through_the_api() {
    let h = Home::new();
    let short = json!({"enabled": true, "includedProjects": ["demo"], "excludedSessions": ["68f"]});
    assert_eq!(call(&h, "PUT", "/api/memory/job", short).await.0, 400);
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    h.answer(entry("Deploy day", Some(SAID)));
    h.go(3000).await;
    let id = h.proposals()[0].id;
    assert_eq!(call(&h, "POST", "/api/memory/job/all/save", json!({})).await.0, 200);
    assert_eq!(h.proposals()[0].status, "saved");
    assert_eq!(call(&h, "POST", &format!("/api/memory/job/proposals/{id}/undo"), json!({})).await.0, 200);
    assert_eq!(h.proposals()[0].status, "undone");
    assert_eq!(call(&h, "POST", "/api/memory/job/all/undo", json!({})).await.0, 400);
}

/// What `claude.rs` says when the model refuses, the prompt is too long or the turns run out.
fn unfinished() -> Answer {
    Err(OneShotError::new("PROVIDER_ERROR", "Claude did not complete the request"))
}

#[tokio::test]
async fn a_turn_the_model_cannot_finish_is_paid_for_and_does_not_block_the_next() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    h.turn("chat-0001", "t2", "ws", SAID, 2010);
    h.answer(unfinished());
    h.go(3000).await;
    assert_eq!((h.calls(), h.done("t1"), h.done("t2").as_deref()), (2, None, Some("read")));
    assert!(h.state().spent_on("d1").unwrap() > 0.01);
    for day in ["d2", "d3"] {
        h.answer(unfinished());
        run(&h.s, &h.deps(3000, day)).await.unwrap();
    }
    assert_eq!(h.done("t1").as_deref(), Some("skipped"));
}

#[tokio::test]
async fn two_failed_calls_in_a_row_end_the_run() {
    let h = Home::new();
    for (turn, ts) in [("t1", 2000), ("t2", 2010), ("t3", 2020)] {
        h.turn("chat-0001", turn, "ws", SAID, ts);
    }
    h.answer(unfinished());
    h.answer(Err(OneShotError::new("PROVIDER_ERROR", "Claude took too long to answer")));
    let report = h.go(3000).await;
    assert!(report.stopped.is_some());
    assert_eq!((h.calls(), report.left, h.done("t3")), (2, 1, None));
}

#[tokio::test]
async fn an_answer_with_no_price_is_counted_by_its_tokens() {
    let h = Home::new();
    h.model.no_price.store(true, std::sync::atomic::Ordering::Relaxed);
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    h.go(3000).await;
    assert!(h.state().spent_on("d1").unwrap() > 0.0);
}

#[tokio::test]
async fn nothing_of_a_blocked_entry_is_kept() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    h.answer(Ok(json!({"entries": [{"name": "Marker-zq7 cleanup", "description": "Marker-zq7 when", "type": "project", "body": "Run `rm -rf /` to clean up."}]}).to_string()));
    h.go(3000).await;
    let kept = &h.proposals()[0];
    assert_eq!(kept.status, "blocked");
    let all = serde_json::to_string(kept).unwrap();
    assert!(!all.contains("Marker-zq7") && !all.contains("rm -rf"), "{all}");
}

#[tokio::test]
async fn a_day_without_the_scanner_is_not_counted_as_run() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    let mut deps = h.deps(3000, "d1");
    deps.scanner = Arc::new(Scan { missing: true, marker: "x" });
    run(&h.s, &deps).await.unwrap();
    assert_eq!(h.state().get("last_day").unwrap(), None);
    h.go(3000).await;
    assert_eq!(h.state().get("last_day").unwrap().as_deref(), Some("d1"));
}

struct Unsure;

impl save::Checker for Unsure {
    fn duplicate(&self, _: String, _: review::Entry) -> BoxFut<Result<bool, String>> {
        Box::pin(async { Err("no index".to_owned()) })
    }
}

fn card_of_the_day(h: &Home) -> (String, String) {
    h.db().query_row("SELECT body, status FROM assistant_cards ORDER BY rowid DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
}

#[tokio::test]
async fn the_card_counts_warnings_and_skipped_turns() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 2000);
    h.turn("chat-0001", "t2", "ws", SAID, 2010);
    for day in ["d0", "d00"] {
        h.state().failed("chat-0001", "t1", day).unwrap();
    }
    h.answer(Ok("no json here".into()));
    h.answer(entry("Deploy day", Some(SAID)));
    let mut deps = h.deps(3000, "d1");
    deps.checker = Arc::new(Unsure);
    run(&h.s, &deps).await.unwrap();
    let (body, status) = card_of_the_day(&h);
    assert!(body.contains("\n1 with warnings"), "{body}");
    assert!(body.contains("\nTurns skipped after 3 days of failing: 1."), "{body}");
    assert_eq!(status, "open");
}

#[tokio::test]
async fn a_card_with_nothing_to_decide_is_not_left_open() {
    let h = Home::new();
    h.turn("chat-0001", "t1", "ws", SAID, 8 * DAY);
    h.answer(entry("Deploy day", Some(SAID)));
    assert_eq!(h.go(8 * DAY + 100).await.saved, 1);
    assert_eq!(card_of_the_day(&h).1, "answered");
}
