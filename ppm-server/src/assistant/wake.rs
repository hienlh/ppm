//! The one door through which PPM starts an Assistant turn on its own (`assistant-wake-queue.ts`). Sources (watches,
//! restart news, manager news, the digest) keep their news; the queue decides when a turn may carry it: at most
//! `WAKE_TURNS_PER_HOUR` per Assistant session (kept across restarts), never while that session runs a turn or shows
//! a card, never in quiet hours unless something urgent waits, and after a failed turn only once the retry delay is
//! over. News held back goes into the next turn together. News marked `cap_exempt` (restart news) may still start a
//! turn past the cap, alone, and counts toward it.
//!
//! A turn counts its news delivered only when it ends with an answer; a failed turn is reported to each source, which
//! counts attempts and gives up its own way; one the user stopped closes the news without a retry.
//! Everything outside is injected (`WakeDeps`): the chat engine's `ChatControl`, the lifecycle bus, the clock, quiet
//! hours, the turn log, so the unit tests below run it with a fake clock and fake control.
//!
//! Lock order (the same for the whole crate, see `chat::socket`): a chat's `state`, then its `preview` or `cards`, then this
//! queue's state, then the chats map. A chat holding its state may ask `reporting`, so while this queue holds its state it
//! calls nothing outside it: no source, no `canon` (which reads the chats), no control, no quiet-hours read. Look those up
//! before taking the state or after dropping it. Only the clock and the turn log (a settings row) are read under it.
use super::telegram::ports::{ChatControl, Lifecycle, Outcome, WakeError, WakeSend};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::broadcast;

pub const WAKE_TURNS_PER_HOUR: usize = 6;
pub const WATCH_OPENER: &str = "[PPM] News about a chat you asked me to watch — details are in the context.";
pub const NEWS_OPENER: &str = "[PPM] News from manager chats — details are in the context.";
pub const RESTART_OPENER: &str = "[PPM] PPM restarted — details are in the context.";
const HOUR_MS: i64 = 3_600_000;

#[derive(Clone, Debug, PartialEq)]
pub struct WakeItem {
    /// Unique within its source.
    pub key: String,
    pub at: i64,
    /// Starts a turn during quiet hours.
    pub urgent: bool,
    /// Starts a turn past the hourly cap; such a turn carries only news marked so.
    pub cap_exempt: bool,
    pub watch: Option<Value>,
    pub news: Option<Value>,
}

pub trait WakeSource: Send + Sync {
    fn name(&self) -> &'static str;
    /// Assistant sessions this source has news for (any id they went by).
    fn sessions(&self) -> Vec<String>;
    /// News waiting for this session, oldest first.
    fn pending(&self, session_id: &str) -> Vec<WakeItem>;
    fn delivered(&self, session_id: &str, items: &[WakeItem], text: &str);
    /// One more failed attempt; true while the items should be tried again.
    fn failed(&self, session_id: &str, items: &[WakeItem], why: &str) -> bool;
    /// The user stopped the turn: the news is over.
    fn ended(&self, session_id: &str, items: &[WakeItem], by: &str);
    /// Called on every tick before the queue looks for news (expiries).
    fn expire(&self) {}
}

/// Where the wake-turn times are kept across restarts (a settings row in production).
pub trait TurnLog: Send + Sync {
    fn load(&self) -> Option<String>;
    fn save(&self, json: &str);
}

#[derive(Default)]
pub struct MemoryTurnLog(Mutex<Option<String>>);
impl TurnLog for MemoryTurnLog {
    fn load(&self) -> Option<String> {
        self.0.lock().unwrap().clone()
    }
    fn save(&self, json: &str) {
        *self.0.lock().unwrap() = Some(json.to_owned());
    }
}

pub struct WakeDeps {
    pub control: Arc<dyn ChatControl>,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub provider: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    /// The id a session goes by now (`resolveMigratedSession`).
    pub canon: Arc<dyn Fn(&str) -> String + Send + Sync>,
    /// Quiet hours; an `Err` counts as quiet.
    pub quiet: Arc<dyn Fn() -> Result<bool, String> + Send + Sync>,
    pub turn_log: Arc<dyn TurnLog>,
    /// News found the Assistant mid-turn: a `send_to_session` wait it stands in ends.
    pub interrupt_waits: Arc<dyn Fn(&str) + Send + Sync>,
    pub tick: Duration,
    pub retry_delay_ms: i64,
    pub turn_timeout_ms: i64,
}

impl WakeDeps {
    pub fn new(control: Arc<dyn ChatControl>, now: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self {
            control,
            now,
            provider: Arc::new(|_| None),
            canon: Arc::new(|id| id.to_owned()),
            quiet: Arc::new(|| Ok(false)),
            turn_log: Arc::new(MemoryTurnLog::default()),
            interrupt_waits: Arc::new(|_| {}),
            tick: Duration::from_secs(30),
            retry_delay_ms: 60_000,
            turn_timeout_ms: 20 * 60_000,
        }
    }
}

#[derive(Clone)]
struct End {
    outcome: Outcome,
    final_text: Option<String>,
    error: Option<String>,
    cancelled_by: Option<String>,
}

struct Turn {
    /// Which dispatch this is, so `pump` finds its own turn again after the send even if a migration moved it to another
    /// key meanwhile, and never takes a turn some other dispatch put under the same key for its own.
    dispatch: u64,
    batch: Vec<(Arc<dyn WakeSource>, Vec<WakeItem>)>,
    started_at: i64,
    sent: bool,
    early_end: Option<End>,
}

#[derive(Default)]
struct State {
    sources: Vec<Arc<dyn WakeSource>>,
    turns: HashMap<String, Turn>,
    times: Option<HashMap<String, Vec<i64>>>,
    retry_at: HashMap<String, i64>,
    handles: Vec<tokio::task::JoinHandle<()>>,
    running: bool,
    next_dispatch: u64,
}

struct Inner {
    deps: WakeDeps,
    st: Mutex<State>,
}

#[derive(Clone)]
pub struct WakeQueue(Arc<Inner>);

/// A queue reference that does not keep the queue alive: what a source the queue holds may keep of it.
#[derive(Clone)]
pub struct WeakWakeQueue(Weak<Inner>);

impl WeakWakeQueue {
    pub fn upgrade(&self) -> Option<WakeQueue> {
        self.0.upgrade().map(WakeQueue)
    }
}

fn first_line(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.chars().count() > max {
        format!("{}…", line.chars().take(max - 1).collect::<String>())
    } else {
        line.to_owned()
    }
}

