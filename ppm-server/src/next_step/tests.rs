//! The next-step box: the tool's checks, the fallback's prompt and answer, and the service's rules, event by event.
use super::prompt::{build_prompt, parse_answer};
use super::service::{FallbackSource, Service, Skip};
use super::*;
use crate::assistant::telegram::ports::{BoxFut, Lifecycle, Outcome};
use crate::suggestions::budget::{Budget, MemoryStore};
use crate::suggestions::prompt::Exchange;
use crate::suggestions::{LiveFacts, OneShot, OneShotError, OneShotRequest, OneShotResult, Port};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const SID: &str = "s-1";

// ---- the tool's arguments

#[test]
fn a_full_box_is_accepted_and_trimmed() {
    let step = parse_args(&json!({"recap": " Done. Tests pass. ", "ask": " Commit now? ", "replies": [" Commit ", "Not yet"]})).unwrap();
    assert_eq!(step, Step { recap: "Done. Tests pass.".into(), ask: Some("Commit now?".into()), replies: vec!["Commit".into(), "Not yet".into()] });
    assert!(step.has_box());
}

#[test]
fn a_recap_alone_is_accepted_and_draws_no_box() {
    let step = parse_args(&json!({"recap": "Renamed the helper."})).unwrap();
    assert!(!step.has_box());
}

#[test]
fn what_the_box_cannot_hold_is_refused_with_a_reason() {
    let cases = [
        (json!({}), "recap is required"),
        (json!({"recap": 3}), "recap must be a string"),
        (json!({"recap": "x".repeat(301)}), "at most 300"),
        (json!({"recap": "r", "ask": "a".repeat(101), "replies": ["y"]}), "at most 100"),
        (json!({"recap": "r", "ask": "line\nbreak", "replies": ["y"]}), "one line"),
        (json!({"recap": "r", "ask": "Go?", "replies": ["y".repeat(25)]}), "at most 24"),
        (json!({"recap": "r", "ask": "Go?", "replies": ["a", "b", "c", "d"]}), "at most 3"),
        (json!({"recap": "r", "ask": "Go?", "replies": ["Yes", "yes"]}), "repeats"),
        (json!({"recap": "r", "ask": "Go?", "replies": [""]}), "is empty"),
        (json!({"recap": "r", "ask": "Go?"}), "needs one to three replies"),
        (json!({"recap": "r", "replies": ["Yes"]}), "need the ask"),
        (json!({"recap": "r", "ask": "Go?", "replies": "Yes"}), "must be an array"),
    ];
    for (args, want) in cases {
        let err = parse_args(&args).unwrap_err();
        assert!(err.contains(want), "{args} → {err}");
    }
}

#[test]
fn lengths_are_counted_as_the_browser_counts_them() {
    // 24 Vietnamese letters with diacritics are 24 UTF-16 units however many bytes they take.
    let label = "Đồng ý, làm tiếp đi nhé!";
    assert_eq!(crate::suggestions::prompt::js_len(label), 24);
    assert!(parse_args(&json!({"recap": "r", "ask": "Tiếp?", "replies": [label]})).is_ok());
}

#[test]
fn an_answer_ends_on_a_question_only_when_its_last_line_does() {
    assert!(ends_with_question("Done.\n\nShould I commit?"));
    assert!(ends_with_question("Xong rồi. Anh muốn em commit không？"));
    assert!(ends_with_question("Shall I push? **\n\n"));
    assert!(ends_with_question("Want me to run it (`bun test`)?)"));
    assert!(!ends_with_question("Is it fast? Yes.\nAll done."));
    assert!(!ends_with_question(""));
}

// ---- settings

#[test]
fn the_fallback_is_on_with_a_cap_unless_set() {
    // Off until someone answers: the feature introduction recommends off, and nothing runs before its answer.
    assert_eq!(fallback_from_ai(&json!({})), FallbackSettings { enabled: false, daily_budget_usd: DEFAULT_FALLBACK_BUDGET_USD });
    assert_eq!(fallback_from_ai(&json!({"next_step_fallback": {"daily_budget_usd": 1}})).enabled, false, "a saved cap is no answer");
    assert!(fallback_from_ai(&json!({"next_step_fallback": {"enabled": true}})).enabled);
    assert_eq!(fallback_from_ai(&json!({"next_step_fallback": {"enabled": false, "daily_budget_usd": 99}})), FallbackSettings { enabled: false, daily_budget_usd: 20.0 });
}

