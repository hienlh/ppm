//! TS `tests/unit/services/next-message-suggestions/next-message-suggestions-service.test.ts`, case by case. The lifecycle
//! events are handed to the service in order, as the live listener does.
use super::budget::{local_day, Budget, MemoryStore, State};
use super::pricing::ModelOption;
use super::service::{Deps, LiveFacts, Service};
use super::target::{OneShotError, OneShotInput, OneShotResult, Provider};
use super::{resolve, Settings, Skip};
use crate::assistant::telegram::ports::{BoxFut, Lifecycle, Outcome};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

const SID: &str = "s-1";

type Answer = Arc<dyn Fn(OneShotInput) -> BoxFut<Result<OneShotResult, OneShotError>> + Send + Sync>;

fn answer(text: &str, input: u64, output: u64, cost: Option<f64>) -> Answer {
    let text = text.to_owned();
    Arc::new(move |_| {
        let r = OneShotResult { text: text.clone(), input_tokens: input, output_tokens: output, cost_usd: cost };
        Box::pin(async move { Ok(r) })
    })
}

fn fails(code: &'static str) -> Answer {
    Arc::new(move |_| Box::pin(async move { Err(OneShotError::new(code, "signed out")) }))
}

/// An answer held until the test lets it go.
fn held(text: &str) -> (Answer, Arc<Mutex<Option<oneshot::Sender<()>>>>) {
    let release: Arc<Mutex<Option<oneshot::Sender<()>>>> = Arc::default();
    let (text, r) = (text.to_owned(), release.clone());
    let a: Answer = Arc::new(move |_| {
        let (tx, rx) = oneshot::channel();
        *r.lock().unwrap() = Some(tx);
        let text = text.clone();
        Box::pin(async move {
            let _ = rx.await;
            Ok(OneShotResult { text, input_tokens: 1, output_tokens: 1, cost_usd: None })
        })
    });
    (a, release)
}

struct FakeProvider {
    id: &'static str,
    answer: Option<Answer>,
    calls: Arc<Mutex<Vec<OneShotInput>>>,
}

impl Provider for FakeProvider {
    fn id(&self) -> &str {
        self.id
    }
    fn has_one_shot(&self) -> bool {
        self.answer.is_some()
    }
    fn complete_once(&self, input: OneShotInput) -> BoxFut<Result<OneShotResult, OneShotError>> {
        self.calls.lock().unwrap().push(input.clone());
        (self.answer.as_ref().unwrap())(input)
    }
    fn list_models(&self) -> BoxFut<Result<Vec<ModelOption>, String>> {
        Box::pin(async {
            Ok(vec![ModelOption { value: "gpt-big".into(), is_default: true }, ModelOption { value: "gpt-mini".into(), is_default: false }])
        })
    }
}

struct Fake {
    settings: Mutex<Value>,
    live: Mutex<LiveFacts>,
    claude: Option<Answer>,
    codex: Option<Answer>,
    calls: Arc<Mutex<Vec<OneShotInput>>>,
    codex_calls: Arc<Mutex<Vec<OneShotInput>>>,
    published: Mutex<Vec<Value>>,
    memory_short: AtomicBool,
    scrub: fn(&str) -> String,
    n: AtomicUsize,
    now: Mutex<i64>,
}

