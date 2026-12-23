//! The next-step box: the tool's checks, the fallback's prompt and answer, and the service's rules, event by event.
use super::prompt::{build_prompt, parse_answer};
use super::service::{FallbackSource, Service, Skip};
use super::*;
use crate::assistant::telegram::ports::{BoxFut, Lifecycle, Outcome};
use crate::suggestions::budget::{Budget, MemoryStore};
use crate::suggestions::pricing::ModelOption;
use crate::suggestions::prompt::Exchange;
use crate::suggestions::service::{Deps, LiveFacts};
use crate::suggestions::target::{OneShotError, OneShotInput, OneShotResult, Provider};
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
    assert_eq!(crate::suggestions::utf16_len(label), 24);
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

type Answer = Arc<dyn Fn(OneShotInput) -> BoxFut<Result<OneShotResult, OneShotError>> + Send + Sync>;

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
        Box::pin(async { Ok(vec![]) })
    }
}

struct Fake {
    live: Mutex<LiveFacts>,
    claude: Option<Answer>,
    calls: Arc<Mutex<Vec<OneShotInput>>>,
    published: Mutex<Vec<Value>>,
    n: AtomicUsize,
}

impl Deps for Fake {
    fn settings(&self) -> BoxFut<crate::suggestions::Settings> {
        Box::pin(async { crate::suggestions::Settings::default() })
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
        // Antigravity and the rest have no one-shot.
        (id == "claude").then(|| Arc::new(FakeProvider { id: "claude", answer: self.claude.clone(), calls: self.calls.clone() }) as Arc<dyn Provider>)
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
    fn now(&self) -> i64 {
        jiff::civil::date(2026, 12, 15).at(10, 0, 0, 0).to_zoned(jiff::tz::TimeZone::system()).unwrap().timestamp().as_millisecond()
    }
    fn new_id(&self) -> String {
        format!("ns-{}", self.n.fetch_add(1, Ordering::SeqCst) + 1)
    }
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
        live: Mutex::new(LiveFacts { turn_id: Some("t1".into()), provider_id: Some("antigravity".into()), ..Default::default() }),
        claude,
        calls: Arc::default(),
        published: Mutex::default(),
        n: AtomicUsize::new(0),
    });
    let source: FallbackSource = Arc::new(move || {
        let f = fallback.clone();
        Box::pin(async move { f })
    });
    let budget = Budget::new(Box::new(MemoryStore::default()), fake.now());
    H { svc: Service::new(fake.clone(), source, budget), fake }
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

fn boxed() -> Step {
    Step { recap: "Fixed the parser.".into(), ask: Some("Commit it?".into()), replies: vec!["Commit".into(), "Not yet".into()] }
}

impl H {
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
    h.svc.record(SID, boxed());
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
    h.svc.record(SID, boxed());
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    h.svc.on_event(&user("Commit")).await;
    assert_eq!(h.published()[1], json!({"type": "next_step_cleared", "sessionId": SID, "id": "ns-1"}));
    assert!(h.svc.current(SID).is_none());

    // A box asked for before words typed into the running turn is out of date.
    h.svc.record(SID, boxed());
    h.svc.on_event(&user("wait, one more thing")).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.published().len(), 2);

    h.svc.record(SID, boxed());
    h.svc.on_event(&started()).await;
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.published().len(), 2, "a new turn drops what the last one asked for");
}

