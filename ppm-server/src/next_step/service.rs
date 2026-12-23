//! The next-step box per chat. Listens to the chat lifecycle like the next-message suggestions do, and reuses their
//! parts: the exchange buffer, the gate, the provider pick, the one-shot and the scrubber.
//!
//! - `next_step` called during a turn → [`Service::record`] keeps it as the turn's box; it is shown when the turn ends
//!   cleanly (done, not cancelled, nothing still running), whoever started the turn.
//! - A turn that ended without the call, on a question, a turn a person typed and nothing else waiting on them (the
//!   suggestions' gate) → the fallback one-shot fills the box, within its own daily cap.
//! - A person's message, a new turn or a rename moves or withdraws it.
use super::answer_gate::AnswerGate;
use super::prompt::{build_prompt, parse_answer, SYSTEM_PROMPT};
use super::{ends_with_question, FallbackSettings, Step};
use crate::assistant::telegram::ports::{BoxFut, Lifecycle, Outcome};
use crate::suggestions::budget::Budget;
use crate::suggestions::buffer::{Buffer, ClosedTurn};
use crate::suggestions::gate::{gate, GateInput};
use crate::suggestions::prompt::{sensitive_topic, Exchange};
use crate::suggestions::service::Deps;
use crate::suggestions::target::{pick, OneShotInput, Targets};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch};

pub(crate) const ONE_SHOT_TIMEOUT_MS: u64 = 20_000;

/// What the AI is told when it asks for a box before writing its answer. The web finds this refusal by how it opens
/// (`NEXT_STEP_NO_ANSWER`, `src/shared/next-step.ts`), and so do chats saved before the rest was reworded.
const ANSWER_FIRST: &str = "your turn has no answer text after its last tool call. This is not a PPM error: do not tell the user the box is broken. The user has not seen your answer, and may never have seen a draft you remember: what was only in your thinking, or from before a compaction, may not have been shown. Write your full answer now as normal text, with the exact text of any draft, message or command your question refers to (never write \"above\" in its place), then call next_step again";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Shown {
    pub id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub step: Step,
    /// `tool` or `fallback`.
    pub source: &'static str,
}

impl Shown {
    /// The `next_step` event a browser gets, and the greeting's `nextStep`.
    pub(crate) fn to_json(&self) -> Value {
        let mut v = json!({"id": self.id, "recap": self.step.recap, "ask": self.step.ask, "replies": self.step.replies, "source": self.source});
        if let Some(turn) = &self.turn_id {
            v["turnId"] = json!(turn);
        }
        v
    }
}

/// For in-server listeners (Telegram).
#[derive(Clone, Debug)]
pub(crate) enum News {
    Shown(Shown),
    Cleared { session_id: String, id: String },
}

/// Why a turn got no box, for the log and the tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Skip {
    NotDone,
    RecapOnly,
    Off,
    Gate(crate::suggestions::Skip),
    NoQuestion,
    Budget,
    Memory,
    NoProvider,
    Superseded,
    Empty,
    Error,
}

pub(crate) type FallbackSource = Arc<dyn Fn() -> BoxFut<FallbackSettings> + Send + Sync>;

struct Inner {
    buffer: Buffer,
    budget: Budget,
    targets: Targets,
    /// The box the running turn's AI asked for.
    pending: HashMap<String, Step>,
    shown: HashMap<String, Shown>,
    inflight: HashMap<String, watch::Sender<bool>>,
    last_skip: HashMap<String, Skip>,
    enabled_cache: Option<(i64, bool)>,
    /// Whether each running turn has written its answer since its last real tool call (`answer_gate.rs`).
    gate: AnswerGate,
}

pub(crate) struct Service {
    deps: Arc<dyn Deps>,
    fallback: FallbackSource,
    inner: Mutex<Inner>,
    news: broadcast::Sender<News>,
}