impl Deps for Fake {
    fn settings(&self) -> BoxFut<Settings> {
        let s = resolve(&self.settings.lock().unwrap());
        Box::pin(async move { s })
    }
    fn live_state(&self, _: &str) -> Option<LiveFacts> {
        Some(self.live.lock().unwrap().clone())
    }
    fn has_background_work(&self, _: &str) -> bool {
        false
    }
    fn session_facts(&self, _: &str) -> BoxFut<(bool, bool)> {
        Box::pin(async { (false, false) })
    }
    fn provider(&self, id: &str) -> Option<Arc<dyn Provider>> {
        match id {
            "claude" => Some(Arc::new(FakeProvider { id: "claude", answer: self.claude.clone(), calls: self.calls.clone() })),
            "codex" => Some(Arc::new(FakeProvider { id: "codex", answer: self.codex.clone(), calls: self.codex_calls.clone() })),
            "cursor" => Some(Arc::new(FakeProvider { id: "cursor", answer: None, calls: Arc::default() })),
            _ => None,
        }
    }
    fn publish(&self, _: &str, event: Value) {
        self.published.lock().unwrap().push(event);
    }
    fn scrub(&self, text: &str, _: &str) -> String {
        (self.scrub)(text)
    }
    fn held_secret_in(&self, _: &str, _: &str) -> bool {
        false
    }
    fn memory_short(&self) -> BoxFut<bool> {
        let short = self.memory_short.load(Ordering::SeqCst);
        Box::pin(async move { short })
    }
    fn now(&self) -> i64 {
        *self.now.lock().unwrap()
    }
    fn new_id(&self) -> String {
        format!("sg-{}", self.n.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

fn ten_am() -> i64 {
    jiff::civil::date(2026, 12, 8).at(10, 0, 0, 0).to_zoned(jiff::tz::TimeZone::system()).unwrap().timestamp().as_millisecond()
}

struct H {
    svc: Arc<Service>,
    fake: Arc<Fake>,
    store: Arc<Mutex<Option<State>>>,
}

struct Opts {
    settings: Value,
    claude: Option<Answer>,
    codex: Option<Answer>,
    provider: &'static str,
    memory_short: bool,
    scrub: fn(&str) -> String,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            settings: json!({}),
            claude: Some(answer("<next>run the tests</next>", 1200, 10, Some(0.0003))),
            codex: None,
            provider: "codex",
            memory_short: false,
            scrub: |t| t.to_owned(),
        }
    }
}

fn harness(o: Opts) -> H {
    let mut settings = json!({"enabled": true});
    for (k, v) in o.settings.as_object().unwrap() {
        settings[k] = v.clone();
    }
    let fake = Arc::new(Fake {
        settings: Mutex::new(settings),
        live: Mutex::new(LiveFacts { turn_id: Some("t1".into()), provider_id: Some(o.provider.into()), ..Default::default() }),
        claude: o.claude,
        codex: o.codex,
        calls: Arc::default(),
        codex_calls: Arc::default(),
        published: Mutex::default(),
        memory_short: AtomicBool::new(o.memory_short),
        scrub: o.scrub,
        n: AtomicUsize::new(0),
        now: Mutex::new(ten_am()),
    });
    let store = MemoryStore::default();
    let state = store.0.clone();
    let svc = Service::new(fake.clone(), Budget::new(Box::new(store), ten_am()));
    H { svc, fake, store: state }
}

fn user(text: &str, origin: &str) -> Lifecycle {
    Lifecycle::UserMessage { session_id: SID.into(), project_name: "p".into(), text: text.into(), origin: origin.into(), trace_origin: None, image_count: 0 }
}

fn stream(event: Value) -> Lifecycle {
    Lifecycle::Stream { session_id: SID.into(), event }
}

fn ended(origin: &str) -> Lifecycle {
    Lifecycle::TurnEnded {
        session_id: SID.into(),
        outcome: Outcome::Done,
        final_text: None,
        error: None,
        cancelled_by: None,
        turn_still_running: false,
        origin: Some(origin.into()),
        stop: None,
    }
}

impl H {
    async fn turn(&self, text: &str, answer: &str, origin: &str) {
        self.svc.on_event(&user(text, origin)).await;
        self.svc.on_event(&stream(json!({"type":"text","content":answer}))).await;
        self.svc.on_event(&ended(origin)).await;
    }
    fn calls(&self) -> Vec<OneShotInput> {
        self.fake.calls.lock().unwrap().clone()
    }
    fn published(&self) -> Vec<Value> {
        self.fake.published.lock().unwrap().clone()
    }
    fn suggested(&self) -> usize {
        self.published().iter().filter(|e| e["type"] == "next_message_suggestion").count()
    }
}

async fn flush() {
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
}

#[tokio::test]
async fn a_turn_the_person_typed_gets_a_haiku_suggestion_published_and_charged() {
    let h = harness(Opts::default());
    h.turn("fix the parser", "Fixed. Want me to run the tests?", "ws").await;
    flush().await;
    let calls = h.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].model, "claude-haiku-5-5");
    assert!(calls[0].prompt.contains("fix the parser"));
    assert!(calls[0].no_thinking);
    assert_eq!(calls[0].effort, "low");
    assert_eq!(calls[0].timeout_ms, 20_000);
    assert_eq!(h.published(), vec![json!({"type":"next_message_suggestion","sessionId":SID,"id":"sg-1","turnId":"t1","text":"run the tests"})]);
    assert_eq!(h.svc.current(SID).unwrap().text, "run the tests");
    assert!((h.svc.spent_today() - 0.0003).abs() < 1e-12);
}

