//! The service's rules through a fake port (TS `next-message-suggestions-service.test.ts`): who started the turn, the
//! cap, the back-off, withdrawal, the fallback provider, Claude's own suggestions, renames.
use super::budget::{local_day, Budget, BudgetState, BudgetStore, MemoryStore};
use super::gate::Skip;
use super::settings::Settings;
use super::*;
use crate::assistant::telegram::ports::{Lifecycle, Outcome};
use std::sync::Mutex;
use std::time::Duration;

const SID: &str = "s-1";

type Answer = Arc<dyn Fn(OneShotRequest) -> BoxFut<Result<OneShotResult, OneShotError>> + Send + Sync>;

struct Fake {
    settings: Mutex<Value>,
    live: Mutex<LiveFacts>,
    published: Mutex<Vec<Value>>,
    calls: Mutex<Vec<OneShotRequest>>,
    codex_calls: Mutex<Vec<OneShotRequest>>,
    answer: Mutex<Answer>,
    codex_answer: Mutex<Option<Answer>>,
    memory_short: bool,
    scrub: fn(&str) -> String,
}

struct FakeShot(Arc<Fake>, &'static str);

impl OneShot for FakeShot {
    fn id(&self) -> &str {
        self.1
    }
    fn complete(&self, request: OneShotRequest) -> BoxFut<Result<OneShotResult, OneShotError>> {
        if self.1 == "claude" {
            self.0.calls.lock().unwrap().push(request.clone());
            (self.0.answer.lock().unwrap().clone())(request)
        } else {
            self.0.codex_calls.lock().unwrap().push(request.clone());
            (self.0.codex_answer.lock().unwrap().clone().unwrap())(request)
        }
    }
    fn list_models(&self) -> BoxFut<Vec<Value>> {
        Box::pin(async { vec![json!({"value": "gpt-big", "isDefault": true}), json!({"value": "gpt-mini"})] })
    }
}

struct FakePort(Arc<Fake>);

impl Port for FakePort {
    fn settings(&self) -> Settings {
        Settings::resolve(&self.0.settings.lock().unwrap())
    }
    fn live(&self, _: &str) -> Option<LiveFacts> {
        Some(self.0.live.lock().unwrap().clone())
    }
    fn session_facts(&self, _: &str) -> (bool, bool) {
        (false, false)
    }
    fn publish(&self, _: &str, event: Value) {
        self.0.published.lock().unwrap().push(event);
    }
    fn scrub(&self, text: &str, _: &str) -> String {
        (self.0.scrub)(text)
    }
    fn held_secret_in(&self, _: &str, _: &str) -> bool {
        false
    }
    fn memory_short(&self) -> BoxFut<bool> {
        let short = self.0.memory_short;
        Box::pin(async move { short })
    }
    fn one_shot(&self, id: &str) -> Option<Arc<dyn OneShot>> {
        match id {
            "claude" => Some(Arc::new(FakeShot(self.0.clone(), "claude"))),
            "codex" if self.0.codex_answer.lock().unwrap().is_some() => Some(Arc::new(FakeShot(self.0.clone(), "codex"))),
            _ => None,
        }
    }
}

fn answering(text: &'static str, cost: Option<f64>) -> Answer {
    Arc::new(move |_| Box::pin(async move { Ok(OneShotResult { text: text.into(), input_tokens: 1200, output_tokens: 10, cost_usd: cost }) }))
}

fn failing(code: ErrorCode) -> Answer {
    Arc::new(move |_| Box::pin(async move { Err(OneShotError { code, message: "nope".into() }) }))
}

/// An answer held until `release` is notified.
fn held(text: &'static str) -> (Answer, Arc<tokio::sync::Notify>) {
    let gate = Arc::new(tokio::sync::Notify::new());
    let g = gate.clone();
    let answer: Answer = Arc::new(move |_| {
        let g = g.clone();
        Box::pin(async move {
            g.notified().await;
            Ok(OneShotResult { text: text.into(), input_tokens: 1, output_tokens: 1, cost_usd: None })
        })
    });
    (answer, gate)
}

fn now() -> i64 {
    jiff::civil::date(2026, 12, 8).at(10, 0, 0, 0).to_zoned(jiff::tz::TimeZone::system()).unwrap().timestamp().as_millisecond()
}

struct H {
    svc: Arc<Service>,
    fake: Arc<Fake>,
    store: Arc<MemoryStore>,
}

fn harness(settings: Value, provider: &str) -> H {
    harness_with(settings, provider, false, |t| t.to_owned())
}

fn harness_with(settings: Value, provider: &str, memory_short: bool, scrub: fn(&str) -> String) -> H {
    let mut raw = json!({"enabled": true});
    raw.as_object_mut().unwrap().extend(settings.as_object().unwrap().clone());
    let fake = Arc::new(Fake {
        settings: Mutex::new(raw),
        live: Mutex::new(LiveFacts { provider_id: provider.into(), turn_id: Some("t1".into()), ..LiveFacts::default() }),
        published: Mutex::default(),
        calls: Mutex::default(),
        codex_calls: Mutex::default(),
        answer: Mutex::new(answering("<next>run the tests</next>", Some(0.0003))),
        codex_answer: Mutex::new(None),
        memory_short,
        scrub,
    });
    let store = Arc::new(MemoryStore::default());
    let n = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let svc = Service::new(
        Arc::new(FakePort(fake.clone())),
        Budget::new(store.clone(), Arc::new(now)),
        Arc::new(now),
        Arc::new(move || format!("sg-{}", n.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)),
    );
    H { svc, fake, store }
}

fn user(text: &str, origin: &str) -> Lifecycle {
    Lifecycle::UserMessage { session_id: SID.into(), project_name: "p".into(), text: text.into(), origin: origin.into(), trace_origin: None, image_count: 0 }
}
fn stream(event: Value) -> Lifecycle {
    Lifecycle::Stream { session_id: SID.into(), event }
}
fn ended(origin: &str) -> Lifecycle {
    Lifecycle::TurnEnded { session_id: SID.into(), outcome: Outcome::Done, final_text: None, error: None, cancelled_by: None, turn_still_running: false, origin: Some(origin.into()), stop: None }
}

impl H {
    fn turn(&self, text: &str, answer: &str, origin: &str) {
        self.svc.on_lifecycle(&user(text, origin));
        self.svc.on_lifecycle(&stream(json!({"type": "text", "content": answer})));
        self.svc.on_lifecycle(&ended(origin));
    }
    fn calls(&self) -> Vec<OneShotRequest> {
        self.fake.calls.lock().unwrap().clone()
    }
    fn published(&self) -> Vec<Value> {
        self.fake.published.lock().unwrap().clone()
    }
    fn spent(&self) -> f64 {
        self.svc.spent_today()
    }
}

async fn flush() {
    tokio::time::sleep(Duration::from_millis(30)).await;
}

#[tokio::test]
async fn a_turn_the_person_typed_gets_a_haiku_suggestion_published_and_charged() {
    let h = harness(json!({}), "codex");
    h.turn("fix the parser", "Fixed. Want me to run the tests?", "ws");
    flush().await;
    let calls = h.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].model, "claude-haiku-5-5");
    assert!(calls[0].prompt.contains("fix the parser"));
    assert_eq!(calls[0].system, prompt::SYSTEM_PROMPT);
    assert_eq!(h.published(), vec![json!({"type": "next_message_suggestion", "sessionId": SID, "id": "sg-1", "turnId": "t1", "text": "run the tests"})]);
    assert_eq!(h.svc.current(SID).unwrap().text, "run the tests");
    assert!((h.spent() - 0.0003).abs() < 1e-12);
}