impl WakeQueue {
    pub fn new(deps: WakeDeps) -> Self {
        Self(Arc::new(Inner { deps, st: Mutex::default() }))
    }

    pub fn downgrade(&self) -> WeakWakeQueue {
        WeakWakeQueue(Arc::downgrade(&self.0))
    }

    pub fn add_source(&self, source: Arc<dyn WakeSource>) {
        let mut st = self.0.st.lock().unwrap();
        st.sources.retain(|s| s.name() != source.name());
        st.sources.push(source);
    }

    /// Subscribes to the bus and starts the clock; calling it twice changes nothing.
    pub fn start(&self, mut rx: broadcast::Receiver<Lifecycle>) {
        {
            let mut st = self.0.st.lock().unwrap();
            if st.running {
                return;
            }
            st.running = true;
        }
        let me = self.clone();
        let bus = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => me.on_event(event),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        let me = self.clone();
        let clock = tokio::spawn(async move {
            let mut every = tokio::time::interval(me.0.deps.tick);
            every.tick().await;
            loop {
                every.tick().await;
                me.tick();
            }
        });
        self.0.st.lock().unwrap().handles = vec![bus, clock];
    }

    pub fn stop(&self) {
        let mut st = self.0.st.lock().unwrap();
        st.running = false;
        for h in st.handles.drain(..) {
            h.abort();
        }
        st.turns.clear();
    }

    /// Whether a turn the queue started is running in this session now.
    pub fn reporting(&self, session_id: &str) -> bool {
        let id = (self.0.deps.canon)(session_id);
        self.0.st.lock().unwrap().turns.get(&id).is_some_and(|t| t.sent)
    }

    /// The items from `source` that the running wake turn of this session carries.
    pub fn carried_items(&self, session_id: &str, source: &str) -> Vec<WakeItem> {
        let id = (self.0.deps.canon)(session_id);
        let st = self.0.st.lock().unwrap();
        match st.turns.get(&id) {
            Some(t) if t.sent => t.batch.iter().filter(|(s, _)| s.name() == source).flat_map(|(_, i)| i.clone()).collect(),
            _ => vec![],
        }
    }