#[tokio::test]
async fn a_turn_a_schedule_started_spends_nothing() {
    let h = harness(Opts::default());
    h.turn("nightly check", "All good.", "schedule").await;
    flush().await;
    assert!(h.calls().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::NotAPerson));
}

#[tokio::test]
async fn a_message_from_a_script_over_the_socket_is_not_a_person() {
    let h = harness(Opts::default());
    h.svc
        .on_event(&Lifecycle::UserMessage {
            session_id: SID.into(),
            project_name: "p".into(),
            text: "tick".into(),
            origin: "ws".into(),
            trace_origin: Some("scheduler".into()),
            image_count: 0,
        })
        .await;
    h.svc.on_event(&stream(json!({"type":"text","content":"ok"}))).await;
    h.svc.on_event(&ended("ws")).await;
    flush().await;
    assert!(h.calls().is_empty());
}

#[tokio::test]
async fn the_next_message_withdraws_the_suggestion_and_counts_it_unused() {
    let h = harness(Opts::default());
    h.turn("fix it", "Done.", "ws").await;
    flush().await;
    h.svc.on_event(&user("something else", "ws")).await;
    assert_eq!(h.published().last().unwrap(), &json!({"type":"next_message_suggestion_cleared","sessionId":SID,"id":"sg-1"}));
    assert!(h.svc.current(SID).is_none());
    assert_eq!(h.store.lock().unwrap().as_ref().unwrap().unused_streak, 1);
}

#[tokio::test]
async fn a_used_suggestion_resets_the_back_off() {
    let h = harness(Opts::default());
    h.turn("fix it", "Done.", "ws").await;
    flush().await;
    h.svc.feedback("sg-1", true);
    h.svc.on_event(&user("run the tests", "ws")).await;
    assert_eq!(h.store.lock().unwrap().as_ref().unwrap().unused_streak, 0);
}

#[tokio::test]
async fn typing_while_the_one_shot_runs_aborts_it_and_nothing_is_shown() {
    let (a, release) = held("<next>late</next>");
    let h = harness(Opts { claude: Some(a), ..Default::default() });
    h.turn("fix it", "Done.", "ws").await;
    flush().await;
    h.svc.on_event(&user("never mind", "ws")).await;
    if let Some(tx) = release.lock().unwrap().take() {
        let _ = tx.send(());
    }
    flush().await;
    assert_eq!(h.suggested(), 0);
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Superseded));
}

#[tokio::test]
async fn a_new_turn_under_way_when_the_answer_arrives_makes_it_stale() {
    let (a, release) = held("<next>commit</next>");
    let h = harness(Opts { claude: Some(a), ..Default::default() });
    h.turn("fix it", "Done.", "ws").await;
    flush().await;
    {
        let mut live = h.fake.live.lock().unwrap();
        live.running = true;
        live.turn_id = Some("t2".into());
    }
    let _ = release.lock().unwrap().take().unwrap().send(());
    flush().await;
    assert!(h.published().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Superseded));
}

#[tokio::test]
async fn over_the_daily_cap_no_call() {
    let h = harness(Opts { settings: json!({"daily_budget_usd": 0.0002}), ..Default::default() });
    h.turn("a", "b", "ws").await;
    flush().await;
    h.svc.on_event(&user("c", "ws")).await;
    h.turn("d", "e", "ws").await;
    flush().await;
    assert_eq!(h.calls().len(), 1);
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Budget));
}

#[tokio::test]
async fn a_cap_of_0_means_no_suggestions() {
    let h = harness(Opts { settings: json!({"daily_budget_usd": 0}), ..Default::default() });
    h.turn("a", "b", "ws").await;
    flush().await;
    assert!(h.calls().is_empty());
}