#[tokio::test]
async fn a_turn_a_schedule_started_spends_nothing() {
    let h = harness(json!({}), "codex");
    h.turn("nightly check", "All good.", "schedule");
    flush().await;
    assert!(h.calls().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::NotAPerson));
}

#[tokio::test]
async fn a_message_from_a_script_over_the_socket_is_not_a_person() {
    let h = harness(json!({}), "codex");
    h.svc.on_lifecycle(&Lifecycle::UserMessage { session_id: SID.into(), project_name: "p".into(), text: "tick".into(), origin: "ws".into(), trace_origin: Some("scheduler".into()), image_count: 0 });
    h.svc.on_lifecycle(&stream(json!({"type": "text", "content": "ok"})));
    h.svc.on_lifecycle(&ended("ws"));
    flush().await;
    assert!(h.calls().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::NotAPerson));
}

#[tokio::test]
async fn the_next_message_withdraws_the_suggestion_and_counts_it_unused() {
    let h = harness(json!({}), "codex");
    h.turn("fix it", "Done.", "ws");
    flush().await;
    h.svc.on_lifecycle(&user("something else", "ws"));
    assert_eq!(h.published().last().unwrap(), &json!({"type": "next_message_suggestion_cleared", "sessionId": SID, "id": "sg-1"}));
    assert!(h.svc.current(SID).is_none());
    assert_eq!(h.store.load().unwrap().unused_streak, 1);
}