#[test]
fn a_patch_writes_the_tool_switch_and_the_fallback_apart() {
    let patch = validate_patch(&json!({"tool": false, "fallback": false, "daily_budget_usd": 1.5})).unwrap();
    let mut ai = json!({"ppm_tools": {"journal_append": false}, "other": 1});
    apply_patch(&mut ai, &patch);
    assert_eq!(ai, json!({"ppm_tools": {"journal_append": false, "next_step": false}, "other": 1, "next_step_fallback": {"enabled": false, "daily_budget_usd": 1.5}}));
    assert!(!crate::tab_tools::tool_on(&ai, TOOL));
    assert!(!crate::tab_tools::tool_on(&json!({}), TOOL), "off until its feature introduction is answered");
    assert!(crate::tab_tools::tool_on(&json!({"ppm_tools": {"next_step": true}}), TOOL));
    assert!(validate_patch(&json!({"tool": "yes"})).unwrap_err().contains("boolean"));
    assert!(validate_patch(&json!({"enabled": true})).unwrap_err().contains("Unknown setting"));
}

// ---- the fallback's prompt and answer

#[test]
fn the_prompt_reads_the_conversation_as_data_and_asks_for_the_box() {
    let p = build_prompt(&[Exchange { user: "fix it".into(), assistant: "Fixed. Push it?".into() }]).unwrap();
    assert!(p.starts_with("<conversation>"), "{p}");
    assert!(p.ends_with("Fill the next-step box for the assistant's last answer."), "{p}");
    assert!(!p.contains("Write the person's next message."));
}

#[test]
fn the_answer_is_read_leniently_on_form_and_strictly_on_content() {
    let s = parse_answer("Sure:\n{\"ask\": \"Push now?\", \"replies\": [\"Push\", \"push\", \"Wait\", \"a label far too long for a button\", \"Later\", \"More\"]}").unwrap();
    assert_eq!(s.ask.as_deref(), Some("Push now?"));
    assert_eq!(s.replies, vec!["Push", "Wait", "Later"]);
    assert_eq!(parse_answer("{}"), None);
    assert_eq!(parse_answer("{\"ask\": \"Go?\", \"replies\": []}"), None);
    assert_eq!(parse_answer("no json"), None);
    assert_eq!(parse_answer(&format!("{{\"ask\": \"{}\", \"replies\": [\"y\"]}}", "a".repeat(101))), None);
}

// ---- the service

type Answer = Arc<dyn Fn(OneShotRequest) -> BoxFut<Result<OneShotResult, OneShotError>> + Send + Sync>;

/// A one-shot runner of this branch's suggestions (`suggestions::OneShot`), answering as the test says.
struct FakeProvider {
    id: &'static str,
    answer: Answer,
    calls: Arc<Mutex<Vec<OneShotRequest>>>,
}

impl OneShot for FakeProvider {
    fn id(&self) -> &str {
        self.id
    }
    fn complete(&self, request: OneShotRequest) -> BoxFut<Result<OneShotResult, OneShotError>> {
        self.calls.lock().unwrap().push(request.clone());
        (self.answer)(request)
    }
    fn list_models(&self) -> BoxFut<Vec<Value>> {
        Box::pin(async { Vec::new() })
    }
}

/// The suggestions' port (`suggestions::Port`), as the next-step service reads the server through it.
struct Fake {
    live: Mutex<LiveFacts>,
    claude: Option<Answer>,
    calls: Arc<Mutex<Vec<OneShotRequest>>>,
    published: Mutex<Vec<Value>>,
    n: AtomicUsize,
}

impl Port for Fake {
    fn settings(&self) -> crate::suggestions::settings::Settings {
        crate::suggestions::settings::Settings::default()
    }
    fn live(&self, _: &str) -> Option<LiveFacts> {
        Some(self.live.lock().unwrap().clone())
    }
    fn session_facts(&self, _: &str) -> (bool, bool) {
        (false, false)
    }
    fn publish(&self, _: &str, event: Value) {
        self.published.lock().unwrap().push(event);
    }
    fn scrub(&self, text: &str, _: &str) -> String {
        text.to_owned()
    }
    fn held_secret_in(&self, text: &str, _: &str) -> bool {
        text.contains("hunter2")
    }
    fn memory_short(&self) -> BoxFut<bool> {
        Box::pin(async { false })
    }
    fn one_shot(&self, id: &str) -> Option<Arc<dyn OneShot>> {
        // Only Claude answers here; Antigravity and the rest have no one-shot.
        let answer = self.claude.clone().filter(|_| id == "claude")?;
        Some(Arc::new(FakeProvider { id: "claude", answer, calls: self.calls.clone() }))
    }
}

fn now() -> i64 {
    jiff::civil::date(2026, 12, 15).at(10, 0, 0, 0).to_zoned(jiff::tz::TimeZone::system()).unwrap().timestamp().as_millisecond()
}

fn answering(text: &str) -> Answer {
    let text = text.to_owned();
    Arc::new(move |_| {
        let r = OneShotResult { text: text.clone(), input_tokens: 900, output_tokens: 20, cost_usd: Some(0.0004) };
        Box::pin(async move { Ok(r) })
    })
}