#[tokio::test]
async fn a_stopped_or_failed_turn_shows_nothing() {
    for outcome in [Outcome::Stopped, Outcome::Failed] {
        let h = harness(fallback_on(), Some(answering("{\"ask\":\"Go?\",\"replies\":[\"Go\"]}")));
        h.svc.record(SID, boxed());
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
    h.svc.record(SID, Step { recap: "Renamed.".into(), ..Default::default() });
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
    assert_eq!(calls[0].model, crate::suggestions::DEFAULT_SUGGESTION_MODEL);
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
    assert_eq!(h.svc.last_skip(SID), Some(Skip::Gate(crate::suggestions::Skip::NotAPerson)));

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
    h.svc.record(SID, boxed());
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

// ---- the answer must be in the chat before a box points at it (ppm/191)

fn tool(name: &str) -> Lifecycle {
    Lifecycle::Stream { session_id: SID.into(), event: json!({"type": "tool_use", "tool": name, "toolUseId": "t"}) }
}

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

#[tokio::test]
async fn a_box_is_refused_when_the_turn_wrote_nothing_after_its_last_tool_call() {
    // The 17/12 case: a line of text, then Jira and Slack reads, then only thinking, then the box.
    let h = harness(fallback_on(), None);
    run(&h, &[started(), text("Em đọc lại 2 thread và ticket trước khi soạn tin."), tool("Bash"), tool("mcp__slack__conversations_replies"), thinking("soạn nháp…")]).await;
    let err = h.svc.accept(SID, boxed()).unwrap_err();
    assert!(err.contains("Write your full answer now as normal text"), "{err}");
    // ppm/280: the AI must not call it a PPM failure or point the person at a draft they never saw.
    for part in ["This is not a PPM error", "The user has not seen your answer", "before a compaction", "exact text", "never write \"above\"", "call next_step again"] {
        assert!(err.contains(part), "{part}: {err}");
    }
    // The web draws this one refusal as a gray line, finding it by how it opens (`tab_tools/next_step.rs` adds "Not shown: ").
    let marker = "Not shown: your turn has no answer text after its last tool call";
    assert!(format!("Not shown: {err}.").starts_with(marker), "{err}");
    assert!(include_str!("../../../src/shared/next-step.ts").contains(&format!("\"{marker}\"")), "the web looks for other words");
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert!(h.published().is_empty(), "a refused box is never shown");
    assert!(h.svc.current(SID).is_none());
}

#[tokio::test]
async fn the_refusal_is_the_tool_answer_and_the_second_call_after_writing_goes_through() {
    let h = harness(fallback_on(), None);
    run(&h, &[started(), tool("Bash")]).await;
    assert!(h.svc.accept(SID, boxed()).is_err());
    run(&h, &[text("Đây là bản nháp: …")]).await;
    h.svc.accept(SID, boxed()).unwrap();
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.published()[0]["ask"], "Commit it?");
}

#[tokio::test]
async fn a_normal_turn_keeps_its_box_when_bookkeeping_tools_come_after_the_answer() {
    // tool → text → journal_append / memory_write / task update / report → next_step, in each provider's tool names.
    let h = harness(fallback_on(), None);
    run(
        &h,
        &[
            started(),
            tool("Edit"),
            text("Fixed the parser."),
            tool("mcp__ppm-tabs__journal_append"),
            tool("ppm_tabs:memory_write"),
            tool("mcp__ppm-sessions__ppm_task_update"),
            tool("report_to_assistant"),
            tool("ToolSearch"),
            tool("mcp__ppm-tabs__next_step"),
        ],
    )
    .await;
    h.svc.accept(SID, boxed()).unwrap();
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.published()[0]["type"], "next_step");
}

#[tokio::test]
async fn a_turn_of_text_only_keeps_its_box() {
    let h = harness(fallback_on(), None);
    run(&h, &[started(), thinking("hm"), text("Done."), tool("next_step")]).await;
    h.svc.accept(SID, boxed()).unwrap();
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert_eq!(h.published()[0]["type"], "next_step");
}

#[tokio::test]
async fn a_turn_of_only_thinking_is_refused_and_a_real_tool_after_the_answer_makes_it_stale() {
    let h = harness(fallback_on(), None);
    run(&h, &[started(), thinking("the answer, in the wrong place")]).await;
    assert!(h.svc.accept(SID, boxed()).is_err());
    run(&h, &[text("Here is the draft."), tool("Bash")]).await;
    assert!(h.svc.accept(SID, boxed()).is_err(), "a build run after the answer is something the answer does not report");
}

#[tokio::test]
async fn whitespace_and_a_subagents_words_are_not_the_answer() {
    let h = harness(fallback_on(), None);
    run(&h, &[started(), tool("Agent"), text("\n  "), sub(json!({"type": "text", "content": "the subagent's report"}))]).await;
    assert!(h.svc.accept(SID, boxed()).is_err());
    // A subagent's own tool calls do not reset the turn's answer either.
    run(&h, &[text("Summary of what the subagent found."), sub(json!({"type": "tool_use", "tool": "Bash"}))]).await;
    h.svc.accept(SID, boxed()).unwrap();
}

#[tokio::test]
async fn a_recap_alone_needs_no_answer_and_a_turn_nobody_saw_start_is_not_judged() {
    let h = harness(fallback_on(), None);
    run(&h, &[started(), tool("Bash")]).await;
    h.svc.accept(SID, Step { recap: "Renamed the helper.".into(), ask: None, replies: vec![] }).unwrap();

    // No turn_started seen (the service came up mid-turn, or the turn is internal): fail open.
    let h = harness(fallback_on(), None);
    run(&h, &[tool("Bash")]).await;
    h.svc.accept(SID, boxed()).unwrap();
}

#[tokio::test]
async fn a_new_turn_starts_unanswered_and_the_end_of_a_turn_forgets_it() {
    let h = harness(fallback_on(), None);
    run(&h, &[started(), text("First turn answer.")]).await;
    h.svc.accept(SID, boxed()).unwrap();
    h.svc.on_event(&ended(Outcome::Done, "ws")).await;
    assert!(h.svc.answered(SID), "after the turn ended nothing is judged");
    run(&h, &[started()]).await;
    assert!(!h.svc.answered(SID), "the last turn's words are not this turn's answer");
}