#[tokio::test]
async fn a_new_turn_starting_withdraws_it_too() {
    let h = harness(json!({}), "codex");
    h.turn("fix it", "Done.", "ws");
    flush().await;
    h.svc.on_lifecycle(&stream(json!({"type": "turn_started", "turnId": "t2"})));
    assert!(h.svc.current(SID).is_none());
}

#[tokio::test]
async fn a_used_suggestion_resets_the_back_off() {
    let h = harness(json!({}), "codex");
    h.turn("fix it", "Done.", "ws");
    flush().await;
    h.svc.feedback("sg-1", "used");
    h.svc.on_lifecycle(&user("run the tests", "ws"));
    assert_eq!(h.store.load().unwrap().unused_streak, 0);
}

#[tokio::test]
async fn typing_while_the_one_shot_runs_aborts_it_and_nothing_is_shown() {
    let h = harness(json!({}), "codex");
    let (answer, release) = held("<next>late</next>");
    *h.fake.answer.lock().unwrap() = answer;
    h.turn("fix it", "Done.", "ws");
    flush().await;
    h.svc.on_lifecycle(&user("never mind", "ws"));
    release.notify_one();
    flush().await;
    assert!(h.published().iter().all(|e| e["type"] != "next_message_suggestion"));
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Superseded));
}

#[tokio::test]
async fn a_new_turn_under_way_when_the_answer_arrives_makes_it_stale() {
    let h = harness(json!({}), "codex");
    let (answer, release) = held("<next>commit</next>");
    *h.fake.answer.lock().unwrap() = answer;
    h.turn("fix it", "Done.", "ws");
    flush().await;
    {
        let mut live = h.fake.live.lock().unwrap();
        live.running = true;
        live.turn_id = Some("t2".into());
    }
    release.notify_one();
    flush().await;
    assert!(h.published().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Superseded));
}

#[tokio::test]
async fn over_the_daily_cap_no_call() {
    let h = harness(json!({"daily_budget_usd": 0.0002}), "codex");
    h.turn("a", "b", "ws");
    flush().await;
    h.svc.on_lifecycle(&user("c", "ws"));
    h.turn("d", "e", "ws");
    flush().await;
    assert_eq!(h.calls().len(), 1);
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Budget));
}

#[tokio::test]
async fn a_cap_of_0_means_no_suggestions() {
    let h = harness(json!({"daily_budget_usd": 0}), "codex");
    h.turn("a", "b", "ws");
    flush().await;
    assert!(h.calls().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Budget));
}

#[tokio::test]
async fn after_20_unused_the_back_off_holds_eligible_turns_back() {
    let h = harness(json!({}), "codex");
    h.store.save(&BudgetState { day: local_day(now()), spent_usd: 0.0, unused_streak: budget::UNUSED_STREAK, skipped_since_offer: 0 });
    let h2 = {
        // A service reading that state from its store.
        let svc = Service::new(Arc::new(FakePort(h.fake.clone())), Budget::new(h.store.clone(), Arc::new(now)), Arc::new(now), Arc::new(|| "sg".into()));
        H { svc, fake: h.fake.clone(), store: h.store.clone() }
    };
    h2.turn("a", "b", "ws");
    flush().await;
    assert_eq!(h2.svc.last_skip(SID), Some(Skip::Backoff));
    assert!(h2.calls().is_empty());
}