struct H {
    svc: Arc<Service>,
    fake: Arc<Fake>,
}

/// The fallback switched on, as a user who answered its introduction "on" has it.
fn fallback_on() -> FallbackSettings {
    FallbackSettings { enabled: true, ..FallbackSettings::default() }
}

fn harness(fallback: FallbackSettings, claude: Option<Answer>) -> H {
    let fake = Arc::new(Fake {
        live: Mutex::new(LiveFacts { turn_id: Some("t1".into()), provider_id: "antigravity".into(), ..Default::default() }),
        claude,
        calls: Arc::default(),
        published: Mutex::default(),
        n: AtomicUsize::new(0),
    });
    let source: FallbackSource = Arc::new(move || {
        let f = fallback.clone();
        Box::pin(async move { f })
    });
    let clock: super::service::Clock = Arc::new(now);
    let budget = Budget::new(Arc::new(MemoryStore::default()), clock.clone());
    let ids = fake.clone();
    let new_id: super::service::NewId = Arc::new(move || format!("ns-{}", ids.n.fetch_add(1, Ordering::SeqCst) + 1));
    H { svc: Service::new(fake.clone(), source, budget, clock, new_id), fake }
}

fn user(text: &str) -> Lifecycle {
    Lifecycle::UserMessage { session_id: SID.into(), project_name: "p".into(), text: text.into(), origin: "ws".into(), trace_origin: None, image_count: 0 }
}

fn text(t: &str) -> Lifecycle {
    Lifecycle::Stream { session_id: SID.into(), event: json!({"type": "text", "content": t}) }
}

fn started() -> Lifecycle {
    Lifecycle::Stream { session_id: SID.into(), event: json!({"type": "turn_started", "turnId": "t2"}) }
}

fn ended(outcome: Outcome, origin: &str) -> Lifecycle {
    Lifecycle::TurnEnded {
        session_id: SID.into(),
        outcome,
        final_text: None,
        error: None,
        cancelled_by: None,
        turn_still_running: false,
        origin: Some(origin.into()),
        stop: None,
    }
}

fn tool(name: &str) -> Lifecycle {
    Lifecycle::Stream { session_id: SID.into(), event: json!({"type": "tool_use", "tool": name, "toolUseId": "t"}) }
}

fn boxed() -> Step {
    Step { recap: "Fixed the parser.".into(), ask: Some("Commit it?".into()), replies: vec!["Commit".into(), "Not yet".into()] }
}

impl H {
    /// The turn's AI calls `next_step`: its event in the stream, then the call itself.
    async fn calls_next_step(&self, step: Step) -> bool {
        self.svc.on_event(&tool("mcp__ppm-tabs__next_step")).await;
        self.svc.hold(SID, step)
    }
    /// A turn that asks for the box and then writes its answer.
    async fn asks_and_answers(&self) {
        self.calls_next_step(boxed()).await;
        self.svc.on_event(&text("Fixed the parser. Commit it?")).await;
    }
    fn published(&self) -> Vec<Value> {
        self.fake.published.lock().unwrap().clone()
    }
    /// Waits for the fallback's spawned call to settle.
    async fn settle(&self) {
        for _ in 0..200 {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            if !self.published().is_empty() || self.svc.last_skip(SID).is_some() {
                return;
            }
        }
    }
}

#[tokio::test]
async fn the_tools_box_is_shown_when_the_turn_ends_whoever_started_it() {
    let h = harness(fallback_on(), None);
    h.svc.on_event(&user("fix it")).await;
    h.asks_and_answers().await;
    assert!(h.published().is_empty(), "nothing is shown while the turn runs");
    h.svc.on_event(&ended(Outcome::Done, "schedule")).await;
    let shown = h.published();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0]["type"], "next_step");
    assert_eq!(shown[0]["ask"], "Commit it?");
    assert_eq!(shown[0]["replies"], json!(["Commit", "Not yet"]));
    assert_eq!(shown[0]["source"], "tool");
    assert_eq!(shown[0]["turnId"], "t1");
    assert_eq!(h.svc.current(SID).unwrap().id, "ns-1");
}

#[tokio::test]
async fn a_new_message_or_turn_withdraws_the_box() {
    let h = harness(fallback_on(), None);
    h.asks_and_answers().await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    h.svc.on_event(&user("Commit")).await;
    assert_eq!(h.published()[1], json!({"type": "next_step_cleared", "sessionId": SID, "id": "ns-1"}));
    assert!(h.svc.current(SID).is_none());

    // A box asked for before words typed into the running turn is out of date.
    h.asks_and_answers().await;
    h.svc.on_event(&user("wait, one more thing")).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.published().len(), 2);

    h.asks_and_answers().await;
    h.svc.on_event(&started()).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.published().len(), 2, "a new turn drops what the last one asked for");
}