#[tokio::test]
async fn no_claude_account_benched_and_the_chats_own_provider_answers_on_its_cheapest_model() {
    let h = harness(Opts {
        claude: Some(fails("NO_ACCOUNT")),
        codex: Some(answer("<next>commit this</next>", 1000, 5, None)),
        ..Default::default()
    });
    h.turn("fix it", "Done, tests pass.", "ws").await;
    flush().await;
    let codex = h.fake.codex_calls.lock().unwrap().clone();
    assert_eq!(codex.len(), 1);
    assert_eq!(codex[0].model, "gpt-mini");
    assert_eq!(h.svc.current(SID).unwrap().text, "commit this");
    assert!(h.svc.spent_today() > 0.0, "priced from tokens: Codex reports no cost");
    h.svc.on_event(&user("x", "ws")).await;
    h.turn("y", "z", "ws").await;
    flush().await;
    assert_eq!(h.calls().len(), 1, "benched: the next turn goes straight to the fallback");
    assert_eq!(h.fake.codex_calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_provider_with_no_one_shot_and_no_claude_gets_no_suggestion() {
    let h = harness(Opts { claude: Some(fails("NO_ACCOUNT")), provider: "cursor", ..Default::default() });
    h.turn("fix it", "Done.", "ws").await;
    flush().await;
    assert!(h.published().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::NoProvider));
}

#[tokio::test]
async fn short_of_memory_no_process_started() {
    let h = harness(Opts { memory_short: true, ..Default::default() });
    h.turn("fix it", "Done.", "ws").await;
    flush().await;
    assert!(h.calls().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Memory));
}

#[tokio::test]
async fn what_the_model_is_shown_went_through_the_scrubber_and_no_tool_output_or_subagent_text() {
    let h = harness(Opts { scrub: |t| t.replace("hunter2", "[vault:pw]"), ..Default::default() });
    h.svc.on_event(&user("use hunter2 for the demo login", "ws")).await;
    h.svc.on_event(&stream(json!({"type":"tool_result","output":"SECRET TOOL OUTPUT"}))).await;
    h.svc.on_event(&stream(json!({"type":"text","content":"subagent says","parentToolUseId":"a1"}))).await;
    h.svc.on_event(&stream(json!({"type":"text","content":"Set it up."}))).await;
    h.svc.on_event(&ended("ws")).await;
    flush().await;
    let prompt = h.calls()[0].prompt.clone();
    assert!(!prompt.contains("hunter2"));
    assert!(prompt.contains("[vault:pw]"));
    assert!(!prompt.contains("SECRET TOOL OUTPUT"));
    assert!(!prompt.contains("subagent says"));
}

#[tokio::test]
async fn a_turn_that_called_a_vault_tool_gets_no_suggestion() {
    let h = harness(Opts::default());
    h.svc.on_event(&user("log me in", "ws")).await;
    h.svc.on_event(&stream(json!({"type":"tool_use","tool":"mcp__ppm-sessions__vault_read","input":{}}))).await;
    h.svc.on_event(&stream(json!({"type":"text","content":"Logged in."}))).await;
    h.svc.on_event(&ended("ws")).await;
    flush().await;
    assert!(h.calls().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Vault));
}

fn native_opts() -> Opts {
    Opts { settings: json!({"claude_native": true}), provider: "claude", ..Default::default() }
}

#[tokio::test]
async fn claude_native_shown_under_the_same_rules_no_one_shot_not_charged() {
    let h = harness(native_opts());
    h.turn("fix it", "Done.", "ws").await;
    h.svc.native_suggestion(SID, "run the tests");
    flush().await;
    assert!(h.calls().is_empty());
    assert_eq!(h.svc.current(SID).unwrap().source, "native");
    assert_eq!(h.svc.spent_today(), 0.0);
}

#[tokio::test]
async fn claude_native_arriving_before_its_turn_is_handled_is_still_used() {
    let h = harness(native_opts());
    h.svc.on_event(&user("fix it", "ws")).await;
    h.svc.on_event(&stream(json!({"type":"text","content":"Done."}))).await;
    h.svc.native_suggestion(SID, "commit this");
    h.svc.on_event(&ended("ws")).await;
    flush().await;
    assert_eq!(h.svc.current(SID).unwrap().text, "commit this");
}

#[tokio::test]
async fn claude_native_on_an_automated_turn_is_dropped() {
    let h = harness(native_opts());
    h.turn("watch", "news", "watch").await;
    h.svc.native_suggestion(SID, "commit this");
    flush().await;
    assert!(h.svc.current(SID).is_none());
}