#[tokio::test]
async fn no_claude_account_benches_it_and_the_chat_s_own_provider_answers_on_its_cheapest_model() {
    let h = harness(json!({}), "codex");
    *h.fake.answer.lock().unwrap() = failing(ErrorCode::NoAccount);
    *h.fake.codex_answer.lock().unwrap() = Some(Arc::new(|_| Box::pin(async { Ok(OneShotResult { text: "<next>commit this</next>".into(), input_tokens: 1000, output_tokens: 5, cost_usd: None }) })));
    h.turn("fix it", "Done, tests pass.", "ws");
    flush().await;
    let codex = h.fake.codex_calls.lock().unwrap().clone();
    assert_eq!(codex.len(), 1);
    assert_eq!(codex[0].model, "gpt-mini");
    assert_eq!(h.svc.current(SID).unwrap().text, "commit this");
    // Priced from tokens: Codex reports no cost.
    assert!(h.spent() > 0.0);
    // Benched: the next turn goes straight to the fallback.
    h.svc.on_lifecycle(&user("x", "ws"));
    h.turn("y", "z", "ws");
    flush().await;
    assert_eq!(h.calls().len(), 1);
    assert_eq!(h.fake.codex_calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_provider_with_no_one_shot_and_no_claude_gives_no_suggestion() {
    let h = harness(json!({}), "cursor");
    *h.fake.answer.lock().unwrap() = failing(ErrorCode::NoAccount);
    h.turn("fix it", "Done.", "ws");
    flush().await;
    assert!(h.published().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::NoProvider));
}

#[tokio::test]
async fn short_of_memory_no_process_is_started() {
    let h = harness_with(json!({}), "codex", true, |t| t.to_owned());
    h.turn("fix it", "Done.", "ws");
    flush().await;
    assert!(h.calls().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Memory));
}

#[tokio::test]
async fn what_the_model_is_shown_went_through_the_scrubber_and_holds_no_tool_output_or_subagent_text() {
    let h = harness_with(json!({}), "codex", false, |t| t.replace("hunter2", "[vault:pw]"));
    h.svc.on_lifecycle(&user("use hunter2 for the demo login", "ws"));
    h.svc.on_lifecycle(&stream(json!({"type": "tool_result", "output": "SECRET TOOL OUTPUT"})));
    h.svc.on_lifecycle(&stream(json!({"type": "text", "content": "subagent says", "parentToolUseId": "a1"})));
    h.svc.on_lifecycle(&stream(json!({"type": "text", "content": "Set it up."})));
    h.svc.on_lifecycle(&ended("ws"));
    flush().await;
    let prompt = h.calls()[0].prompt.clone();
    assert!(!prompt.contains("hunter2"));
    assert!(prompt.contains("[vault:pw]"));
    assert!(!prompt.contains("SECRET TOOL OUTPUT"));
    assert!(!prompt.contains("subagent says"));
}

#[tokio::test]
async fn a_turn_that_called_a_vault_tool_gets_no_suggestion() {
    let h = harness(json!({}), "codex");
    h.svc.on_lifecycle(&user("log me in", "ws"));
    h.svc.on_lifecycle(&stream(json!({"type": "tool_use", "tool": "mcp__ppm-sessions__vault_read", "input": {}})));
    h.svc.on_lifecycle(&stream(json!({"type": "text", "content": "Logged in."})));
    h.svc.on_lifecycle(&ended("ws"));
    flush().await;
    assert!(h.calls().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Vault));
}

#[tokio::test]
async fn claude_native_is_shown_under_the_same_rules_with_no_one_shot_and_not_charged() {
    let h = harness(json!({"claude_native": true}), "claude");
    h.turn("fix it", "Done.", "ws");
    h.svc.native_suggestion(SID, "run the tests");
    flush().await;
    assert!(h.calls().is_empty());
    assert_eq!(h.svc.current(SID).unwrap().source, service::Source::Native);
    assert_eq!(h.spent(), 0.0);
}

#[tokio::test]
async fn claude_native_arriving_before_its_turn_is_handled_is_still_used() {
    let h = harness(json!({"claude_native": true}), "claude");
    h.svc.on_lifecycle(&user("fix it", "ws"));
    h.svc.on_lifecycle(&stream(json!({"type": "text", "content": "Done."})));
    h.svc.native_suggestion(SID, "commit this");
    h.svc.on_lifecycle(&ended("ws"));
    flush().await;
    assert_eq!(h.svc.current(SID).unwrap().text, "commit this");
}

#[tokio::test]
async fn claude_native_on_an_automated_turn_is_dropped() {
    let h = harness(json!({"claude_native": true}), "claude");
    h.turn("watch", "news", "watch");
    h.svc.native_suggestion(SID, "commit this");
    flush().await;
    assert!(h.svc.current(SID).is_none());
}