#[tokio::test]
async fn a_stopped_or_failed_turn_shows_nothing() {
    for outcome in [Outcome::Stopped, Outcome::Failed] {
        let h = harness(fallback_on(), Some(answering("{\"ask\":\"Go?\",\"replies\":[\"Go\"]}")));
        h.calls_next_step(boxed()).await;
        h.svc.on_event(&text("Shall I go on?")).await;
        h.svc.on_event(&ended(outcome, "ws")).await;
        assert!(h.published().is_empty());
        assert_eq!(h.svc.last_skip(SID), Some(Skip::NotDone));
    }
}

#[tokio::test]
async fn a_recap_alone_means_nothing_waits_so_no_fallback_either() {
    let h = harness(fallback_on(), Some(answering("{\"ask\":\"Go?\",\"replies\":[\"Go\"]}")));
    h.svc.on_event(&user("rename it")).await;
    h.svc.on_event(&text("Renamed. Anything else?")).await;
    h.calls_next_step(Step { recap: "Renamed.".into(), ..Default::default() }).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert!(h.published().is_empty());
    assert_eq!(h.svc.last_skip(SID), Some(Skip::RecapOnly));
    assert!(h.fake.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn without_the_tool_an_answer_ending_on_a_question_gets_the_fallbacks_box() {
    let h = harness(fallback_on(), Some(answering("{\"ask\": \"Commit the fix?\", \"replies\": [\"Commit\", \"Not yet\"]}")));
    h.svc.on_event(&user("fix the parser")).await;
    h.svc.on_event(&text("Fixed the parser; tests pass.\n\nShould I commit?")).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    h.settle().await;
    let shown = h.published();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0]["source"], "fallback");
    assert_eq!(shown[0]["recap"], "");
    assert_eq!(shown[0]["replies"], json!(["Commit", "Not yet"]));
    // On the suggestions' model, Antigravity having no one-shot of its own.
    let calls = h.fake.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].model, crate::suggestions::settings::DEFAULT_SUGGESTION_MODEL);
    assert!(calls[0].prompt.contains("Should I commit?"));
}

#[tokio::test]
async fn the_fallback_runs_only_when_it_may() {
    // No question at the end.
    let h = harness(fallback_on(), Some(answering("{\"ask\":\"Go?\",\"replies\":[\"Go\"]}")));
    h.svc.on_event(&user("fix it")).await;
    h.svc.on_event(&text("Fixed it.")).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.svc.last_skip(SID), Some(Skip::NoQuestion));

    // Switched off.
    let h = harness(FallbackSettings { enabled: false, daily_budget_usd: 1.0 }, Some(answering("{\"ask\":\"Go?\",\"replies\":[\"Go\"]}")));
    h.svc.on_event(&user("fix it")).await;
    h.svc.on_event(&text("Go on?")).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Off));

    // A cap of 0.
    let h = harness(FallbackSettings { enabled: true, daily_budget_usd: 0.0 }, Some(answering("{\"ask\":\"Go?\",\"replies\":[\"Go\"]}")));
    h.svc.on_event(&user("fix it")).await;
    h.svc.on_event(&text("Go on?")).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Budget));

    // A turn nobody typed (a schedule).
    let h = harness(fallback_on(), Some(answering("{\"ask\":\"Go?\",\"replies\":[\"Go\"]}")));
    h.svc.on_event(&text("Go on?")).await;
    h.svc.on_event(&ended(Outcome::Done, "schedule")).await;
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Gate(crate::suggestions::gate::Skip::NotAPerson)));

    // No provider can answer.
    let h = harness(fallback_on(), None);
    h.svc.on_event(&user("fix it")).await;
    h.svc.on_event(&text("Go on?")).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    h.settle().await;
    assert_eq!(h.svc.last_skip(SID), Some(Skip::NoProvider));
    assert!(h.published().is_empty());
}

#[tokio::test]
async fn a_fallback_answer_with_no_question_or_a_held_secret_shows_nothing() {
    for answer in ["{}", "{\"ask\": \"Use hunter2?\", \"replies\": [\"Yes\"]}"] {
        let h = harness(fallback_on(), Some(answering(answer)));
        h.svc.on_event(&user("fix it")).await;
        h.svc.on_event(&text("Go on?")).await;
        h.svc.on_event(&ended(Outcome::Done, "ws")).await;
        h.settle().await;
        assert!(h.published().is_empty(), "{answer}");
        assert_eq!(h.svc.last_skip(SID), Some(Skip::Empty));
    }
}