#[tokio::test]
async fn a_turn_that_read_the_vault_is_not_context_for_the_next_one() {
    let h = harness(Opts::default());
    h.svc.on_event(&user("what is my bank PIN", "ws")).await;
    h.svc.on_event(&stream(json!({"type":"tool_use","tool":"vault_read","input":{}}))).await;
    h.svc.on_event(&stream(json!({"type":"text","content":"It is 4 8 1 5."}))).await;
    h.svc.on_event(&ended("ws")).await;
    h.turn("now fix the parser", "Fixed.", "ws").await;
    flush().await;
    let calls = h.calls();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].prompt.contains("4 8 1 5"));
    assert!(!calls[0].prompt.contains("bank PIN"));
    assert!(calls[0].prompt.contains("fix the parser"));
}

#[tokio::test]
async fn while_off_nothing_of_a_chat_is_kept() {
    let h = harness(Opts { settings: json!({"enabled": false}), claude: Some(answer("<next>ok go</next>", 1, 1, None)), ..Default::default() });
    h.svc.on_event(&user("early secret plan", "ws")).await;
    h.svc.on_event(&stream(json!({"type":"text","content":"noted"}))).await;
    h.svc.on_event(&ended("ws")).await;
    *h.fake.settings.lock().unwrap() = json!({"enabled": true});
    *h.fake.now.lock().unwrap() += 10_000;
    h.turn("fix it", "Done.", "ws").await;
    flush().await;
    let calls = h.calls();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].prompt.contains("early secret plan"));
}

#[tokio::test]
async fn a_chat_renamed_while_its_call_runs_gets_the_suggestion_under_its_new_id() {
    let (a, release) = held("<next>commit this</next>");
    let h = harness(Opts { claude: Some(a), ..Default::default() });
    h.turn("fix it", "Done.", "ws").await;
    flush().await;
    h.svc.on_event(&Lifecycle::Migrated { old_session_id: SID.into(), new_session_id: "s-new".into() }).await;
    let _ = release.lock().unwrap().take().unwrap().send(());
    flush().await;
    assert_eq!(h.svc.current("s-new").unwrap().text, "commit this");
    assert_eq!(h.published().last().unwrap()["sessionId"], "s-new");
}

#[tokio::test]
async fn a_claude_native_suggestion_arriving_while_the_next_turn_runs_is_dropped() {
    let h = harness(native_opts());
    h.fake.live.lock().unwrap().running = true;
    h.svc.native_suggestion(SID, "stale one");
    h.fake.live.lock().unwrap().running = false;
    h.turn("next", "answer", "ws").await;
    flush().await;
    assert!(h.svc.current(SID).is_none());
}

/// The native wait's timer was started under the old id: when it runs out after a rename, the wait it drops is the
/// new id's, so a stale native suggestion arriving during the next turn finds none and is dropped.
#[tokio::test]
async fn a_native_wait_that_runs_out_after_a_rename_is_dropped_under_the_new_id() {
    let h = harness(native_opts());
    h.turn("fix it", "Done.", "ws").await;
    h.svc.on_event(&Lifecycle::Migrated { old_session_id: SID.into(), new_session_id: "s-new".into() }).await;
    h.svc.native_timed_out(SID);
    assert_eq!(h.svc.last_skip("s-new"), Some(Skip::Native));
    h.fake.live.lock().unwrap().running = true;
    h.svc.native_suggestion("s-new", "stale one");
    flush().await;
    assert!(h.svc.current("s-new").is_none());
}

#[tokio::test]
async fn a_renamed_chat_keeps_its_suggestion() {
    let h = harness(Opts::default());
    h.turn("fix it", "Done.", "ws").await;
    flush().await;
    h.svc.on_event(&Lifecycle::Migrated { old_session_id: SID.into(), new_session_id: "s-2".into() }).await;
    assert_eq!(h.svc.current("s-2").unwrap().text, "run the tests");
    assert!(h.svc.current(SID).is_none());
}

#[test]
fn the_budget_file_survives_a_restart_and_reads_only_today() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("next-message-suggestions").join("budget.json");
    let mut b = Budget::new(Box::new(super::budget::FileStore(path.clone())), ten_am());
    b.charge(0.25, ten_am());
    let body: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(body, json!({"day": local_day(ten_am()), "spentUsd": 0.25, "unusedStreak": 0, "skippedSinceOffer": 0}));
    assert_eq!(super::budget::spent_today_in(path.clone(), ten_am()), 0.25);
    assert_eq!(super::budget::spent_today_in(path, ten_am() + 86_400_000 * 2), 0.0);
}
