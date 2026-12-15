//! Next-message suggestions for every provider (TS `next-message-suggestions.service.ts`). Listens to the chat lifecycle
//! bus (every provider's events, normalised), keeps the last exchanges of each chat, and when a turn the person typed
//! ends cleanly asks a cheap model (a one-shot) what they will type next. The answer goes to the chat's browsers
//! (`Port::publish`) and to in-server listeners (Telegram), and is withdrawn the moment anything newer happens in the chat.
//!
//! Claude chats can use Claude's own suggestion instead (`claude_native`), which the chat hands in through
//! `native_suggestion`. Those are paid for by the CLI on every turn whatever happens here, so they are shown under the
//! same rules but not charged to the cap.
//!
//! Every handler is synchronous like the reference's; what it publishes or tells listeners is collected under the state
//! lock and delivered after it is released, so a listener may read `current` without deadlocking.
use super::{
    budget::Budget,
    context_buffer::{ClosedTurn, ContextBuffer},
    filter::{self, Rejection},
    gate::{gate, GateInput, Skip},
    pricing::estimate_usd,
    prompt::{build_prompt, sensitive_topic, Exchange, SYSTEM_PROMPT},
    settings::Settings,
    target::Targets,
    ErrorCode, OneShotRequest, Port,
};
use crate::assistant::telegram::ports::Lifecycle;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::Notify;

/// How long a native suggestion may take after its turn, or wait for its turn to end.
pub const NATIVE_WAIT_MS: i64 = 10_000;
pub const ONE_SHOT_TIMEOUT_MS: u64 = 20_000;
/// Renames remembered so a call that outlived its chat's rename still lands under the new id.
const MAX_RENAMES: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    OneShot,
    Native,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub text: String,
    pub source: Source,
    pub used: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum News {
    Suggested(Shown),
    Cleared { session_id: String, id: String },
}

pub type Listener = Arc<dyn Fn(&News) + Send + Sync>;

/// A one-shot in flight: withdrawn by anything newer in its chat.
#[derive(Default)]
struct Abort {
    flag: AtomicBool,
    notify: Notify,
}

impl Abort {
    fn abort(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
    fn aborted(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
    async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.aborted() {
                return;
            }
            notified.await;
        }
    }
}

enum Effect {
    Publish(String, Value),
    News(News),
}

struct State {
    buffer: ContextBuffer,
    budget: Budget,
    shown: HashMap<String, Shown>,
    inflight: HashMap<String, Arc<Abort>>,
    /// Chats whose turn passed the gate and now wait for Claude's own suggestion: the turn id and the timer's token.
    awaiting_native: HashMap<String, (Option<String>, u64)>,
    /// A native suggestion that arrived before its turn's end was handled.
    early_native: HashMap<String, (String, i64)>,
    renamed_to: HashMap<String, String>,
    rename_order: VecDeque<String>,
    /// Whether the feature is on, read at most once a second: stream events arrive per chunk.
    enabled_cache: Option<(i64, bool)>,
    /// The last reason each chat got no suggestion.
    last_skip: HashMap<String, Skip>,
    next_token: u64,
}

pub struct Service {
    port: Arc<dyn Port>,
    state: Mutex<State>,
    targets: Targets,
    /// One suggestion call at a time across the machine: each starts a process.
    queue: tokio::sync::Mutex<()>,
    listeners: Mutex<Vec<(u64, Listener)>>,
    next_listener: AtomicU64,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    new_id: Arc<dyn Fn() -> String + Send + Sync>,
    me: Weak<Service>,
}