#[tokio::test]
async fn a_renamed_chat_keeps_its_box() {
    let h = harness(fallback_on(), None);
    h.asks_and_answers().await;
    h.svc.on_event(&Lifecycle::Migrated { old_session_id: SID.into(), new_session_id: "s-2".into() }).await;
    h.svc.on_event(&Lifecycle::TurnEnded {
        session_id: "s-2".into(),
        outcome: Outcome::Done,
        final_text: None,
        error: None,
        cancelled_by: None,
        turn_still_running: false,
        origin: Some("ws".into()),
        stop: None,
    })
    .await;
    assert_eq!(h.svc.current("s-2").unwrap().step, boxed());
}

// ---- a box is shown only under an answer the person can read (ppm/191), judged when the turn ends (ppm/315)

fn thinking(t: &str) -> Lifecycle {
    Lifecycle::Stream { session_id: SID.into(), event: json!({"type": "thinking", "content": t}) }
}

fn sub(event: Value) -> Lifecycle {
    let mut event = event;
    event["parentToolUseId"] = json!("agent-1");
    Lifecycle::Stream { session_id: SID.into(), event }
}

async fn run(h: &H, events: &[Lifecycle]) {
    for e in events {
        h.svc.on_event(e).await;
    }
}

/// A harness whose fallback would fill a box if it were asked, so a dropped box also shows that it was not.
fn paid() -> H {
    harness(fallback_on(), Some(answering("{\"ask\":\"Go?\",\"replies\":[\"Go\"]}")))
}

/// Ends the turn and says why there is no box; `None` when the box shows.
async fn end(h: &H) -> Option<Skip> {
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    let shown = h.svc.current(SID);
    assert_eq!(shown.is_some(), h.published().iter().any(|e| e["type"] == "next_step"), "what is shown is what was published");
    assert!(h.fake.calls.lock().unwrap().is_empty(), "the paid fallback never fills in for the tool's box");
    match shown {
        Some(s) => {
            assert_eq!((s.step, s.source), (boxed(), "tool"));
            None
        }
        None => h.svc.last_skip(SID),
    }
}

#[tokio::test]
async fn a_call_before_the_answer_is_held_and_the_box_shows_under_the_answer_written_after_it() {
    // What Claude does: work, thinking, next_step, and only then the answer as text.
    let h = paid();
    run(&h, &[user("draft it"), started(), text("I will read both threads first."), tool("Bash"), thinking("the draft")]).await;
    assert!(!h.calls_next_step(boxed()).await, "nobody has read an answer yet");
    assert!(h.published().is_empty() && h.svc.current(SID).is_none(), "held, not shown");
    run(&h, &[thinking("now write it"), text("Here is the draft: hi Alden. Send it?")]).await;
    assert_eq!(end(&h).await, None);
}

#[tokio::test]
async fn a_box_with_no_answer_in_the_chat_is_never_shown() {
    // The 17/12 case: a line of text, then reads, then only thinking and the box.
    let h = paid();
    run(&h, &[user("draft it"), started(), text("Shall I read the threads?"), tool("Bash"), tool("mcp__slack__conversations_replies"), thinking("the draft")]).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[thinking("the answer, in the wrong place")]).await;
    assert_eq!(end(&h).await, Some(Skip::NoAnswer));
}

#[tokio::test]
async fn an_answer_written_before_the_call_counts_and_so_does_any_text_after_the_last_real_tool() {
    let h = paid();
    run(&h, &[started(), tool("Edit"), text("Fixed the parser. Commit it?")]).await;
    assert!(h.calls_next_step(boxed()).await, "the answer is already in the chat");
    assert_eq!(end(&h).await, None);

    // Text exists, which is all PPM can tell: a line said on the way to the journal passes as the answer.
    let h = paid();
    run(&h, &[started(), tool("Edit"), text("Noting this in the journal."), tool("mcp__ppm-tabs__journal_append")]).await;
    h.calls_next_step(boxed()).await;
    assert_eq!(end(&h).await, None);
}

#[tokio::test]
async fn real_work_after_the_call_drops_the_box_until_it_is_asked_for_again() {
    let h = paid();
    run(&h, &[started()]).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[tool("Bash"), text("Committed it. Anything else?")]).await;
    assert_eq!(end(&h).await, Some(Skip::WorkedAfter), "\"Commit it?\" after it was committed");

    let h = paid();
    run(&h, &[started()]).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[tool("Bash")]).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[text("The tests pass. Commit it?")]).await;
    assert_eq!(end(&h).await, None);
}

#[tokio::test]
async fn the_order_is_the_streams_not_the_calls_arrival() {
    // [Bash, next_step] in one message, the call reaching PPM before the stream's events were read.
    let h = paid();
    run(&h, &[started()]).await;
    h.svc.hold(SID, boxed());
    run(&h, &[tool("Bash"), tool("mcp__ppm-tabs__next_step"), text("Built it. Commit it?")]).await;
    assert_eq!(end(&h).await, None);
}