    /// Looks for news once the current event has played out.
    pub fn schedule(&self, session_id: &str) {
        let (me, id) = (self.clone(), session_id.to_owned());
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            me.pump(&id).await;
        });
    }

    fn times(&self, st: &mut State) {
        if st.times.is_some() {
            return;
        }
        let mut map = HashMap::new();
        if let Some(Value::Object(raw)) = self.0.deps.turn_log.load().and_then(|r| serde_json::from_str::<Value>(&r).ok()) {
            for (id, list) in raw {
                if let Value::Array(list) = list {
                    map.insert(id, list.iter().filter_map(Value::as_i64).collect());
                }
            }
        }
        st.times = Some(map);
    }

    fn save_times(&self, st: &mut State) {
        let cutoff = (self.0.deps.now)() - HOUR_MS;
        let out: serde_json::Map<String, Value> = st
            .times
            .iter()
            .flatten()
            .filter_map(|(id, list)| {
                let kept: Vec<i64> = list.iter().copied().filter(|t| *t > cutoff).collect();
                (!kept.is_empty()).then(|| (id.clone(), Value::from(kept)))
            })
            .collect();
        self.0.deps.turn_log.save(&Value::Object(out).to_string());
    }

    pub async fn pump(&self, session_id: &str) {
        let d = &self.0.deps;
        let id = (d.canon)(session_id);
        let sources = {
            let st = self.0.st.lock().unwrap();
            if !st.running || st.turns.contains_key(&id) {
                return;
            }
            st.sources.clone()
        };
        // Sources and quiet hours are asked with the queue's state released (see the lock order at the top).
        let mut batch: Vec<(Arc<dyn WakeSource>, Vec<WakeItem>)> =
            sources.iter().map(|s| (s.clone(), s.pending(&id))).filter(|(_, i)| !i.is_empty()).collect();
        if batch.is_empty() {
            return;
        }
        let quiet = (d.quiet)().unwrap_or(true);
        let (batch, now) = {
            let mut st = self.0.st.lock().unwrap();
            if !st.running || st.turns.contains_key(&id) {
                return;
            }
            let now = (d.now)();
            if st.retry_at.get(&id).copied().unwrap_or(0) > now {
                return;
            }
            self.times(&mut st);
            let recent = {
                let times = st.times.as_mut().unwrap();
                let list = times.entry(id.clone()).or_default();
                list.retain(|t| *t > now - HOUR_MS);
                list.len()
            };
            if recent >= WAKE_TURNS_PER_HOUR {
                // Past the cap only news exempt from it goes, alone: the rest keeps waiting for the hour to pass.
                batch = batch
                    .into_iter()
                    .map(|(s, i)| (s, i.into_iter().filter(|x| x.cap_exempt).collect::<Vec<_>>()))
                    .filter(|(_, i)| !i.is_empty())
                    .collect();
                if batch.is_empty() {
                    return;
                }
            }
            let urgent = batch.iter().any(|(_, i)| i.iter().any(|x| x.urgent));
            if !urgent && quiet {
                return;
            }
            (batch, now)
        };
        let live = d.control.live_state(&id);
        if let Some(l) = &live {
            if l.running || l.card {
                // The turn's end brings this back; a wait would hold that end off until it ran out.
                if l.running {
                    (d.interrupt_waits)(&id);
                }
                return;
            }
        }
        let items: Vec<&WakeItem> = batch.iter().flat_map(|(_, i)| i.iter()).collect();
        let watch_events: Vec<Value> = items.iter().filter_map(|i| i.watch.clone()).collect();
        let wake_news: Vec<Value> = items.iter().filter_map(|i| i.news.clone()).collect();
        let opener = if !watch_events.is_empty() {
            WATCH_OPENER
        } else if wake_news.iter().all(|n| n["kind"] == "restart") {
            RESTART_OPENER
        } else if wake_news.iter().all(|n| n["kind"] == "ai_message") {
            crate::ai_messages::wake_source::OPENER
        } else {
            NEWS_OPENER
        };
        let provider_id = (d.provider)(&id).or(live.and_then(|l| l.provider_id)).unwrap_or_else(|| "claude".into());
        // A turn of this chat may still be keyed by an id the chat had before a rename: `canon` answers the new id as soon
        // as the chats know it, while the queue moves its keys only when `Migrated` arrives. And this chat may have been
        // renamed since this pump resolved `id`. So the chat's id now and every key are resolved together, with the state
        // released, and the reservation is made only if the queue still runs and its keys did not change meanwhile (else
        // resolved again). A pump that finds its chat renamed starts over under the new id: what it gathered was for the old.
        let dispatch = loop {
            let keys: Vec<String> = {
                let st = self.0.st.lock().unwrap();
                if !st.running {
                    return;
                }
                st.turns.keys().cloned().collect()
            };
            let current = (d.canon)(&id);
            let ours = keys.iter().any(|k| *k == current || (d.canon)(k) == current);
            let mut st = self.0.st.lock().unwrap();
            if !st.running {
                return;
            }
            if st.turns.len() != keys.len() || keys.iter().any(|k| !st.turns.contains_key(k)) {
                continue;
            }
            if ours {
                return;
            }
            if current != id {
                drop(st);
                self.schedule(&current);
                return;
            }
            st.next_dispatch += 1;
            let dispatch = st.next_dispatch;
            st.turns.insert(id.clone(), Turn { dispatch, batch: batch.clone(), started_at: now, sent: false, early_end: None });
            break dispatch;
        };
        // The renamed id is looked up before the queue's state is taken again: `canon` reads the chats.
        let result = d
            .control
            .send_wake(WakeSend { session_id: id.clone(), opener, provider_id, watch_events, wake_news })
            .await
            .map(|current| (d.canon)(&current));
        let mut st = self.0.st.lock().unwrap();
        // This dispatch's turn, wherever it is now: a `Migrated` during the send or the `canon` above moved it to the new id.
        let Some(key) = st.turns.iter().find(|(_, t)| t.dispatch == dispatch).map(|(k, _)| k.clone()) else {
            return; // stopped meanwhile
        };
        match result {
            Err(WakeError::Busy) => {
                // The turn or card in the way ends with an event that brings this back.
                st.turns.remove(&key);
            }
            Err(WakeError::Other(e)) => {
                st.turns.remove(&key);
                drop(st);
                self.record_failure(&key, &batch, &format!("the wake turn could not start: {e}"));
            }
            Ok(current) => {
                let mut turn = st.turns.remove(&key).unwrap();
                turn.sent = true;
                // A migration seen while the lock was released is newer than what the send answered.
                let target = if key != id { key.clone() } else { current };
                if target != key {
                    Self::move_keys(&mut st, &key, &target);
                }
                st.times.as_mut().unwrap().entry(target.clone()).or_default().push(now);
                self.save_times(&mut st);
                let early = turn.early_end.take();
                st.turns.insert(target.clone(), turn);
                if let Some(end) = early {
                    drop(st);
                    self.finish(&target, end);
                }
            }
        }
    }

    /// Gives up on silent turns, lets sources expire news, and starts turns held back by the cap or a failure.
    pub fn tick(&self) {
        let d = &self.0.deps;
        let (sources, timed_out) = {
            let mut st = self.0.st.lock().unwrap();
            if !st.running {
                return;
            }
            let now = (d.now)();
            let stale: Vec<String> =
                st.turns.iter().filter(|(_, t)| t.sent && now - t.started_at >= d.turn_timeout_ms).map(|(id, _)| id.clone()).collect();
            let timed_out: Vec<(String, Vec<(Arc<dyn WakeSource>, Vec<WakeItem>)>)> =
                stale.into_iter().filter_map(|id| st.turns.remove(&id).map(|t| (id, t.batch))).collect();
            (st.sources.clone(), timed_out)
        };
        for s in &sources {
            s.expire();
        }
        for (id, batch) in timed_out {
            self.record_failure(&id, &batch, "the wake turn never ended");
        }
        let mut sessions: Vec<String> = sources.iter().flat_map(|s| s.sessions()).map(|s| (d.canon)(&s)).collect();
        sessions.sort();
        sessions.dedup();
        for id in sessions {
            self.schedule(&id);
        }
    }

    fn on_event(&self, event: Lifecycle) {
        match event {
            Lifecycle::ApprovalResolved { session_id, .. } => self.schedule(&(self.0.deps.canon)(&session_id)),
            Lifecycle::TurnEnded { session_id, outcome, final_text, error, cancelled_by, .. } => {
                let id = (self.0.deps.canon)(&session_id);
                let end = End { outcome, final_text, error, cancelled_by };
                let mut st = self.0.st.lock().unwrap();
                match st.turns.get_mut(&id) {
                    Some(t) if !t.sent => t.early_end = Some(end),
                    Some(_) => {
                        drop(st);
                        self.finish(&id, end);
                    }
                    // A session that just went idle may have news waiting for it.
                    None => {
                        drop(st);
                        self.schedule(&id);
                    }
                }
            }
            Lifecycle::Migrated { old_session_id, new_session_id } => {
                let mut st = self.0.st.lock().unwrap();
                Self::move_keys(&mut st, &old_session_id, &new_session_id);
            }
            _ => {}
        }
    }

    fn finish(&self, id: &str, end: End) {
        let Some(turn) = self.0.st.lock().unwrap().turns.remove(id) else { return };
        let text = end.final_text.as_deref().map(str::trim).filter(|t| !t.is_empty());
        if let (Outcome::Done, Some(text)) = (&end.outcome, text) {
            self.0.st.lock().unwrap().retry_at.remove(id);
            for (s, items) in &turn.batch {
                s.delivered(id, items, text);
            }
        } else if let Some(by) = &end.cancelled_by {
            self.0.st.lock().unwrap().retry_at.remove(id);
            for (s, items) in &turn.batch {
                s.ended(id, items, by);
            }
        } else {
            let why = if end.outcome == Outcome::Done {
                "it ended without an answer".to_owned()
            } else {
                format!("it {}{}", if end.outcome == Outcome::Stopped { "stopped" } else { "failed" }, end.error.as_deref().map(|e| format!(": {}", first_line(e, 200))).unwrap_or_default())
            };
            self.record_failure(id, &turn.batch, &format!("the wake turn did not report: {why}"));
        }
        self.schedule(id);
    }

    fn record_failure(&self, id: &str, batch: &[(Arc<dyn WakeSource>, Vec<WakeItem>)], why: &str) {
        log_info!("assistant-wake", "session={id} {why}");
        let mut retry = false;
        for (s, items) in batch {
            if s.failed(id, items, why) {
                retry = true;
            }
        }
        if retry {
            let at = (self.0.deps.now)() + self.0.deps.retry_delay_ms;
            self.0.st.lock().unwrap().retry_at.insert(id.to_owned(), at);
        }
    }

    /// Moves what the queue keeps under a chat's old id to its new one, over whatever is there, as the TypeScript queue
    /// does (`onMigrated`): a turn it replaces leaves its news with its sources, which offer it again (the
    /// `rename-onto-turn` trace). The queue itself never starts a second turn for one chat (`pump`).
    fn move_keys(st: &mut State, old: &str, new: &str) {
        if let Some(t) = st.turns.remove(old) {
            st.turns.insert(new.to_owned(), t);
        }
        if let Some(times) = st.times.as_mut() {
            if let Some(v) = times.remove(old) {
                times.insert(new.to_owned(), v);
            }
        }
        if let Some(v) = st.retry_at.remove(old) {
            st.retry_at.insert(new.to_owned(), v);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::assistant::telegram::ports::{BoxFut, Delivery, Live, SendRequest};
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    #[derive(Default)]
    pub struct FakeControl {
        pub live: Mutex<Option<Live>>,
        pub sent: Mutex<Vec<(String, &'static str, usize, usize)>>,
        pub next: Mutex<Option<Result<String, WakeError>>>,
    }
    impl ChatControl for FakeControl {
        fn send_user_message(&self, _: SendRequest) -> BoxFut<Result<Delivery, String>> {
            Box::pin(async { Ok(Delivery::Started) })
        }
        fn cancel_turn(&self, _: &str, _: &'static str) -> BoxFut<bool> {
            Box::pin(async { false })
        }
        fn is_running(&self, _: &str) -> bool {
            false
        }
        fn live_state(&self, _: &str) -> Option<Live> {
            self.live.lock().unwrap().clone()
        }
        fn send_wake(&self, r: WakeSend) -> BoxFut<Result<String, WakeError>> {
            self.sent.lock().unwrap().push((r.session_id.clone(), r.opener, r.watch_events.len(), r.wake_news.len()));
            let answer = self.next.lock().unwrap().take().unwrap_or(Ok(r.session_id));
            Box::pin(async move { answer })
        }
    }

    #[derive(Default)]
    pub struct FakeSource {
        pub items: Mutex<Vec<WakeItem>>,
        pub delivered: Mutex<Vec<(String, String)>>,
        pub failed: Mutex<usize>,
        pub ended: Mutex<Vec<String>>,
        pub retry: Mutex<bool>,
    }
    impl FakeSource {
        pub fn item(key: &str, urgent: bool, exempt: bool) -> WakeItem {
            WakeItem { key: key.into(), at: 0, urgent, cap_exempt: exempt, watch: Some(serde_json::json!({"watchId":key})), news: None }
        }
    }
    impl WakeSource for FakeSource {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn sessions(&self) -> Vec<String> {
            if self.items.lock().unwrap().is_empty() { vec![] } else { vec!["a1".into()] }
        }
        fn pending(&self, _: &str) -> Vec<WakeItem> {
            self.items.lock().unwrap().clone()
        }
        fn delivered(&self, id: &str, items: &[WakeItem], text: &str) {
            self.items.lock().unwrap().retain(|i| !items.iter().any(|d| d.key == i.key));
            self.delivered.lock().unwrap().push((id.into(), text.into()));
        }
        fn failed(&self, _: &str, _: &[WakeItem], _: &str) -> bool {
            *self.failed.lock().unwrap() += 1;
            *self.retry.lock().unwrap()
        }
        fn ended(&self, _: &str, items: &[WakeItem], by: &str) {
            self.items.lock().unwrap().retain(|i| !items.iter().any(|d| d.key == i.key));
            self.ended.lock().unwrap().push(by.into());
        }
    }

    pub struct Rig {
        pub queue: WakeQueue,
        pub control: Arc<FakeControl>,
        pub source: Arc<FakeSource>,
        pub clock: Arc<AtomicI64>,
        pub quiet: Arc<Mutex<bool>>,
        pub waits: Arc<AtomicUsize>,
        pub log: Arc<MemoryTurnLog>,
        pub tx: broadcast::Sender<Lifecycle>,
    }
    pub fn rig_with(log: Arc<MemoryTurnLog>) -> Rig {
        rig_custom(log, |_| {})
    }
    fn rig_custom(log: Arc<MemoryTurnLog>, customize: impl FnOnce(&mut WakeDeps)) -> Rig {
        let control = Arc::new(FakeControl::default());
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let quiet = Arc::new(Mutex::new(false));
        let waits = Arc::new(AtomicUsize::new(0));
        let mut deps = WakeDeps::new(control.clone(), { let c = clock.clone(); Arc::new(move || c.load(Ordering::SeqCst)) });
        let q = quiet.clone();
        deps.quiet = Arc::new(move || Ok(*q.lock().unwrap()));
        let w = waits.clone();
        deps.interrupt_waits = Arc::new(move |_| { w.fetch_add(1, Ordering::SeqCst); });
        deps.turn_log = log.clone();
        customize(&mut deps);
        let queue = WakeQueue::new(deps);
        let source = Arc::new(FakeSource::default());
        queue.add_source(source.clone());
        let (tx, rx) = broadcast::channel(32);
        queue.start(rx);
        Rig { queue, control, source, clock, quiet, waits, log, tx }
    }
    pub fn rig() -> Rig {
        rig_with(Arc::new(MemoryTurnLog::default()))
    }
    pub fn done(text: &str) -> Lifecycle {
        Lifecycle::TurnEnded {
            session_id: "a1".into(), outcome: Outcome::Done, final_text: Some(text.into()), error: None, cancelled_by: None,
            turn_still_running: false, origin: Some("watch".into()), stop: None,
        }
    }
    async fn settle() {
        for _ in 0..5 {
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    #[tokio::test]
    async fn news_starts_a_turn_and_an_answer_delivers_it() {
        let r = rig();
        r.source.items.lock().unwrap().push(FakeSource::item("w1", false, false));
        r.queue.pump("a1").await;
        assert_eq!(*r.control.sent.lock().unwrap(), [("a1".to_owned(), WATCH_OPENER, 1, 0)]);
        assert!(r.queue.reporting("a1"));
        assert_eq!(r.queue.carried_items("a1", "fake").len(), 1);
        r.tx.send(done("  All good.  ")).unwrap();
        settle().await;
        assert_eq!(*r.source.delivered.lock().unwrap(), [("a1".to_owned(), "All good.".to_owned())]);
        assert!(!r.queue.reporting("a1"));
        r.queue.pump("a1").await;
        assert_eq!(r.control.sent.lock().unwrap().len(), 1, "delivered news is not told twice");
    }

    #[tokio::test]
    async fn quiet_hours_hold_everything_but_urgent_news() {
        let r = rig();
        *r.quiet.lock().unwrap() = true;
        r.source.items.lock().unwrap().push(FakeSource::item("w1", false, false));
        r.queue.pump("a1").await;
        assert!(r.control.sent.lock().unwrap().is_empty());
        r.source.items.lock().unwrap().push(FakeSource::item("w2", true, false));
        r.queue.pump("a1").await;
        assert_eq!(r.control.sent.lock().unwrap()[0].2, 2, "the held news goes with the urgent one");
    }

    /// A chat holding its state asks `reporting` (lock order at the top of the file), so `pump` calls nothing while it holds
    /// the queue's state: not a source, not quiet hours, not `canon` (which reads the chats), including the `canon` of a start
    /// the provider renamed. Each of them notes whether the queue's state is held at the moment it is called.
    #[tokio::test]
    async fn pump_calls_out_only_with_the_queue_state_released() {
        type Note = Arc<dyn Fn(&'static str) + Send + Sync>;
        let cell: Arc<std::sync::OnceLock<WeakWakeQueue>> = Default::default();
        let held: Arc<Mutex<Vec<&'static str>>> = Default::default();
        let note: Note = {
            let (cell, held) = (cell.clone(), held.clone());
            Arc::new(move |who| {
                let queue = cell.get().and_then(WeakWakeQueue::upgrade).expect("the queue is set");
                if queue.0.st.try_lock().is_err() {
                    held.lock().unwrap().push(who);
                }
            })
        };
        struct Asks(Note);
        impl WakeSource for Asks {
            fn name(&self) -> &'static str {
                "asks"
            }
            fn sessions(&self) -> Vec<String> {
                vec![]
            }
            fn pending(&self, _: &str) -> Vec<WakeItem> {
                (self.0)("pending");
                vec![FakeSource::item("w1", false, false)]
            }
            fn delivered(&self, _: &str, _: &[WakeItem], _: &str) {}
            fn failed(&self, _: &str, _: &[WakeItem], _: &str) -> bool {
                false
            }
            fn ended(&self, _: &str, _: &[WakeItem], _: &str) {}
        }
        let control = Arc::new(FakeControl::default());
        *control.next.lock().unwrap() = Some(Ok("a2".into()));
        let mut deps = WakeDeps::new(control.clone(), Arc::new(|| 1_000_000));
        let n = note.clone();
        deps.canon = Arc::new(move |id| {
            n("canon");
            id.to_owned()
        });
        let n = note.clone();
        deps.quiet = Arc::new(move || {
            n("quiet");
            Ok(false)
        });
        let queue = WakeQueue::new(deps);
        let _ = cell.set(queue.downgrade());
        queue.add_source(Arc::new(Asks(note)));
        let (_tx, rx) = broadcast::channel(8);
        queue.start(rx);
        queue.pump("a1").await;
        assert_eq!(control.sent.lock().unwrap().len(), 1, "the turn started");
        assert!(queue.reporting("a2") && !queue.reporting("a1"), "the turn is kept under the id the provider gave it");
        assert!(held.lock().unwrap().is_empty(), "called under the queue's state: {:?}", held.lock().unwrap());
    }

    /// The post-send `canon` runs with the queue's state released, so a `Migrated` can move the unsent turn meanwhile. `pump`
    /// must find its own dispatch at the new key and mark it sent there: not take it for stopped, which left an unsent turn
    /// at the new id that nothing ever ended (`reporting` false, `tick` expiring only sent turns, every later pump refused).
    #[tokio::test]
    async fn a_migration_during_the_post_send_canon_keeps_the_turn_it_moved() {
        use std::sync::mpsc;
        let control = Arc::new(FakeControl::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let (reached_tx, reached) = mpsc::channel::<()>();
        let (release, release_rx) = mpsc::channel::<()>();
        let (reached_tx, release_rx) = (Mutex::new(reached_tx), Mutex::new(release_rx));
        let mut deps = WakeDeps::new(control.clone(), Arc::new(|| 1_000_000));
        let c = calls.clone();
        deps.canon = Arc::new(move |id| {
            // The third call (after `pump`'s entry and its reservation) is `pump`'s own after the send answered "a1": it
            // waits there until the test lets it go.
            if c.fetch_add(1, Ordering::SeqCst) == 2 {
                reached_tx.lock().unwrap().send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
            }
            if id == "a1" && c.load(Ordering::SeqCst) > 2 { "a2".into() } else { id.to_owned() }
        });
        let queue = WakeQueue::new(deps);
        let source = Arc::new(FakeSource::default());
        queue.add_source(source.clone());
        let (_tx, rx) = broadcast::channel(8);
        queue.start(rx);
        source.items.lock().unwrap().push(FakeSource::item("w1", false, false));
        let q = queue.clone();
        let pumping = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(q.pump("a1"));
        });
        reached.recv_timeout(Duration::from_secs(10)).expect("pump reached its post-send canon");
        queue.on_event(Lifecycle::Migrated { old_session_id: "a1".into(), new_session_id: "a2".into() });
        release.send(()).unwrap();
        pumping.join().unwrap();
        assert_eq!(control.sent.lock().unwrap().len(), 1, "the turn started");
        assert!(queue.reporting("a2"), "the moved turn is the one that was sent");
        assert_eq!(queue.carried_items("a2", "fake").len(), 1);
        let ended = |id: &str| Lifecycle::TurnEnded {
            session_id: id.into(), outcome: Outcome::Done, final_text: Some("Noted.".into()), error: None, cancelled_by: None,
            turn_still_running: false, origin: Some("watch".into()), stop: None,
        };
        queue.on_event(ended("a2"));
        settle().await;
        assert_eq!(*source.delivered.lock().unwrap(), [("a2".to_owned(), "Noted.".to_owned())], "its answer delivers the news");
        assert!(!queue.reporting("a2"), "and ends it");
        source.items.lock().unwrap().push(FakeSource::item("w2", false, false));
        queue.pump("a2").await;
        assert_eq!(control.sent.lock().unwrap().len(), 2, "the next news starts a turn: nothing is left in the way");
        assert!(queue.reporting("a2"));
    }

    #[tokio::test]
    async fn the_hourly_cap_holds_news_but_exempt_news_goes_alone_and_the_cap_survives_a_restart() {
        let r = rig();
        for n in 0..WAKE_TURNS_PER_HOUR {
            r.source.items.lock().unwrap().push(FakeSource::item(&format!("w{n}"), false, false));
            r.queue.pump("a1").await;
            r.tx.send(done("ok")).unwrap();
            settle().await;
        }
        assert_eq!(r.control.sent.lock().unwrap().len(), WAKE_TURNS_PER_HOUR);
        r.source.items.lock().unwrap().push(FakeSource::item("late", false, false));
        r.queue.pump("a1").await;
        assert_eq!(r.control.sent.lock().unwrap().len(), WAKE_TURNS_PER_HOUR, "held by the cap");
        // A restart keeps the count: a new queue on the same log is still capped.
        let again = rig_with(r.log.clone());
        again.clock.store(r.clock.load(Ordering::SeqCst) + 60_000, Ordering::SeqCst);
        again.source.items.lock().unwrap().push(FakeSource::item("late", false, false));
        again.queue.pump("a1").await;
        assert!(again.control.sent.lock().unwrap().is_empty());
        again.source.items.lock().unwrap().push(FakeSource::item("restart", false, true));
        again.queue.pump("a1").await;
        assert_eq!(again.control.sent.lock().unwrap().len(), 1, "exempt news past the cap");
        assert_eq!(again.control.sent.lock().unwrap()[0].2, 1, "and alone");
        // The hour passes.
        again.clock.fetch_add(HOUR_MS + 1, Ordering::SeqCst);
        again.tx.send(done("ok")).unwrap();
        settle().await;
        again.queue.pump("a1").await;
        assert_eq!(again.control.sent.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_busy_session_waits_for_its_turn_to_end_and_its_wait_is_interrupted() {
        let r = rig();
        *r.control.live.lock().unwrap() = Some(Live { running: true, card: false, provider_id: None, turn_id: None });
        r.source.items.lock().unwrap().push(FakeSource::item("w1", false, false));
        r.queue.pump("a1").await;
        assert!(r.control.sent.lock().unwrap().is_empty());
        assert_eq!(r.waits.load(Ordering::SeqCst), 1);
        *r.control.live.lock().unwrap() = Some(Live { running: false, card: true, provider_id: None, turn_id: None });
        r.queue.pump("a1").await;
        assert!(r.control.sent.lock().unwrap().is_empty(), "a card in the way");
        assert_eq!(r.waits.load(Ordering::SeqCst), 1, "a card does not interrupt a wait");
        *r.control.live.lock().unwrap() = None;
        *r.control.next.lock().unwrap() = Some(Err(WakeError::Busy));
        r.queue.pump("a1").await;
        assert!(!r.queue.reporting("a1"), "a refused start leaves nothing running");
        // The turn that was in the way ends: the queue looks again by itself.
        r.tx.send(done("ok")).unwrap();
        settle().await;
        assert_eq!(r.control.sent.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_failed_turn_is_retried_after_the_delay_and_a_stopped_one_is_closed() {
        let r = rig();
        *r.source.retry.lock().unwrap() = true;
        r.source.items.lock().unwrap().push(FakeSource::item("w1", false, false));
        r.queue.pump("a1").await;
        r.tx.send(Lifecycle::TurnEnded {
            session_id: "a1".into(), outcome: Outcome::Failed, final_text: None, error: Some("boom".into()), cancelled_by: None,
            turn_still_running: false, origin: None, stop: None,
        }).unwrap();
        settle().await;
        assert_eq!(*r.source.failed.lock().unwrap(), 1);
        r.queue.pump("a1").await;
        assert_eq!(r.control.sent.lock().unwrap().len(), 1, "inside the retry delay");
        r.clock.fetch_add(61_000, Ordering::SeqCst);
        r.queue.pump("a1").await;
        assert_eq!(r.control.sent.lock().unwrap().len(), 2);
        r.tx.send(Lifecycle::TurnEnded {
            session_id: "a1".into(), outcome: Outcome::Stopped, final_text: None, error: None, cancelled_by: Some("user".into()),
            turn_still_running: false, origin: None, stop: None,
        }).unwrap();
        settle().await;
        assert_eq!(*r.source.ended.lock().unwrap(), ["user"]);
        assert_eq!(*r.source.failed.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn a_turn_that_never_ends_is_given_up_on_and_a_renamed_session_keeps_its_turn() {
        let r = rig();
        r.source.items.lock().unwrap().push(FakeSource::item("w1", false, false));
        *r.control.next.lock().unwrap() = Some(Ok("a2".into()));
        r.queue.pump("a1").await;
        assert!(r.queue.reporting("a2") && !r.queue.reporting("a1"), "the provider renamed it while starting");
        r.clock.fetch_add(21 * 60_000, Ordering::SeqCst);
        r.queue.tick();
        assert_eq!(*r.source.failed.lock().unwrap(), 1);
        assert!(!r.queue.reporting("a2"));
    }

    /// A rig whose `canon` follows `aliases` (an old id to the chat's id now), as the chats answer once they know a rename.
    fn rig_aliased_with(customize: impl FnOnce(&mut WakeDeps)) -> (Rig, Arc<Mutex<HashMap<String, String>>>) {
        let aliases: Arc<Mutex<HashMap<String, String>>> = Default::default();
        let map = aliases.clone();
        let rig = rig_custom(Arc::new(MemoryTurnLog::default()), move |deps| {
            deps.canon = Arc::new(move |id: &str| map.lock().unwrap().get(id).cloned().unwrap_or_else(|| id.to_owned()));
            customize(deps);
        });
        (rig, aliases)
    }
    fn rig_aliased() -> (Rig, Arc<Mutex<HashMap<String, String>>>) {
        rig_aliased_with(|_| {})
    }

    /// The two-alias collision: a chat renamed while its wake turn runs is known by its new id to `canon` (the
    /// chats) before the queue hears `Migrated`. News for the new id must not start a second turn for the same chat beside
    /// the one still keyed by the old id; the one turn is moved by `Migrated` and its end delivers the news once.
    #[tokio::test]
    async fn a_renamed_chat_gets_no_second_wake_turn_before_its_rename_reaches_the_queue() {
        let (r, aliases) = rig_aliased();
        r.source.items.lock().unwrap().push(FakeSource::item("w1", false, false));
        r.queue.pump("a1").await;
        assert_eq!(r.control.sent.lock().unwrap().len(), 1);
        // The chats know the rename; the bus has not delivered `Migrated` yet.
        aliases.lock().unwrap().insert("a1".into(), "a2".into());
        r.queue.pump("a2").await;
        assert_eq!(r.control.sent.lock().unwrap().len(), 1, "no second wake turn for the same chat");
        r.tx.send(Lifecycle::Migrated { old_session_id: "a1".into(), new_session_id: "a2".into() }).unwrap();
        settle().await;
        r.tx.send(done("All good.")).unwrap();
        settle().await;
        assert_eq!(*r.source.delivered.lock().unwrap(), [("a2".to_owned(), "All good.".to_owned())], "delivered once, under the new id");
        assert_eq!(*r.source.failed.lock().unwrap(), 0);
    }

    /// The reverse ordering: a pump that resolved its chat as `a1` is held just before its reservation (in the provider
    /// lookup, with the queue's state released); the chat is renamed to `a2` and a pump for `a2` starts its turn. The held
    /// pump then resolves its chat again, finds it is `a2` with a turn outstanding, and sends nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pump_that_began_before_a_rename_sends_nothing_once_the_new_id_has_its_turn() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let held = Arc::new(Mutex::new(Some((entered_tx, release_rx))));
        let (r, aliases) = rig_aliased_with(move |deps| {
            deps.provider = Arc::new(move |id: &str| {
                if id == "a1" {
                    if let Some((entered, release)) = held.lock().unwrap().take() {
                        entered.send(()).unwrap();
                        release.recv().unwrap();
                    }
                }
                Some("claude".into())
            });
        });
        r.source.items.lock().unwrap().push(FakeSource::item("w1", false, false));
        let queue = r.queue.clone();
        let old = tokio::spawn(async move { queue.pump("a1").await });
        tokio::task::spawn_blocking(move || entered_rx.recv().unwrap()).await.unwrap();
        aliases.lock().unwrap().insert("a1".into(), "a2".into());
        r.queue.pump("a2").await;
        assert_eq!(r.control.sent.lock().unwrap().len(), 1, "the new id starts its turn");
        release_tx.send(()).unwrap();
        old.await.unwrap();
        settle().await;
        assert_eq!(r.control.sent.lock().unwrap().len(), 1, "the pump that began under the old id sends nothing");
    }

    /// A pump that reads an empty queue and is then held while the queue is stopped (which empties it again, so the key
    /// set looks unchanged) reserves and sends nothing: the queue's running state is read again at the reservation.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pump_held_across_a_stop_sends_nothing() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let held = Arc::new(Mutex::new(Some((entered_tx, release_rx))));
        let (r, _aliases) = rig_aliased_with(move |deps| {
            let (held, calls) = (held.clone(), Arc::new(AtomicUsize::new(0)));
            let canon = deps.canon.clone();
            deps.canon = Arc::new(move |id: &str| {
                // The first call is `pump`'s entry; the second, the reservation's own resolution of the chat, comes just
                // after the snapshot of keys.
                if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                    if let Some((entered, release)) = held.lock().unwrap().take() {
                        entered.send(()).unwrap();
                        release.recv().unwrap();
                    }
                }
                canon(id)
            });
        });
        r.source.items.lock().unwrap().push(FakeSource::item("w1", false, false));
        let queue = r.queue.clone();
        let pumping = tokio::spawn(async move { queue.pump("a1").await });
        tokio::task::spawn_blocking(move || entered_rx.recv().unwrap()).await.unwrap();
        r.queue.stop();
        release_tx.send(()).unwrap();
        pumping.await.unwrap();
        assert!(r.control.sent.lock().unwrap().is_empty(), "no wake turn after the queue stopped");
    }
}

/// Replays the scenarios in `tests/contracts/wake-traces` (the golden traces come from the pinned TypeScript queue,
/// `tests/contracts/wake-trace.ts`) and requires the same events, step by step.
#[cfg(test)]
mod wake_trace {
    use super::*;
    use crate::assistant::telegram::ports::{BoxFut, Delivery, Live, SendRequest};
    use serde_json::json;
    use std::sync::atomic::{AtomicI64, Ordering};

    #[derive(Default)]
    struct Shared {
        log: Mutex<Vec<Value>>,
        live: Mutex<Option<Live>>,
        next: Mutex<String>,
    }

    struct Control {
        s: Arc<Shared>,
        tx: broadcast::Sender<Lifecycle>,
    }
    impl ChatControl for Control {
        fn send_user_message(&self, _: SendRequest) -> BoxFut<Result<Delivery, String>> {
            Box::pin(async { Ok(Delivery::Started) })
        }
        fn cancel_turn(&self, _: &str, _: &'static str) -> BoxFut<bool> {
            Box::pin(async { false })
        }
        fn is_running(&self, _: &str) -> bool {
            false
        }
        fn live_state(&self, _: &str) -> Option<Live> {
            self.s.live.lock().unwrap().clone()
        }
        fn send_wake(&self, r: WakeSend) -> BoxFut<Result<String, WakeError>> {
            let key = |v: &Vec<Value>, k: &str| -> Vec<Value> { v.iter().map(|x| x[k].clone()).collect() };
            self.s.log.lock().unwrap().push(json!({
                "e": "send", "id": r.session_id, "text": r.opener,
                "watch": key(&r.watch_events, "watchId"), "news": key(&r.wake_news, "key"),
            }));
            let mode = std::mem::replace(&mut *self.s.next.lock().unwrap(), "ok".into());
            let (tx, id) = (self.tx.clone(), r.session_id.clone());
            Box::pin(async move {
                match mode.as_str() {
                    "busy" => Err(WakeError::Busy),
                    m if m.starts_with("error:") => Err(WakeError::Other(m[6..].to_owned())),
                    m => {
                        if m == "early" {
                            let _ = tx.send(Lifecycle::TurnEnded {
                                session_id: id.clone(), outcome: Outcome::Done, final_text: Some("early answer".into()), error: None,
                                cancelled_by: None, turn_still_running: false, origin: None, stop: None,
                            });
                            // The TypeScript emit is synchronous: the end is heard before the send answers.
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        Ok(m.strip_prefix("rename:").map(str::to_owned).unwrap_or(id))
                    }
                }
            })
        }
    }

    #[derive(Clone)]
    struct Item {
        key: String,
        urgent: bool,
        cap_exempt: bool,
        kind: String,
    }
    struct Source {
        s: Arc<Shared>,
        items: Mutex<Vec<Item>>,
        retry: Mutex<bool>,
    }
    fn keys(list: &[WakeItem]) -> Vec<Value> {
        list.iter().map(|i| json!(i.key)).collect()
    }
    impl Source {
        fn drop_items(&self, list: &[WakeItem]) {
            self.items.lock().unwrap().retain(|i| !list.iter().any(|d| d.key == i.key));
        }
    }
    impl WakeSource for Source {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn sessions(&self) -> Vec<String> {
            if self.items.lock().unwrap().is_empty() { vec![] } else { vec!["a1".into()] }
        }
        fn pending(&self, _: &str) -> Vec<WakeItem> {
            self.items
                .lock()
                .unwrap()
                .iter()
                .map(|i| WakeItem {
                    key: i.key.clone(), at: 0, urgent: i.urgent, cap_exempt: i.cap_exempt,
                    watch: (i.kind == "watch").then(|| json!({"watchId": i.key})),
                    news: (i.kind != "watch").then(|| json!({"kind": i.kind, "key": i.key})),
                })
                .collect()
        }
        fn delivered(&self, id: &str, list: &[WakeItem], text: &str) {
            self.s.log.lock().unwrap().push(json!({"e":"delivered","id":id,"text":text,"keys":keys(list)}));
            self.drop_items(list);
        }
        fn failed(&self, id: &str, list: &[WakeItem], _: &str) -> bool {
            self.s.log.lock().unwrap().push(json!({"e":"failed","id":id,"keys":keys(list)}));
            *self.retry.lock().unwrap()
        }
        fn ended(&self, id: &str, list: &[WakeItem], by: &str) {
            self.s.log.lock().unwrap().push(json!({"e":"ended","id":id,"by":by,"keys":keys(list)}));
            self.drop_items(list);
        }
    }

    async fn replay(scenario: &str) -> Value {
        let scenario: Value = serde_json::from_str(scenario).unwrap();
        let s = Arc::new(Shared { next: Mutex::new("ok".into()), ..Default::default() });
        let (tx, rx) = broadcast::channel(64);
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let quiet = Arc::new(Mutex::new(false));
        let mut deps = WakeDeps::new(Arc::new(Control { s: s.clone(), tx: tx.clone() }), { let c = clock.clone(); Arc::new(move || c.load(Ordering::SeqCst)) });
        { let q = quiet.clone(); deps.quiet = Arc::new(move || Ok(*q.lock().unwrap())); }
        { let s = s.clone(); deps.interrupt_waits = Arc::new(move |id| s.log.lock().unwrap().push(json!({"e":"interrupt","id":id}))); }
        deps.tick = Duration::from_secs(1_000_000_000);
        deps.provider = Arc::new(|_| Some("claude".into()));
        let queue = WakeQueue::new(deps);
        let source = Arc::new(Source { s: s.clone(), items: Mutex::default(), retry: Mutex::new(false) });
        queue.add_source(source.clone());
        queue.start(rx);
        let mut out = vec![];
        for (n, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            s.log.lock().unwrap().clear();
            let op = step["op"].as_str().unwrap();
            let session = step["session"].as_str().unwrap_or("a1").to_owned();
            match op {
                "setQuiet" => *quiet.lock().unwrap() = step["value"].as_bool().unwrap(),
                "setLive" => {
                    *s.live.lock().unwrap() = step["running"].as_bool().map(|running| Live { running, card: step["card"].as_bool().unwrap_or(false), provider_id: Some("claude".into()), turn_id: None })
                }
                "setItems" => {
                    *source.items.lock().unwrap() = step["items"].as_array().unwrap().iter().map(|i| Item {
                        key: i["key"].as_str().unwrap().to_owned(), urgent: i["urgent"].as_bool().unwrap_or(false),
                        cap_exempt: i["capExempt"].as_bool().unwrap_or(false), kind: i["kind"].as_str().unwrap_or("watch").to_owned(),
                    }).collect()
                }
                "sourceRetry" => *source.retry.lock().unwrap() = step["value"].as_bool().unwrap(),
                "nextSend" => *s.next.lock().unwrap() = step["value"].as_str().unwrap().to_owned(),
                "advance" => { clock.fetch_add(step["ms"].as_i64().unwrap(), Ordering::SeqCst); }
                "pump" => queue.pump(&session).await,
                "tick" => queue.tick(),
                "turnEnded" => {
                    let outcome = match step["outcome"].as_str().unwrap_or("done") { "failed" => Outcome::Failed, "stopped" => Outcome::Stopped, _ => Outcome::Done };
                    let text = |k: &str| step[k].as_str().map(str::to_owned);
                    let _ = tx.send(Lifecycle::TurnEnded {
                        session_id: session, outcome, final_text: text("text"), error: text("error"), cancelled_by: text("cancelledBy"),
                        turn_still_running: false, origin: None, stop: None,
                    });
                }
                "approvalResolved" => { let _ = tx.send(Lifecycle::ApprovalResolved { session_id: session, request_id: String::new(), approved: true, reason: String::new(), by: None, answers: None }); }
                "migrated" => { let _ = tx.send(Lifecycle::Migrated { old_session_id: step["old"].as_str().unwrap().into(), new_session_id: step["new"].as_str().unwrap().into() }); }
                other => panic!("unknown op {other}"),
            }
            for _ in 0..6 {
                tokio::task::yield_now().await;
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
            let reporting: Vec<&str> = ["a1", "a2"].into_iter().filter(|id| queue.reporting(id)).collect();
            out.push(json!({"step": n, "op": op, "events": s.log.lock().unwrap().clone(), "reporting": reporting}));
        }
        queue.stop();
        Value::Array(out)
    }

    macro_rules! scenario {
        ($name:ident, $file:literal) => {
            #[tokio::test]
            async fn $name() {
                let got = replay(include_str!(concat!("../../../tests/contracts/wake-traces/", $file, ".json"))).await;
                let want: Value = serde_json::from_str(include_str!(concat!("../../../tests/contracts/wake-traces/", $file, ".golden.json"))).unwrap();
                assert_eq!(got, want, "{} differs from the pinned TypeScript queue", $file);
            }
        };
    }
    scenario!(basic_matches_ts, "basic");
    scenario!(quiet_and_busy_match_ts, "quiet-and-busy");
    scenario!(cap_matches_ts, "cap");
    scenario!(failure_and_stop_match_ts, "failure-and-stop");
    scenario!(timeout_rename_early_match_ts, "timeout-rename-early");
    scenario!(rename_onto_turn_matches_ts, "rename-onto-turn");
}