#[tokio::test]
async fn a_turn_that_read_the_vault_is_not_context_for_the_next_one() {
    let h = harness(json!({}), "codex");
    h.svc.on_lifecycle(&user("what is my bank PIN", "ws"));
    h.svc.on_lifecycle(&stream(json!({"type": "tool_use", "tool": "vault_read", "input": {}})));
    h.svc.on_lifecycle(&stream(json!({"type": "text", "content": "It is 4 8 1 5."})));
    h.svc.on_lifecycle(&ended("ws"));
    h.turn("now fix the parser", "Fixed.", "ws");
    flush().await;
    let calls = h.calls();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].prompt.contains("4 8 1 5"));
    assert!(!calls[0].prompt.contains("bank PIN"));
    assert!(calls[0].prompt.contains("fix the parser"));
}

#[tokio::test]
async fn while_off_nothing_of_a_chat_is_kept() {
    let h = harness(json!({"enabled": false}), "codex");
    let clock = Arc::new(std::sync::atomic::AtomicI64::new(now()));
    let c = clock.clone();
    let tick: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(move || c.load(std::sync::atomic::Ordering::Relaxed));
    let svc = Service::new(Arc::new(FakePort(h.fake.clone())), Budget::new(h.store.clone(), tick.clone()), tick, Arc::new(|| "sg".into()));
    let h = H { svc, fake: h.fake.clone(), store: h.store.clone() };
    h.turn("early secret plan", "noted", "ws");
    *h.fake.settings.lock().unwrap() = json!({"enabled": true});
    // Past the once-a-second cache of the switch.
    clock.fetch_add(10_000, std::sync::atomic::Ordering::Relaxed);
    h.turn("fix it", "Done.", "ws");
    flush().await;
    let calls = h.calls();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].prompt.contains("early secret plan"));
}

#[tokio::test]
async fn a_chat_renamed_while_its_call_runs_gets_the_suggestion_under_its_new_id() {
    let h = harness(json!({}), "codex");
    let (answer, release) = held("<next>commit this</next>");
    *h.fake.answer.lock().unwrap() = answer;
    h.turn("fix it", "Done.", "ws");
    flush().await;
    h.svc.on_lifecycle(&Lifecycle::Migrated { old_session_id: SID.into(), new_session_id: "s-new".into() });
    release.notify_one();
    flush().await;
    assert_eq!(h.svc.current("s-new").unwrap().text, "commit this");
    assert_eq!(h.published().last().unwrap()["sessionId"], "s-new");
}

#[tokio::test]
async fn a_claude_native_suggestion_arriving_while_the_next_turn_runs_is_dropped() {
    let h = harness(json!({"claude_native": true}), "claude");
    h.fake.live.lock().unwrap().running = true;
    h.svc.native_suggestion(SID, "stale one");
    h.fake.live.lock().unwrap().running = false;
    h.turn("next", "answer", "ws");
    flush().await;
    assert!(h.svc.current(SID).is_none());
}

#[tokio::test]
async fn a_renamed_chat_keeps_its_suggestion() {
    let h = harness(json!({}), "codex");
    h.turn("fix it", "Done.", "ws");
    flush().await;
    h.svc.on_lifecycle(&Lifecycle::Migrated { old_session_id: SID.into(), new_session_id: "s-2".into() });
    assert_eq!(h.svc.current("s-2").unwrap().text, "run the tests");
    assert!(h.svc.current(SID).is_none());
}

#[tokio::test]
async fn listeners_hear_each_suggestion_and_its_withdrawal() {
    let h = harness(json!({}), "codex");
    let heard = Arc::new(Mutex::new(Vec::new()));
    let sink = heard.clone();
    let svc = h.svc.clone();
    h.svc.on_news(Arc::new(move |n: &News| {
        // A listener may read the service while it is told.
        let current = svc.current(SID).map(|s| s.text);
        sink.lock().unwrap().push((n.clone(), current));
    }));
    h.turn("fix it", "Done.", "ws");
    flush().await;
    h.svc.on_lifecycle(&user("other", "ws"));
    let heard = heard.lock().unwrap().clone();
    assert_eq!(heard.len(), 2);
    assert!(matches!(&heard[0], (News::Suggested(s), Some(t)) if s.text == "run the tests" && t == "run the tests"));
    assert!(matches!(&heard[1], (News::Cleared { id, .. }, None) if id == "sg-1"));
}