#[tokio::test]
async fn bookkeeping_after_the_call_or_the_answer_changes_nothing() {
    let books = ["mcp__ppm-tabs__journal_append", "ppm_tabs:memory_write", "mcp__ppm-sessions__ppm_task_update", "report_to_assistant", "mcp__ppm-sessions__send_to_session", "ToolSearch"];
    for book in books {
        let h = paid();
        run(&h, &[started(), tool("Edit"), text("Fixed the parser."), tool(book)]).await;
        h.calls_next_step(boxed()).await;
        assert_eq!(end(&h).await, None, "{book} between the answer and the call");

        let h = paid();
        run(&h, &[started(), tool("Edit")]).await;
        h.calls_next_step(boxed()).await;
        run(&h, &[tool(book), text("Fixed the parser. Commit it?")]).await;
        assert_eq!(end(&h).await, None, "{book} between the call and the answer");
    }
}

#[tokio::test]
async fn a_later_call_replaces_the_box_and_one_with_bad_arguments_drops_it() {
    let h = paid();
    run(&h, &[started()]).await;
    h.calls_next_step(Step { ask: Some("Old question?".into()), ..boxed() }).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[text("Commit it?")]).await;
    assert_eq!(end(&h).await, None, "the last one is shown");

    let h = paid();
    run(&h, &[started()]).await;
    h.calls_next_step(boxed()).await;
    h.calls_next_step(Step { recap: "Nothing left.".into(), ..Default::default() }).await;
    run(&h, &[text("All done?")]).await;
    assert_eq!(end(&h).await, Some(Skip::RecapOnly));

    // next_step, Bash, next_step with arguments it refuses, text: the old box must not stand in for the refused one.
    let h = harness(fallback_on(), None);
    run(&h, &[started()]).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[tool("Bash"), tool("mcp__ppm-tabs__next_step")]).await;
    let refused = answer(&h.svc, json!({"recap": "r", "ask": "New question?"}));
    assert!(refused.starts_with("Not shown: ask needs one to three replies"), "{refused}");
    run(&h, &[text("Done.")]).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert!(h.published().is_empty(), "{:?}", h.published());
}

#[tokio::test]
async fn a_subagents_call_words_and_work_are_not_the_turns() {
    let sub_call = || sub(json!({"type": "tool_use", "tool": "mcp__ppm-tabs__next_step"}));
    // Only a subagent called: the HTTP call names the chat, so its box was held all the same.
    let h = paid();
    run(&h, &[started(), tool("Agent"), sub_call()]).await;
    h.svc.hold(SID, boxed());
    run(&h, &[text("Summary of what the subagent found.")]).await;
    assert_eq!(end(&h).await, Some(Skip::NotAsked));

    // It replaced the turn's own.
    let h = paid();
    run(&h, &[started()]).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[sub_call()]).await;
    h.svc.hold(SID, Step { ask: Some("The subagent's?".into()), ..boxed() });
    run(&h, &[text("Summary.")]).await;
    assert_eq!(end(&h).await, Some(Skip::NotAsked));

    // Its words are no answer, nor are blanks; its tools are not work after the call.
    let h = paid();
    run(&h, &[started()]).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[text("\n  "), sub(json!({"type": "text", "content": "the subagent's report"}))]).await;
    assert_eq!(end(&h).await, Some(Skip::NoAnswer));
    let h = paid();
    run(&h, &[started()]).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[text("Commit it?"), sub(json!({"type": "tool_use", "tool": "Bash"}))]).await;
    assert_eq!(end(&h).await, None);
}

#[tokio::test]
async fn a_message_typed_into_the_turn_makes_the_box_and_the_words_above_it_old() {
    let h = harness(fallback_on(), None);
    run(&h, &[started(), text("Fixed the parser.")]).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[user("wait, one more thing"), text("Sure.")]).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert!(h.published().is_empty());

    let h = paid();
    run(&h, &[started(), text("Fixed the parser."), user("also the lexer")]).await;
    assert!(!h.calls_next_step(boxed()).await, "the words above the new message do not answer it");
    assert_eq!(end(&h).await, Some(Skip::NoAnswer));

    let h = paid();
    run(&h, &[started(), user("also the lexer")]).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[text("Both fixed. Commit it?")]).await;
    assert_eq!(end(&h).await, None);
}

#[tokio::test]
async fn a_turn_nobody_saw_start_is_judged_on_what_was_seen() {
    let h = paid();
    run(&h, &[tool("Bash")]).await;
    h.calls_next_step(boxed()).await;
    run(&h, &[text("Built it. Commit it?")]).await;
    assert_eq!(end(&h).await, None);

    let h = paid();
    h.svc.hold(SID, boxed());
    assert_eq!(end(&h).await, Some(Skip::NotAsked), "nothing seen, nothing shown");
}