impl Service {
    pub(crate) fn new(deps: Arc<dyn Deps>, fallback: FallbackSource, budget: Budget) -> Arc<Self> {
        Arc::new(Service {
            deps,
            fallback,
            inner: Mutex::new(Inner {
                buffer: Buffer::new(),
                budget,
                targets: Targets::default(),
                pending: HashMap::new(),
                shown: HashMap::new(),
                inflight: HashMap::new(),
                last_skip: HashMap::new(),
                enabled_cache: None,
                gate: AnswerGate::default(),
            }),
            news: broadcast::channel(64).0,
        })
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<News> {
        self.news.subscribe()
    }

    pub(crate) fn current(&self, session_id: &str) -> Option<Shown> {
        self.inner.lock().unwrap().shown.get(session_id).cloned()
    }

    #[cfg(test)]
    pub(crate) fn last_skip(&self, session_id: &str) -> Option<Skip> {
        self.inner.lock().unwrap().last_skip.get(session_id).copied()
    }

    /// The chat's AI called `next_step`: the running turn's box, shown when the turn ends. A later call replaces it.
    pub(crate) fn record(&self, session_id: &str, step: Step) {
        self.inner.lock().unwrap().pending.insert(session_id.to_owned(), step);
    }

    /// Whether the running turn has put its answer into the chat as text since its last real tool call. `false` means a
    /// box would point at words nobody wrote; a turn this service did not see start counts as answered.
    pub(crate) fn answered(&self, session_id: &str) -> bool {
        self.inner.lock().unwrap().gate.answered(session_id)
    }

    /// The chat's AI called `next_step`: the box it asked for, or the reason it is refused so the AI can fix it and call
    /// again. A box needs the turn's answer in the chat first; a recap alone draws nothing and needs no answer.
    pub(crate) fn accept(&self, session_id: &str, step: Step) -> Result<(), String> {
        if step.has_box() && !self.answered(session_id) {
            log_warn!("next-step", "session={session_id} box refused: no answer text since the turn's last tool call");
            return Err(ANSWER_FIRST.to_owned());
        }
        self.record(session_id, step);
        Ok(())
    }

    fn skip(&self, session_id: &str, reason: Skip) {
        self.inner.lock().unwrap().last_skip.insert(session_id.to_owned(), reason);
        log_debug!("next-step", "session={session_id} no box: {reason:?}");
    }

    /// Whether the fallback is on, read at most once a second: `Stream` comes per streamed chunk.
    async fn fallback_on(&self) -> bool {
        let now = self.deps.now();
        if let Some((at, on)) = self.inner.lock().unwrap().enabled_cache {
            if now - at <= 1000 {
                return on;
            }
        }
        let on = (self.fallback)().await.enabled;
        self.inner.lock().unwrap().enabled_cache = Some((now, on));
        on
    }

    pub(crate) async fn on_event(self: &Arc<Self>, event: &Lifecycle) {
        match event {
            Lifecycle::UserMessage { session_id, text, trace_origin, .. } => {
                if self.fallback_on().await {
                    let now = self.deps.now();
                    self.inner.lock().unwrap().buffer.user_message(session_id, text, trace_origin.is_some(), now);
                }
                // Words typed into a running turn make a box asked for before them out of date.
                self.inner.lock().unwrap().pending.remove(session_id);
                self.withdraw(session_id);
            }
            Lifecycle::Stream { session_id, event } => {
                self.inner.lock().unwrap().gate.event(session_id, event);
                if self.fallback_on().await {
                    let now = self.deps.now();
                    self.inner.lock().unwrap().buffer.stream_event(session_id, event, now);
                }
                if event["type"] == "turn_started" {
                    self.inner.lock().unwrap().pending.remove(session_id);
                    self.withdraw(session_id);
                }
            }
            Lifecycle::TurnEnded { session_id, outcome, cancelled_by, turn_still_running, origin, .. } => {
                if !*turn_still_running {
                    self.inner.lock().unwrap().gate.turn_ended(session_id);
                    self.turn_ended(session_id, outcome.clone(), cancelled_by.is_some(), origin.clone()).await;
                }
            }
            Lifecycle::Migrated { old_session_id, new_session_id } => self.renamed(old_session_id, new_session_id),
            _ => {}
        }
    }

    async fn turn_ended(self: &Arc<Self>, sid: &str, outcome: Outcome, cancelled: bool, origin: Option<String>) {
        let fallback = (self.fallback)().await;
        let now = self.deps.now();
        let (pending, closed) = {
            let mut inner = self.inner.lock().unwrap();
            inner.enabled_cache = Some((now, fallback.enabled));
            inner.buffer.forget_idle(now, false);
            let closed = inner.buffer.close_turn(sid, now);
            (inner.pending.remove(sid), closed)
        };
        let live = self.deps.live_state(sid);
        let running = live.as_ref().is_some_and(|l| l.running);
        if cancelled || outcome != Outcome::Done || running {
            return self.skip(sid, Skip::NotDone);
        }
        let turn_id = live.as_ref().and_then(|l| l.turn_id.clone());
        if let Some(step) = pending {
            // The AI said what it wanted: a recap alone means nothing waits on the person, so no fallback either.
            if !step.has_box() {
                return self.skip(sid, Skip::RecapOnly);
            }
            return self.show(sid, turn_id, step, "tool");
        }
        if !fallback.enabled {
            return self.skip(sid, Skip::Off);
        }
        let (plan_mode, design) = self.deps.session_facts(sid).await;
        let verdict = gate(&GateInput {
            enabled: true,
            outcome,
            cancelled,
            turn_still_running: false,
            running,
            card: live.as_ref().is_some_and(|l| l.card),
            queued_cards: live.as_ref().map_or(0, |l| l.queued_cards),
            background_work: self.deps.has_background_work(sid),
            turn_origin: origin,
            machine_sent: closed.machine_sent,
            plan_mode,
            design,
            used_vault: closed.used_vault,
            sensitive: sensitive_topic(&closed.exchanges),
            has_context: !closed.exchanges.is_empty(),
        });
        if let Err(reason) = verdict {
            return self.skip(sid, Skip::Gate(reason));
        }
        if !closed.exchanges.last().is_some_and(|e| ends_with_question(&e.assistant)) {
            return self.skip(sid, Skip::NoQuestion);
        }
        if !self.inner.lock().unwrap().budget.can_spend(fallback.daily_budget_usd, now) {
            return self.skip(sid, Skip::Budget);
        }
        let chat_provider = live.as_ref().and_then(|l| l.provider_id.clone()).unwrap_or_default();
        self.run_fallback(sid, turn_id, chat_provider, closed);
    }

    fn run_fallback(self: &Arc<Self>, sid: &str, turn_id: Option<String>, chat_provider: String, closed: ClosedTurn) {
        let (abort, aborted) = watch::channel(false);
        if let Some(old) = self.inner.lock().unwrap().inflight.insert(sid.to_owned(), abort.clone()) {
            let _ = old.send(true);
        }
        let (me, sid) = (self.clone(), sid.to_owned());
        tokio::spawn(async move {
            if let Err(e) = me.one_shot(&sid, turn_id, &chat_provider, closed, aborted).await {
                log_warn!("next-step", "session={sid} fallback failed: {e}");
                me.skip(&sid, Skip::Error);
            }
            let mut inner = me.inner.lock().unwrap();
            if inner.inflight.get(&sid).is_some_and(|tx| tx.same_channel(&abort)) {
                inner.inflight.remove(&sid);
            }
        });
    }

    async fn one_shot(
        self: &Arc<Self>,
        sid: &str,
        turn_id: Option<String>,
        chat_provider: &str,
        closed: ClosedTurn,
        aborted: watch::Receiver<bool>,
    ) -> Result<(), String> {
        let is_aborted = || *aborted.borrow();
        if self.deps.memory_short().await {
            self.skip(sid, Skip::Memory);
            return Ok(());
        }
        let exchanges: Vec<Exchange> = closed
            .exchanges
            .iter()
            .map(|e| Exchange { user: self.deps.scrub(&e.user, sid), assistant: self.deps.scrub(&e.assistant, sid) })
            .collect();
        let Some(prompt) = build_prompt(&exchanges) else {
            self.skip(sid, Skip::Gate(crate::suggestions::Skip::NoContext));
            return Ok(());
        };
        // The next-message suggestions' provider and model: one cheap model setting for both.
        let settings = self.deps.settings().await;
        let now = self.deps.now();
        let usable: Vec<String> = {
            let inner = self.inner.lock().unwrap();
            [settings.provider.clone(), chat_provider.to_owned()]
                .into_iter()
                .filter(|id| inner.targets.usable(self.deps.provider(id).as_ref(), now))
                .collect()
        };
        let deps = self.deps.clone();
        let targets = pick(
            &|id| deps.provider(id),
            &|p| p.is_some_and(|p| usable.iter().any(|id| id == p.id())),
            &settings.provider,
            &settings.model,
            chat_provider,
        )
        .await;
        if targets.is_empty() {
            self.skip(sid, Skip::NoProvider);
            return Ok(());
        }
        for target in targets {
            if is_aborted() {
                self.skip(sid, Skip::Superseded);
                return Ok(());
            }
            let input = OneShotInput {
                prompt: prompt.clone(),
                system_prompt: SYSTEM_PROMPT.to_owned(),
                model: target.model.clone(),
                effort: "low",
                no_thinking: true,
                timeout_ms: ONE_SHOT_TIMEOUT_MS,
            };
            let mut stop = aborted.clone();
            let answer = tokio::select! {
                r = target.provider.complete_once(input) => Some(r),
                _ = stop.wait_for(|v| *v) => None,
            };
            let Some(answer) = answer else {
                self.skip(sid, Skip::Superseded);
                return Ok(());
            };
            match answer {
                Ok(r) => {
                    let usd = r.cost_usd.unwrap_or_else(|| {
                        crate::suggestions::pricing::estimate_usd(&target.model, r.input_tokens as f64, r.output_tokens as f64)
                    });
                    let now = self.deps.now();
                    self.inner.lock().unwrap().budget.charge(usd, now);
                    log_info!("next-step", "session={sid} fallback via {}/{}: usd={usd:.5}", target.provider.id(), target.model);
                    let live = self.deps.live_state(sid);
                    let moved_on = is_aborted()
                        || live.as_ref().is_some_and(|l| l.running || matches!((&turn_id, &l.turn_id), (Some(a), Some(b)) if a != b));
                    if moved_on {
                        self.skip(sid, Skip::Superseded);
                        return Ok(());
                    }
                    let step = parse_answer(&r.text).filter(|s| {
                        let all = format!("{}\n{}", s.ask.as_deref().unwrap_or(""), s.replies.join("\n"));
                        !self.deps.held_secret_in(&all, sid)
                    });
                    match step {
                        Some(step) => self.show(sid, turn_id, step, "fallback"),
                        None => self.skip(sid, Skip::Empty),
                    }
                    return Ok(());
                }
                Err(e) => {
                    if let Some((input, output)) = e.usage {
                        let now = self.deps.now();
                        let usd = crate::suggestions::pricing::estimate_usd(&target.model, input as f64, output as f64);
                        self.inner.lock().unwrap().budget.charge(usd, now);
                    }
                    if e.code == "ABORTED" {
                        self.skip(sid, Skip::Superseded);
                        return Ok(());
                    }
                    if matches!(e.code, "NO_ACCOUNT" | "RATE_LIMITED" | "PROVIDER_UNAVAILABLE") {
                        let now = self.deps.now();
                        self.inner.lock().unwrap().targets.bench(target.provider.id(), now);
                        continue;
                    }
                    return Err(e.message);
                }
            }
        }
        self.skip(sid, Skip::NoProvider);
        Ok(())
    }

    fn show(&self, sid: &str, turn_id: Option<String>, step: Step, source: &'static str) {
        self.withdraw(sid);
        let shown = Shown { id: self.deps.new_id(), session_id: sid.to_owned(), turn_id, step, source };
        {
            let mut inner = self.inner.lock().unwrap();
            inner.shown.insert(sid.to_owned(), shown.clone());
            inner.last_skip.remove(sid);
        }
        let mut event = shown.to_json();
        event["type"] = json!("next_step");
        event["sessionId"] = json!(sid);
        self.deps.publish(sid, event);
        let _ = self.news.send(News::Shown(shown));
    }

    /// Something newer happened in the chat: drop the box and stop a fallback being asked.
    fn withdraw(&self, sid: &str) {
        let shown = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(abort) = inner.inflight.remove(sid) {
                let _ = abort.send(true);
            }
            inner.shown.remove(sid)
        };
        let Some(s) = shown else { return };
        self.deps.publish(sid, json!({"type":"next_step_cleared","sessionId":sid,"id":s.id}));
        let _ = self.news.send(News::Cleared { session_id: sid.to_owned(), id: s.id });
    }

    fn renamed(&self, old_id: &str, new_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.buffer.rename(old_id, new_id);
        inner.gate.rename(old_id, new_id);
        if let Some(step) = inner.pending.remove(old_id) {
            inner.pending.insert(new_id.to_owned(), step);
        }
        if let Some(mut s) = inner.shown.remove(old_id) {
            s.session_id = new_id.to_owned();
            inner.shown.insert(new_id.to_owned(), s);
        }
        if let Some(v) = inner.inflight.remove(old_id) {
            inner.inflight.insert(new_id.to_owned(), v);
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Ok(inner) = self.inner.get_mut() {
            for abort in inner.inflight.values() {
                let _ = abort.send(true);
            }
        }
    }
}