impl Service {
    pub fn new(port: Arc<dyn Port>, budget: Budget, now: Arc<dyn Fn() -> i64 + Send + Sync>, new_id: Arc<dyn Fn() -> String + Send + Sync>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            port,
            state: Mutex::new(State {
                buffer: ContextBuffer::new(now.clone()),
                budget,
                shown: HashMap::new(),
                inflight: HashMap::new(),
                awaiting_native: HashMap::new(),
                early_native: HashMap::new(),
                renamed_to: HashMap::new(),
                rename_order: VecDeque::new(),
                enabled_cache: None,
                last_skip: HashMap::new(),
                next_token: 0,
            }),
            targets: Targets::new(now.clone()),
            queue: tokio::sync::Mutex::new(()),
            listeners: Mutex::default(),
            next_listener: AtomicU64::new(1),
            now,
            new_id,
            me: me.clone(),
        })
    }

    /// One lifecycle event of any chat.
    pub fn on_lifecycle(&self, ev: &Lifecycle) {
        match ev {
            Lifecycle::UserMessage { session_id, text, trace_origin, .. } => {
                let on = self.enabled_now();
                self.with_effects(|st, fx| {
                    // Nothing of a chat is kept while the feature is off.
                    if on {
                        st.buffer.user_message(session_id, text, trace_origin.is_some());
                    }
                    self.withdraw(st, fx, session_id);
                });
            }
            Lifecycle::Stream { session_id, event } => {
                let on = self.enabled_now();
                self.with_effects(|st, fx| {
                    if on {
                        st.buffer.stream_event(session_id, event);
                    }
                    if event["type"] == "turn_started" {
                        self.withdraw(st, fx, session_id);
                    }
                });
            }
            Lifecycle::TurnEnded { session_id, outcome, cancelled_by, turn_still_running, origin, .. } => {
                // A PPM builtin answered inside a running turn: that turn has not ended.
                if *turn_still_running {
                    return;
                }
                self.turn_ended(session_id, outcome.clone(), cancelled_by.is_some(), origin.as_deref());
            }
            Lifecycle::Migrated { old_session_id, new_session_id } => self.renamed(old_session_id, new_session_id),
            _ => {}
        }
    }

    fn enabled_now(&self) -> bool {
        let t = (self.now)();
        if let Some((at, on)) = self.state.lock().unwrap().enabled_cache {
            if t - at <= 1000 {
                return on;
            }
        }
        let on = self.port.settings().enabled;
        self.state.lock().unwrap().enabled_cache = Some((t, on));
        on
    }

    pub fn on_news(&self, f: Listener) -> u64 {
        let id = self.next_listener.fetch_add(1, Ordering::Relaxed);
        self.listeners.lock().unwrap().push((id, f));
        id
    }

    pub fn off_news(&self, id: u64) {
        self.listeners.lock().unwrap().retain(|(i, _)| *i != id);
    }

    /// The suggestion on screen for a chat, for a reconnecting browser.
    pub fn current(&self, session_id: &str) -> Option<Shown> {
        self.state.lock().unwrap().shown.get(session_id).cloned()
    }

    #[cfg(test)]
    pub fn last_skip(&self, session_id: &str) -> Option<Skip> {
        self.state.lock().unwrap().last_skip.get(session_id).copied()
    }

    #[cfg(test)]
    pub fn early_native_text(&self, session_id: &str) -> Option<String> {
        self.state.lock().unwrap().early_native.get(session_id).map(|(t, _)| t.clone())
    }

    /// The person took or dismissed a suggestion, on a PPM screen or on Telegram.
    pub fn feedback(&self, id: &str, action: &str) {
        let mut st = self.state.lock().unwrap();
        let st = &mut *st;
        if let Some(s) = st.shown.values_mut().find(|s| s.id == id) {
            if action == "used" && !s.used {
                s.used = true;
                st.budget.used();
            }
        }
    }

    #[cfg(test)]
    pub fn spent_today(&self) -> f64 {
        self.state.lock().unwrap().budget.spent_today()
    }

    /// Claude's own suggestion for the turn that just ended in `session_id`.
    pub fn native_suggestion(&self, session_id: &str, text: &str) {
        let running = self.port.live(session_id).is_some_and(|l| l.running);
        let now = (self.now)();
        self.with_effects(|st, fx| match st.awaiting_native.remove(session_id) {
            Some((turn_id, _)) => self.offer(st, fx, session_id, turn_id, text, Source::Native),
            // Held for its turn's end only while that turn is still finishing: one arriving while the next turn already
            // runs belongs to an older turn.
            None if !running => {
                st.early_native.insert(session_id.to_owned(), (text.to_owned(), now));
            }
            None => {}
        });
    }

    fn skip(&self, st: &mut State, session_id: &str, reason: Skip) {
        st.last_skip.insert(session_id.to_owned(), reason);
        log_debug!("suggestions", "session={session_id} no suggestion: {}", reason.as_str());
    }

    fn skip_now(&self, session_id: &str, reason: Skip) {
        let mut st = self.state.lock().unwrap();
        self.skip(&mut st, session_id, reason);
    }

    fn turn_ended(&self, sid: &str, outcome: crate::assistant::telegram::ports::Outcome, cancelled: bool, origin: Option<&str>) {
        let settings = self.port.settings();
        let live = self.port.live(sid);
        let (plan_mode, design) = if settings.enabled { self.port.session_facts(sid) } else { (false, false) };
        let chat_provider = live.as_ref().map(|l| l.provider_id.clone()).unwrap_or_else(|| "claude".into());
        let turn_id = live.as_ref().and_then(|l| l.turn_id.clone());
        self.with_effects(|st, fx| {
            st.enabled_cache = Some(((self.now)(), settings.enabled));
            st.buffer.forget_idle(false);
            let closed = st.buffer.close_turn(sid);
            let verdict = gate(&GateInput {
                enabled: settings.enabled,
                outcome,
                cancelled,
                turn_still_running: false,
                running: live.as_ref().is_some_and(|l| l.running),
                card: live.as_ref().is_some_and(|l| l.card),
                queued_cards: live.as_ref().map_or(0, |l| l.queued_cards),
                background_work: settings.enabled && live.as_ref().is_some_and(|l| l.background_work),
                turn_origin: origin,
                machine_sent: closed.machine_sent,
                plan_mode,
                design,
                used_vault: closed.used_vault,
                sensitive: sensitive_topic(&closed.exchanges),
                has_context: !closed.exchanges.is_empty(),
            });
            let early = st.early_native.remove(sid);
            if let Err(reason) = verdict {
                return self.skip(st, sid, reason);
            }
            if settings.claude_native && chat_provider == "claude" { // provider-lint: allow(native suggestions come only from the Claude CLI)
                if let Some((text, _)) = early.filter(|(_, at)| (self.now)() - at <= NATIVE_WAIT_MS) {
                    return self.offer(st, fx, sid, turn_id, &text, Source::Native);
                }
                st.next_token += 1;
                let token = st.next_token;
                st.awaiting_native.insert(sid.to_owned(), (turn_id, token));
                let me = self.me.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(NATIVE_WAIT_MS as u64)).await;
                    if let Some(svc) = me.upgrade() {
                        svc.native_timed_out(token);
                    }
                });
                return;
            }
            if !st.budget.can_spend(settings.daily_budget_usd) {
                return self.skip(st, sid, Skip::Budget);
            }
            if !st.budget.admit() {
                return self.skip(st, sid, Skip::Backoff);
            }
            self.run_one_shot(st, sid, turn_id, chat_provider.clone(), closed, settings.clone());
        });
    }

    fn native_timed_out(&self, token: u64) {
        let mut st = self.state.lock().unwrap();
        let found = st.awaiting_native.iter().find(|(_, (_, t))| *t == token).map(|(sid, _)| sid.clone());
        if let Some(sid) = found {
            st.awaiting_native.remove(&sid);
            self.skip(&mut st, &sid, Skip::Native);
        }
    }

    fn run_one_shot(&self, st: &mut State, sid: &str, turn_id: Option<String>, chat_provider: String, closed: ClosedTurn, settings: Settings) {
        if let Some(previous) = st.inflight.get(sid) {
            previous.abort();
        }
        let abort = Arc::new(Abort::default());
        st.inflight.insert(sid.to_owned(), abort.clone());
        let Some(me) = self.me.upgrade() else { return };
        let sid = sid.to_owned();
        tokio::spawn(async move {
            let turn = me.queue.lock().await;
            if let Err(e) = me.one_shot(&sid, turn_id, &chat_provider, closed, &settings, &abort).await {
                log_warn!("suggestions", "session={sid} suggestion failed: {e}");
                me.skip_now(&sid, Skip::Error);
            }
            drop(turn);
            // Under whatever id the chat goes by now.
            me.state.lock().unwrap().inflight.retain(|_, a| !Arc::ptr_eq(a, &abort));
        });
    }

    async fn one_shot(&self, sid: &str, turn_id: Option<String>, chat_provider: &str, closed: ClosedTurn, settings: &Settings, abort: &Abort) -> Result<(), String> {
        if abort.aborted() {
            self.skip_now(sid, Skip::Superseded);
            return Ok(());
        }
        if self.port.memory_short().await {
            self.skip_now(sid, Skip::Memory);
            return Ok(());
        }
        let exchanges: Vec<Exchange> = closed
            .exchanges
            .iter()
            .map(|e| Exchange { user: self.port.scrub(&e.user, sid), assistant: self.port.scrub(&e.assistant, sid) })
            .collect();
        let Some(prompt) = build_prompt(&exchanges, settings.context_turns, settings.context_chars) else {
            self.skip_now(sid, Skip::NoContext);
            return Ok(());
        };
        let port = self.port.clone();
        let lookup = move |id: &str| port.one_shot(id);
        let targets = self.targets.pick(&lookup, &settings.provider, &settings.model, chat_provider).await;
        if targets.is_empty() {
            self.skip_now(sid, Skip::NoProvider);
            return Ok(());
        }
        for target in targets {
            if abort.aborted() {
                self.skip_now(sid, Skip::Superseded);
                return Ok(());
            }
            let request = OneShotRequest {
                prompt: prompt.clone(),
                system: SYSTEM_PROMPT.to_owned(),
                model: target.model.clone(),
                timeout_ms: ONE_SHOT_TIMEOUT_MS,
            };
            let answer = tokio::select! {
                r = target.provider.complete(request) => r,
                _ = abort.wait() => Err(super::OneShotError { code: ErrorCode::Aborted, message: "cancelled".into() }),
            };
            match answer {
                Ok(r) => {
                    let usd = r.cost_usd.unwrap_or_else(|| estimate_usd(&target.model, r.input_tokens, r.output_tokens));
                    self.state.lock().unwrap().budget.charge(usd);
                    log_info!("suggestions", "session={sid} suggestion via {}/{}: in={} out={} usd={usd:.5}", target.provider.id(), target.model, r.input_tokens, r.output_tokens);
                    if abort.aborted() {
                        self.skip_now(sid, Skip::Superseded);
                        return Ok(());
                    }
                    // The chat may have been renamed while the call ran (Codex names a new chat mid-turn).
                    let now = self.resolve(sid);
                    let live = self.port.live(&now);
                    let newer = live.as_ref().is_some_and(|l| l.running || matches!((&turn_id, &l.turn_id), (Some(a), Some(b)) if a != b));
                    if newer {
                        self.skip_now(&now, Skip::Superseded);
                        return Ok(());
                    }
                    self.with_effects(|st, fx| self.offer(st, fx, &now, turn_id.clone(), &r.text, Source::OneShot));
                    return Ok(());
                }
                Err(e) => match e.code {
                    ErrorCode::Aborted => {
                        self.skip_now(sid, Skip::Superseded);
                        return Ok(());
                    }
                    ErrorCode::NoAccount | ErrorCode::RateLimited | ErrorCode::ProviderUnavailable => {
                        self.targets.bench(target.provider.id());
                        log_warn!("suggestions", "session={sid} {} cannot answer suggestions for now ({})", target.provider.id(), e.code.as_str());
                        continue;
                    }
                    ErrorCode::Other => return Err(e.message),
                },
            }
        }
        self.skip_now(sid, Skip::NoProvider);
        Ok(())
    }

    fn offer(&self, st: &mut State, fx: &mut Vec<Effect>, sid: &str, turn_id: Option<String>, raw: &str, source: Source) {
        // Said at info, unlike the other skips: an answer was paid for and nothing is shown, and "the model gave none" is
        // the usual reason a person turn shows no suggestion — the log is the only place that tells it from a bug (ppm/153).
        let text = match filter::clean(raw, &|t| self.port.held_secret_in(t, sid)) {
            Ok(text) => text,
            Err(why @ (Rejection::Empty | Rejection::Placeholder)) => {
                log_info!("suggestions", "session={sid} no suggestion: the {source:?} answer gave none ({why:?})");
                return self.skip(st, sid, Skip::Empty);
            }
            Err(why) => {
                log_info!("suggestions", "session={sid} no suggestion: the {source:?} answer was filtered out ({why:?})");
                return self.skip(st, sid, Skip::Filtered);
            }
        };
        self.withdraw(st, fx, sid);
        let s = Shown { id: (self.new_id)(), session_id: sid.to_owned(), turn_id, text, source, used: false };
        st.shown.insert(sid.to_owned(), s.clone());
        st.last_skip.remove(sid);
        let mut event = json!({"type": "next_message_suggestion", "sessionId": sid, "id": s.id, "text": s.text});
        if let Some(turn_id) = &s.turn_id {
            event["turnId"] = json!(turn_id);
        }
        fx.push(Effect::Publish(sid.to_owned(), event));
        fx.push(Effect::News(News::Suggested(s)));
    }

    /// Something newer happened in the chat: drop what is shown and stop what is being asked.
    fn withdraw(&self, st: &mut State, fx: &mut Vec<Effect>, sid: &str) {
        if let Some(a) = st.inflight.get(sid) {
            a.abort();
        }
        // A native suggestion held for a turn that is now over belongs to no turn.
        st.early_native.remove(sid);
        st.awaiting_native.remove(sid);
        let Some(s) = st.shown.remove(sid) else { return };
        if !s.used {
            st.budget.unused();
        }
        fx.push(Effect::Publish(sid.to_owned(), json!({"type": "next_message_suggestion_cleared", "sessionId": sid, "id": s.id})));
        fx.push(Effect::News(News::Cleared { session_id: sid.to_owned(), id: s.id }));
    }

    /// Where a chat lives now, following any renames since a call for it started.
    fn resolve(&self, sid: &str) -> String {
        let st = self.state.lock().unwrap();
        let mut id = sid.to_owned();
        for _ in 0..8 {
            match st.renamed_to.get(&id) {
                Some(next) => id = next.clone(),
                None => break,
            }
        }
        id
    }

    fn renamed(&self, old_id: &str, new_id: &str) {
        let mut st = self.state.lock().unwrap();
        if old_id != new_id {
            st.renamed_to.insert(old_id.to_owned(), new_id.to_owned());
            st.rename_order.push_back(old_id.to_owned());
        }
        if st.rename_order.len() > MAX_RENAMES {
            if let Some(oldest) = st.rename_order.pop_front() {
                st.renamed_to.remove(&oldest);
            }
        }
        st.buffer.rename(old_id, new_id);
        if let Some(mut s) = st.shown.remove(old_id) {
            s.session_id = new_id.to_owned();
            st.shown.insert(new_id.to_owned(), s);
        }
        if let Some(a) = st.inflight.remove(old_id) {
            st.inflight.insert(new_id.to_owned(), a);
        }
        if let Some(w) = st.awaiting_native.remove(old_id) {
            st.awaiting_native.insert(new_id.to_owned(), w);
        }
        if let Some(e) = st.early_native.remove(old_id) {
            st.early_native.insert(new_id.to_owned(), e);
        }
    }

    /// Runs `f` under the state lock, then publishes and tells listeners what it decided, with the lock released.
    fn with_effects(&self, f: impl FnOnce(&mut State, &mut Vec<Effect>)) {
        let mut fx = Vec::new();
        {
            let mut st = self.state.lock().unwrap();
            f(&mut st, &mut fx);
        }
        for effect in fx {
            match effect {
                Effect::Publish(sid, event) => self.port.publish(&sid, event),
                Effect::News(news) => {
                    let listeners: Vec<Listener> = self.listeners.lock().unwrap().iter().map(|(_, l)| l.clone()).collect();
                    for l in listeners {
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| l(&news))).is_err() {
                            log_warn!("suggestions", "a suggestion listener failed");
                        }
                    }
                }
            }
        }
    }
}