#[tokio::test]
async fn one_turns_words_and_call_never_count_for_the_next() {
    let h = paid();
    run(&h, &[started()]).await;
    h.asks_and_answers().await;
    assert_eq!(end(&h).await, None);
    // The next turn's start was not seen; a call of a subagent's, or nothing written, must not lean on the last turn.
    h.svc.hold(SID, boxed());
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.svc.last_skip(SID), Some(Skip::NotAsked));
    // Words that come late, after the end, are not the new turn's.
    run(&h, &[text("late words"), started()]).await;
    assert!(!h.calls_next_step(boxed()).await);
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.svc.last_skip(SID), Some(Skip::NoAnswer));
    run(&h, &[text("late words"), user("next")]).await;
    assert!(!h.calls_next_step(boxed()).await);
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.svc.last_skip(SID), Some(Skip::NoAnswer));
}

#[tokio::test]
async fn lost_events_drop_the_box_held_and_a_later_call_is_judged_on_what_followed() {
    let h = harness(fallback_on(), None);
    run(&h, &[started()]).await;
    h.calls_next_step(boxed()).await;
    h.svc.lagged(); // a Bash call may have been among them
    run(&h, &[text("Committed it.")]).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert!(h.published().is_empty());

    // The call itself was lost: it was held after the loss was noticed.
    let h = paid();
    run(&h, &[started()]).await;
    h.svc.lagged();
    h.svc.hold(SID, boxed());
    run(&h, &[text("Commit it?")]).await;
    assert_eq!(end(&h).await, Some(Skip::NotAsked));

    let h = paid();
    run(&h, &[started(), text("Early words.")]).await;
    h.svc.lagged();
    h.calls_next_step(boxed()).await;
    assert_eq!(end(&h).await, Some(Skip::NoAnswer), "the early words may be from before some work");
    assert!(include_str!("live.rs").contains("svc.lagged();"), "the reader reports a loss");
}

#[tokio::test]
async fn a_chat_renamed_in_its_first_turn_keeps_the_box_and_what_the_turn_did() {
    let rename = || Lifecycle::Migrated { old_session_id: SID.into(), new_session_id: "s-2".into() };
    let end_new = || {
        let Lifecycle::TurnEnded { outcome, final_text, error, cancelled_by, turn_still_running, origin, stop, .. } = ended(Outcome::Done, "ws") else { unreachable!() };
        Lifecycle::TurnEnded { session_id: "s-2".into(), outcome, final_text, error, cancelled_by, turn_still_running, origin, stop }
    };
    let h = paid();
    run(&h, &[started()]).await;
    h.asks_and_answers().await;
    run(&h, &[rename(), end_new()]).await;
    assert_eq!(h.svc.current("s-2").unwrap().step, boxed());

    let h = paid();
    run(&h, &[started()]).await;
    h.asks_and_answers().await;
    run(&h, &[tool("Bash"), rename(), end_new()]).await;
    assert!(h.published().is_empty());
    assert_eq!(h.svc.last_skip("s-2"), Some(Skip::WorkedAfter));
}

// ---- what the AI is told

