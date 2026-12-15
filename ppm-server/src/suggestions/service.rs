//! Next-message suggestions for every provider (TS `next-message-suggestions.service.ts`). Listens to the chat lifecycle
//! (every provider's events, normalised), keeps the last exchanges of each chat, and when a turn the person typed ends
//! cleanly asks a cheap model (one-shot) what they will type next. The answer goes to the chat's browsers (`publish`) and
//! to in-server listeners (Telegram, through `news`), and is withdrawn the moment anything newer happens in the chat.
//!
//! Claude chats can use Claude's own suggestion instead (`claude_native`), which the chat socket hands in through
//! [`Service::native_suggestion`]. Those are paid for by the CLI on every turn whatever happens here, so they are shown
//! under the same rules but not charged to the cap.
//!
//! One deviation: a call cut off by a newer message is dropped (the CLI with it), and what it had spent is not known, so
//! it is not charged; TS charges the tokens its SDK reported before the abort.
use super::budget::Budget;
use super::buffer::{Buffer, ClosedTurn};
use super::gate::{gate, GateInput};
use super::prompt::{build, sensitive_topic, Exchange, SYSTEM_PROMPT};
use super::target::{pick, OneShotInput, Provider, Targets};
use super::{filter, Settings, Skip};
use crate::assistant::telegram::ports::{BoxFut, Lifecycle};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch};

/// How long a native suggestion may take after its turn, or wait for its turn to end.
pub(crate) const NATIVE_WAIT_MS: i64 = 10_000;
pub(crate) const ONE_SHOT_TIMEOUT_MS: u64 = 20_000;

/// What the service reads of a live chat (TS `LiveChatState`, the fields it uses).
#[derive(Clone, Debug, Default)]
pub(crate) struct LiveFacts {
    pub running: bool,
    pub card: bool,
    pub queued_cards: usize,
    pub turn_id: Option<String>,
    pub provider_id: Option<String>,
}

/// What the service needs from the server (TS `SuggestionDeps`).
pub(crate) trait Deps: Send + Sync + 'static {
    fn settings(&self) -> BoxFut<Settings>;
    fn live_state(&self, session_id: &str) -> Option<LiveFacts>;
    fn has_background_work(&self, session_id: &str) -> bool;
    /// (plan mode, design chat).
    fn session_facts(&self, session_id: &str) -> BoxFut<(bool, bool)>;
    fn provider(&self, id: &str) -> Option<Arc<dyn Provider>>;
    fn publish(&self, session_id: &str, event: Value);
    fn scrub(&self, text: &str, session_id: &str) -> String;
    fn held_secret_in(&self, text: &str, session_id: &str) -> bool;
    /// Under PPM's block threshold for free memory: a one-shot starts a process, so none then.
    fn memory_short(&self) -> BoxFut<bool>;
    fn now(&self) -> i64;
    fn new_id(&self) -> String;
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Shown {
    pub id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub text: String,
    /// `one-shot` or `native`.
    pub source: &'static str,
    pub used: bool,
}

/// TS `SuggestionNews`, for in-server listeners (Telegram).
#[derive(Clone, Debug)]
pub(crate) enum News {
    Suggested(Shown),
    Cleared { session_id: String, id: String },
}

struct Waiting {
    turn_id: Option<String>,
    timer: tokio::task::JoinHandle<()>,
}

struct Inner {
    buffer: Buffer,
    budget: Budget,
    targets: Targets,
    shown: HashMap<String, Shown>,
    inflight: HashMap<String, watch::Sender<bool>>,
    /// Chats whose turn passed the gate and now wait for Claude's own suggestion.
    awaiting_native: HashMap<String, Waiting>,
    /// A native suggestion that arrived before its turn's end was handled.
    early_native: HashMap<String, (String, i64)>,
    /// Where a chat lives now, following renames since a call for it started; insertion order for the cap.
    renamed_to: HashMap<String, String>,
    renamed_order: VecDeque<String>,
    last_skip: HashMap<String, Skip>,
    enabled_cache: Option<(i64, bool)>,
}