#[tokio::test]
async fn a_rename_keeps_the_turns_state() {
    let h = harness(fallback_on(), None);
    run(&h, &[started(), tool("Bash")]).await;
    h.svc.on_event(&Lifecycle::Migrated { old_session_id: SID.into(), new_session_id: "s-2".into() }).await;
    assert!(!h.svc.answered("s-2"));
    assert!(h.svc.answered(SID));
}

// ---- the tool names each provider really emits (ppm/191, the gate's review)

/// What a Codex `item/started` of an MCP call emits: `tool: "<server>:<tool>"`.
fn codex_mcp(server: &str, tool: &str) -> Lifecycle {
    let item = json!({"id": format!("i-{tool}"), "type": "mcpToolCall", "server": server, "tool": tool, "arguments": {}});
    let event = crate::chat::codex_events::item_event("item/started", &item).expect("a tool_use event");
    assert_eq!(event["tool"], format!("{server}:{tool}"));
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

#[tokio::test]
async fn codex_keeps_the_answer_over_journal_append_and_the_boxs_own_call_and_a_slack_read_makes_it_stale() {
    let h = harness(fallback_on(), None);
    run(&h, &[started(), codex_command("cargo build"), text("Built it."), codex_mcp("ppm_tabs", "journal_append"), codex_mcp("ppm_tabs", "next_step")]).await;
    h.svc.accept(SID, boxed()).unwrap();

    // The 17/12 shape on Codex: reads after the text make it stale, and so does a reader of PPM's own.
    for (server, tool) in [("slack", "conversations_history"), ("ppm_tabs", "memory_read"), ("ppm_tabs", "journal_read"), ("ppm_sessions", "session_status")] {
        let h = harness(fallback_on(), None);
        run(&h, &[started(), text("Early words."), codex_mcp(server, tool), codex_mcp("ppm_tabs", "next_step")]).await;
        assert!(h.svc.accept(SID, boxed()).is_err(), "{server}:{tool} reads something the answer must report");
        run(&h, &[text("Here is the draft: …")]).await;
        // The retry: the call's own tool_use event comes again, and the new text still counts.
        run(&h, &[codex_mcp("ppm_tabs", "next_step")]).await;
        h.svc.accept(SID, boxed()).unwrap_or_else(|e| panic!("retry after {server}:{tool}: {e}"));
    }
}

#[tokio::test]
async fn a_codex_mcp_call_with_no_name_is_a_real_tool() {
    let h = harness(fallback_on(), None);
    let item = json!({"id": "i-nameless", "type": "mcpToolCall", "server": "ppm_tabs", "arguments": {}});
    let event = crate::chat::codex_events::item_event("item/started", &item).expect("a tool_use event");
    let nameless = Lifecycle::Stream { session_id: SID.into(), event };
    run(&h, &[started(), text("Done."), nameless]).await;
    assert!(h.svc.accept(SID, boxed()).is_err());
}

#[tokio::test]
async fn antigravity_names_are_read_in_both_shapes() {
    // `mcp_<server>_<tool>` directly.
    let h = harness(fallback_on(), None);
    run(&h, &[started(), agy(json!({"name": "run_command", "args": {"CommandLine": "ls"}})), text("Listed."), agy(json!({"name": "mcp_ppm-tabs_journal_append", "args": {}})), agy(json!({"name": "mcp_ppm-tabs_next_step", "args": {}}))]).await;
    h.svc.accept(SID, boxed()).unwrap();

    // `call_mcp_tool` with the server and tool as JSON strings.
    let h = harness(fallback_on(), None);
    let wrapped = |tool: &str| agy(json!({"name": "call_mcp_tool", "args": {"ServerName": "\"ppm-tabs\"", "ToolName": format!("\"{tool}\""), "Arguments": "{}"}}));
    run(&h, &[started(), text("Early words."), wrapped("memory_read"), wrapped("next_step")]).await;
    assert!(h.svc.accept(SID, boxed()).is_err(), "memory_read reads something the answer must report");
    run(&h, &[text("Here is the answer.")]).await;
    run(&h, &[wrapped("journal_append"), wrapped("next_step")]).await;
    h.svc.accept(SID, boxed()).unwrap();

    // Unknown or unnamed tools count as real work, except this box's own call under any name.
    let h = harness(fallback_on(), None);
    run(&h, &[started(), text("Early words."), agy(json!({"title": "Edit the file"})), agy(json!({"name": "mcp_some-server_next_step", "args": {}}))]).await;
    assert!(h.svc.accept(SID, boxed()).is_err());
    run(&h, &[text("Now the answer."), agy(json!({"name": "mcp_some-server_next_step", "args": {}}))]).await;
    h.svc.accept(SID, boxed()).unwrap();
}