/// The tool's answer to a call, as text.
fn answer(svc: &Service, args: Value) -> String {
    crate::tab_tools::next_step::answer(Some(svc), SID, &args)["content"][0]["text"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn the_ai_is_told_whether_the_person_can_read_its_answer_and_what_drops_the_box() {
    let args = || json!({"recap": "Drafted it.", "ask": "Send it?", "replies": ["Send"]});
    let h = harness(fallback_on(), None);
    run(&h, &[started(), tool("Bash"), thinking("the draft")]).await;
    let unread = answer(&h.svc, args());
    for part in ["Held, not shown yet", "has not seen your answer", "thinking is not shown", "as normal text", "exact text"] {
        assert!(unread.contains(part), "{part}: {unread}");
    }
    run(&h, &[text("Here is the draft.")]).await;
    let read = answer(&h.svc, args());
    assert!(read.starts_with("Held: PPM shows it under your answer") && read.contains("without repeating it"), "{read}");
    let guide = crate::chat::shared_context::provider::NEXT_STEP_GUIDE;
    let tools: Value = serde_json::from_str(include_str!("../tab_tools/tools.json")).unwrap();
    let about = tools.as_array().unwrap().iter().find(|t| t["name"] == TOOL).unwrap()["description"].as_str().unwrap();
    for told in [&unread, &read, guide, about] {
        assert!(told.contains("after that work"), "work after the call drops the box: {told}");
        assert!(!told.starts_with("Not shown"), "nothing was refused");
        assert!(!told.contains("refused"), "{told}");
    }
    assert!(guide.contains("last tool call, then end the turn") && about.contains("last tool call of a turn"));
}

// ---- the tool names each provider really emits (ppm/191, the gate's review)

/// What a Codex `item/started` of an MCP call emits on this branch: `tool: "MCP"`, the real name in `input.tool`
/// (`chat/codex_events.rs`; the `<server>:<tool>` name of ppm/255 comes with wave 5, and `answer_gate::called_tool` with it).
fn codex_mcp(server: &str, tool: &str) -> Lifecycle {
    let item = json!({"id": format!("i-{tool}"), "type": "mcpToolCall", "server": server, "tool": tool, "arguments": {}});
    let event = crate::chat::codex_events::item_event("item/started", &item).expect("a tool_use event");
    assert_eq!(event["tool"], "MCP");
    Lifecycle::Stream { session_id: SID.into(), event }
}

fn codex_command(command: &str) -> Lifecycle {
    let item = json!({"id": "i-cmd", "type": "commandExecution", "command": command});
    Lifecycle::Stream { session_id: SID.into(), event: crate::chat::codex_events::item_event("item/started", &item).unwrap() }
}

/// What Antigravity's ACP stream emits for a tool call, through its own mapper.
fn agy(call: Value) -> Lifecycle {
    let mut update = json!({"sessionUpdate": "tool_call", "toolCallId": "c-1"});
    for (k, v) in call.as_object().unwrap() {
        update[k] = v.clone();
    }
    let mut state = crate::antigravity::acp::AcpToolState::default();
    let mut events = crate::antigravity::acp::map_acp_update(&update, &mut state);
    assert_eq!(events.len(), 1);
    Lifecycle::Stream { session_id: SID.into(), event: events.remove(0) }
}

/// Runs a turn's events with the box held, and ends it.
async fn judged(events: Vec<Lifecycle>) -> Option<Skip> {
    let h = paid();
    run(&h, &[started()]).await;
    h.svc.hold(SID, boxed());
    run(&h, &events).await;
    end(&h).await
}

#[tokio::test]
async fn codex_calls_are_read_by_their_own_names() {
    let own = || codex_mcp("ppm_tabs", "next_step");
    assert_eq!(judged(vec![codex_command("cargo build"), text("Built it."), codex_mcp("ppm_tabs", "journal_append"), own()]).await, None);
    assert_eq!(judged(vec![codex_command("cargo build"), own(), text("Built it.")]).await, None);
    for (server, tool) in [("slack", "conversations_history"), ("ppm_tabs", "memory_read"), ("ppm_tabs", "journal_read"), ("ppm_sessions", "session_status")] {
        assert_eq!(judged(vec![text("Early words."), codex_mcp(server, tool), own()]).await, Some(Skip::NoAnswer), "{server}:{tool} reads something the answer must report");
        assert_eq!(judged(vec![own(), codex_mcp(server, tool), text("Here it is.")]).await, Some(Skip::WorkedAfter), "{server}:{tool}");
        assert_eq!(judged(vec![text("Early words."), codex_mcp(server, tool), own(), text("Here is the draft: …")]).await, None);
    }
    // An MCP call with no name is a real tool.
    let item = json!({"id": "i-nameless", "type": "mcpToolCall", "server": "ppm_tabs", "arguments": {}});
    let event = crate::chat::codex_events::item_event("item/started", &item).expect("a tool_use event");
    assert_eq!(judged(vec![text("Done."), Lifecycle::Stream { session_id: SID.into(), event }, own()]).await, Some(Skip::NoAnswer));
}

#[tokio::test]
async fn antigravity_names_are_read_in_both_shapes() {
    // `mcp_<server>_<tool>` directly.
    let direct = |tool: &str| agy(json!({"name": format!("mcp_ppm-tabs_{tool}"), "args": {}}));
    let ls = || agy(json!({"name": "run_command", "args": {"CommandLine": "ls"}}));
    assert_eq!(judged(vec![ls(), text("Listed."), direct("journal_append"), direct("next_step")]).await, None);
    assert_eq!(judged(vec![direct("next_step"), ls(), text("Listed.")]).await, Some(Skip::WorkedAfter));

    // `call_mcp_tool` with the server and tool as JSON strings.
    let wrapped = |tool: &str| agy(json!({"name": "call_mcp_tool", "args": {"ServerName": "\"ppm-tabs\"", "ToolName": format!("\"{tool}\""), "Arguments": "{}"}}));
    assert_eq!(judged(vec![text("Early words."), wrapped("memory_read"), wrapped("next_step")]).await, Some(Skip::NoAnswer));
    assert_eq!(judged(vec![wrapped("next_step"), wrapped("journal_append"), text("Here is the answer.")]).await, None);

    // Unknown or unnamed tools count as real work, except this box's own call under any name.
    let odd = || agy(json!({"name": "mcp_some-server_next_step", "args": {}}));
    assert_eq!(judged(vec![text("Early words."), agy(json!({"title": "Edit the file"})), odd()]).await, Some(Skip::NoAnswer));
    assert_eq!(judged(vec![odd(), text("Now the answer.")]).await, None);
}