pub(crate) struct Service {
    deps: Arc<dyn Deps>,
    inner: Mutex<Inner>,
    /// One suggestion call at a time across the machine: each starts a process.
    queue: tokio::sync::Mutex<()>,
    news: broadcast::Sender<News>,
}

impl Service {
    pub(crate) fn new(deps: Arc<dyn Deps>, budget: Budget) -> Arc<Self> {
        Arc::new(Service {
            deps,
            inner: Mutex::new(Inner {
                buffer: Buffer::new(),
                budget,
                targets: Targets::default(),
                shown: HashMap::new(),
                inflight: HashMap::new(),
                awaiting_native: HashMap::new(),
                early_native: HashMap::new(),
                renamed_to: HashMap::new(),
                renamed_order: VecDeque::new(),
                last_skip: HashMap::new(),
                enabled_cache: None,
            }),
            queue: tokio::sync::Mutex::new(()),
            news: broadcast::channel(64).0,
        })
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<News> {
        self.news.subscribe()
    }

    /// The suggestion on screen for a chat, for a reconnecting browser.
    pub(crate) fn current(&self, session_id: &str) -> Option<Shown> {
        self.inner.lock().unwrap().shown.get(session_id).cloned()
    }

    #[cfg(test)]
    pub(crate) fn last_skip(&self, session_id: &str) -> Option<Skip> {
        self.inner.lock().unwrap().last_skip.get(session_id).copied()
    }

    /// What suggestions spent today.
    #[cfg(test)]
    pub(crate) fn spent_today(&self) -> f64 {
        let now = self.deps.now();
        self.inner.lock().unwrap().budget.spent_today(now)
    }

    /// The person took or dismissed a suggestion, on a PPM screen or on Telegram.
    pub(crate) fn feedback(&self, id: &str, used: bool) {
        let mut inner = self.inner.lock().unwrap();
        let Inner { shown, budget, .. } = &mut *inner;
        if let Some(s) = shown.values_mut().find(|s| s.id == id) {
            if used && !s.used {
                s.used = true;
                budget.used();
            }
        }
    }

    /// Claude's own suggestion for the turn that just ended in `session_id`.
    pub(crate) fn native_suggestion(self: &Arc<Self>, session_id: &str, text: &str) {
        let waiting = self.inner.lock().unwrap().awaiting_native.remove(session_id);
        let Some(waiting) = waiting else {
            // Held for its turn's end only while that turn is still finishing: one arriving while the next turn already
            // runs belongs to an older turn.
            if !self.deps.live_state(session_id).is_some_and(|l| l.running) {
                let now = self.deps.now();
                self.inner.lock().unwrap().early_native.insert(session_id.to_owned(), (text.to_owned(), now));
            }
            return;
        };
        waiting.timer.abort();
        self.offer(session_id, waiting.turn_id, text, "native");
    }

    /// No native suggestion came within [`NATIVE_WAIT_MS`] of the turn's end in `session_id`, which the chat may have
    /// been renamed from since: the wait is dropped, and the skip noted, under the id it goes by now.
    pub(crate) fn native_timed_out(&self, session_id: &str) {
        let sid = {
            let mut inner = self.inner.lock().unwrap();
            let sid = resolve_in(&inner, session_id);
            inner.awaiting_native.remove(&sid);
            sid
        };
        self.skip(&sid, Skip::Native);
    }

    fn skip(&self, session_id: &str, reason: Skip) {
        self.inner.lock().unwrap().last_skip.insert(session_id.to_owned(), reason);
        log_debug!("suggestions", "session={session_id} no suggestion: {}", reason.as_str());
    }

    /// Whether the feature is on, read at most once a second: `Stream` comes per streamed chunk.
    async fn enabled_now(&self) -> bool {
        let now = self.deps.now();
        if let Some((at, on)) = self.inner.lock().unwrap().enabled_cache {
            if now - at <= 1000 {
                return on;
            }
        }
        let on = self.deps.settings().await.enabled;
        self.inner.lock().unwrap().enabled_cache = Some((now, on));
        on
    }

    fn resolve(&self, session_id: &str) -> String {
        resolve_in(&self.inner.lock().unwrap(), session_id)
    }

    /// One lifecycle event, in the order the bus delivered it.
    pub(crate) async fn on_event(self: &Arc<Self>, event: &Lifecycle) {
        match event {
            Lifecycle::UserMessage { session_id, text, trace_origin, .. } => {
                // Nothing of a chat is kept while the feature is off.
                if self.enabled_now().await {
                    let now = self.deps.now();
                    self.inner.lock().unwrap().buffer.user_message(session_id, text, trace_origin.is_some(), now);
                }
                self.withdraw(session_id);
            }
            Lifecycle::Stream { session_id, event } => {
                if self.enabled_now().await {
                    let now = self.deps.now();
                    self.inner.lock().unwrap().buffer.stream_event(session_id, event, now);
                }
                if event["type"] == "turn_started" {
                    self.withdraw(session_id);
                }
            }
            Lifecycle::TurnEnded { session_id, outcome, cancelled_by, turn_still_running, origin, .. } => {
                // A PPM builtin answered inside a running turn: that turn has not ended.
                if !*turn_still_running {
                    self.turn_ended(session_id, outcome.clone(), cancelled_by.is_some(), origin.clone()).await;
                }
            }
            Lifecycle::Migrated { old_session_id, new_session_id } => self.renamed(old_session_id, new_session_id),
            _ => {}
        }
    }

    async fn turn_ended(self: &Arc<Self>, sid: &str, outcome: crate::assistant::telegram::ports::Outcome, cancelled: bool, origin: Option<String>) {
        let settings = self.deps.settings().await;
        let now = self.deps.now();
        let closed = {
            let mut inner = self.inner.lock().unwrap();
            inner.enabled_cache = Some((now, settings.enabled));
            inner.buffer.forget_idle(now, false);
            inner.buffer.close_turn(sid, now)
        };
        let live = self.deps.live_state(sid);
        let (plan_mode, design) = if settings.enabled { self.deps.session_facts(sid).await } else { (false, false) };
        let verdict = gate(&GateInput {
            enabled: settings.enabled,
            outcome,
            cancelled,
            turn_still_running: false,
            running: live.as_ref().is_some_and(|l| l.running),
            card: live.as_ref().is_some_and(|l| l.card),
            queued_cards: live.as_ref().map_or(0, |l| l.queued_cards),
            background_work: settings.enabled && self.deps.has_background_work(sid),
            turn_origin: origin,
            machine_sent: closed.machine_sent,
            plan_mode,
            design,
            used_vault: closed.used_vault,
            sensitive: sensitive_topic(&closed.exchanges),
            has_context: !closed.exchanges.is_empty(),
        });
        let early = self.inner.lock().unwrap().early_native.remove(sid);
        if let Err(reason) = verdict {
            return self.skip(sid, reason);
        }
        let turn_id = live.as_ref().and_then(|l| l.turn_id.clone());
        let chat_provider = live.as_ref().and_then(|l| l.provider_id.clone()).unwrap_or_default();

        // provider-lint: allow(only Claude's CLI makes native suggestions)
        if settings.claude_native && chat_provider == "claude" {
            if let Some((text, _)) = early.filter(|(_, at)| now - at <= NATIVE_WAIT_MS) {
                return self.offer(sid, turn_id, &text, "native");
            }
            let (me, key) = (Arc::downgrade(self), sid.to_owned());
            let timer = tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(NATIVE_WAIT_MS as u64)).await;
                if let Some(me) = me.upgrade() {
                    me.native_timed_out(&key);
                }
            });
            if let Some(old) = self.inner.lock().unwrap().awaiting_native.insert(sid.to_owned(), Waiting { turn_id, timer }) {
                old.timer.abort();
            }
            return;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            if !inner.budget.can_spend(settings.daily_budget_usd, now) {
                drop(inner);
                return self.skip(sid, Skip::Budget);
            }
            if !inner.budget.admit() {
                drop(inner);
                return self.skip(sid, Skip::Backoff);
            }
        }
        self.run_one_shot(sid, turn_id, chat_provider, closed, settings);
    }

    fn run_one_shot(self: &Arc<Self>, sid: &str, turn_id: Option<String>, chat_provider: String, closed: ClosedTurn, settings: Settings) {
        let (abort, aborted) = watch::channel(false);
        if let Some(old) = self.inner.lock().unwrap().inflight.insert(sid.to_owned(), abort.clone()) {
            let _ = old.send(true);
        }
        let (me, sid) = (self.clone(), sid.to_owned());
        tokio::spawn(async move {
            let _turn = me.queue.lock().await;
            if let Err(e) = me.one_shot(&sid, turn_id, &chat_provider, closed, &settings, aborted).await {
                log_warn!("suggestions", "session={sid} suggestion failed: {e}");
                me.skip(&sid, Skip::Error);
            }
            let mut inner = me.inner.lock().unwrap();
            // The chat may have been renamed while the call ran; its entry moved with it.
            for key in [sid.clone(), resolve_in(&inner, &sid)] {
                if inner.inflight.get(&key).is_some_and(|tx| tx.same_channel(&abort)) {
                    inner.inflight.remove(&key);
                }
            }
        });
    }

    async fn one_shot(
        self: &Arc<Self>,
        sid: &str,
        turn_id: Option<String>,
        chat_provider: &str,
        closed: ClosedTurn,
        settings: &Settings,
        aborted: watch::Receiver<bool>,
    ) -> Result<(), String> {
        let is_aborted = || *aborted.borrow();
        if is_aborted() {
            self.skip(sid, Skip::Superseded);
            return Ok(());
        }
        if self.deps.memory_short().await {
            self.skip(sid, Skip::Memory);
            return Ok(());
        }
        let exchanges: Vec<Exchange> = closed
            .exchanges
            .iter()
            .map(|e| Exchange { user: self.deps.scrub(&e.user, sid), assistant: self.deps.scrub(&e.assistant, sid) })
            .collect();
        let Some(prompt) = build(&exchanges, settings.context_turns as usize, settings.context_chars as usize) else {
            self.skip(sid, Skip::NoContext);
            return Ok(());
        };
        let now = self.deps.now();
        let usable = {
            let inner = self.inner.lock().unwrap();
            let deps = self.deps.clone();
            let ids: Vec<String> = [settings.provider.clone(), chat_provider.to_owned()]
                .into_iter()
                .filter(|id| inner.targets.usable(deps.provider(id).as_ref(), now))
                .collect();
            ids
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
                        super::pricing::estimate_usd(&target.model, r.input_tokens as f64, r.output_tokens as f64)
                    });
                    let now = self.deps.now();
                    self.inner.lock().unwrap().budget.charge(usd, now);
                    log_info!(
                        "suggestions",
                        "session={sid} suggestion via {}/{}: in={} out={} usd={usd:.5}",
                        target.provider.id(),
                        target.model,
                        r.input_tokens,
                        r.output_tokens
                    );
                    if is_aborted() {
                        self.skip(sid, Skip::Superseded);
                        return Ok(());
                    }
                    // The chat may have been renamed while the call ran (Codex names a new chat mid-turn).
                    let now_id = self.resolve(sid);
                    let live = self.deps.live_state(&now_id);
                    let moved_on = live.as_ref().is_some_and(|l| {
                        l.running || matches!((&turn_id, &l.turn_id), (Some(a), Some(b)) if a != b)
                    });
                    if moved_on {
                        self.skip(&now_id, Skip::Superseded);
                        return Ok(());
                    }
                    self.offer(&now_id, turn_id, &r.text, "one-shot");
                    return Ok(());
                }
                Err(e) => {
                    if let Some((input, output)) = e.usage {
                        let now = self.deps.now();
                        let usd = super::pricing::estimate_usd(&target.model, input as f64, output as f64);
                        self.inner.lock().unwrap().budget.charge(usd, now);
                    }
                    if e.code == "ABORTED" {
                        self.skip(sid, Skip::Superseded);
                        return Ok(());
                    }
                    if matches!(e.code, "NO_ACCOUNT" | "RATE_LIMITED" | "PROVIDER_UNAVAILABLE") {
                        let now = self.deps.now();
                        self.inner.lock().unwrap().targets.bench(target.provider.id(), now);
                        log_warn!(
                            "suggestions",
                            "session={sid} {} cannot answer suggestions for now ({})",
                            target.provider.id(),
                            e.code
                        );
                        continue;
                    }
                    return Err(e.message);
                }
            }
        }
        self.skip(sid, Skip::NoProvider);
        Ok(())
    }

    fn offer(&self, sid: &str, turn_id: Option<String>, raw: &str, source: &'static str) {
        let deps = self.deps.clone();
        let cleaned = filter::clean(raw, &|t| deps.held_secret_in(t, sid));
        // Said at info, unlike the other skips: an answer was paid for and nothing is shown, and "the model gave none"
        // is the usual reason a person turn shows no suggestion — the log is the only place that tells it from a bug.
        let text = match cleaned {
            Ok(text) => text,
            Err(why @ (filter::Rejection::Empty | filter::Rejection::Placeholder)) => {
                log_info!("suggestions", "session={sid} no suggestion: the {source} answer gave none ({why:?})");
                return self.skip(sid, Skip::Empty);
            }
            Err(why) => {
                log_info!("suggestions", "session={sid} no suggestion: the {source} answer was filtered out ({why:?})");
                return self.skip(sid, Skip::Filtered);
            }
        };
        self.withdraw(sid);
        let shown = Shown { id: self.deps.new_id(), session_id: sid.to_owned(), turn_id: turn_id.clone(), text, source, used: false };
        {
            let mut inner = self.inner.lock().unwrap();
            inner.shown.insert(sid.to_owned(), shown.clone());
            inner.last_skip.remove(sid);
        }
        let mut event = json!({"type":"next_message_suggestion","sessionId":sid,"id":shown.id});
        if let Some(turn) = &turn_id {
            event["turnId"] = json!(turn);
        }
        event["text"] = json!(shown.text);
        self.deps.publish(sid, event);
        let _ = self.news.send(News::Suggested(shown));
    }

    /// Something newer happened in the chat: drop what is shown and stop what is being asked.
    fn withdraw(&self, sid: &str) {
        let shown = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(abort) = inner.inflight.get(sid) {
                let _ = abort.send(true);
            }
            // A native suggestion held for a turn that is now over belongs to no turn.
            inner.early_native.remove(sid);
            if let Some(waiting) = inner.awaiting_native.remove(sid) {
                waiting.timer.abort();
            }
            let shown = inner.shown.remove(sid);
            if shown.as_ref().is_some_and(|s| !s.used) {
                inner.budget.unused();
            }
            shown
        };
        let Some(s) = shown else { return };
        self.deps.publish(sid, json!({"type":"next_message_suggestion_cleared","sessionId":sid,"id":s.id}));
        let _ = self.news.send(News::Cleared { session_id: sid.to_owned(), id: s.id });
    }

    fn renamed(&self, old_id: &str, new_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        if old_id != new_id {
            if inner.renamed_to.insert(old_id.to_owned(), new_id.to_owned()).is_none() {
                inner.renamed_order.push_back(old_id.to_owned());
            }
        }
        if inner.renamed_to.len() > 1000 {
            if let Some(oldest) = inner.renamed_order.pop_front() {
                inner.renamed_to.remove(&oldest);
            }
        }
        inner.buffer.rename(old_id, new_id);
        if let Some(mut s) = inner.shown.remove(old_id) {
            s.session_id = new_id.to_owned();
            inner.shown.insert(new_id.to_owned(), s);
        }
        if let Some(v) = inner.inflight.remove(old_id) {
            inner.inflight.insert(new_id.to_owned(), v);
        }
        if let Some(v) = inner.awaiting_native.remove(old_id) {
            inner.awaiting_native.insert(new_id.to_owned(), v);
        }
        if let Some(v) = inner.early_native.remove(old_id) {
            inner.early_native.insert(new_id.to_owned(), v);
        }
    }
}

/// Where a chat lives now, following up to eight renames.
fn resolve_in(inner: &Inner, session_id: &str) -> String {
    let mut sid = session_id.to_owned();
    for _ in 0..8 {
        match inner.renamed_to.get(&sid) {
            Some(next) => sid = next.clone(),
            None => break,
        }
    }
    sid
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Ok(inner) = self.inner.get_mut() {
            for abort in inner.inflight.values() {
                let _ = abort.send(true);
            }
            for waiting in inner.awaiting_native.values() {
                waiting.timer.abort();
            }
        }
    }
}
