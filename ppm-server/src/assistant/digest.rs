//! The morning digest (`assistant-digest.service.ts`): once a day, at the user's time in the user's zone, PPM asks every
//! manager chat whose switch is on for a short status, collects the answers `report_to_assistant` brings back, and puts
//! them on one card when all are in or the deadline passes. One timer armed for the computed fire time on the injectable
//! clock; no polling. The run is written before the first ask, and a restart finishes it: an ask no turn of the manager
//! ever took is handed over once more before the deadline, and a run past its deadline is put together at once.
//!
//! The card store is not here: the server binds `existing_card(date)` (an open `digest` card whose payload date matches)
//! and `create_card(card)` (the persisted id) and registers `answer` as the `report_to_assistant` kind `digest` handler.
//! The run is kept in the settings row `assistant_digest_state` through `RowStore`, in the shape the TypeScript server
//! writes, so a database moves between them.
//!
//! Sections whose data other stores own (waiting tasks, snoozed tasks, voice words, journal suggestions) are injected and
//! optional. Replays of the same fake-clock scenarios through the pinned TypeScript service are in `digest_trace`.
use super::{restart_news::RowStore, telegram::ports::BoxFut};
use serde::{de::MapAccess, de::Visitor, ser::SerializeMap, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use tokio::sync::{mpsc, Notify};

pub const DIGEST_STATE_ROW: &str = "assistant_digest_state";
pub const DIGEST_ANSWER_WINDOW_MS: i64 = 60 * 60_000;
/// A PPM that was off at the digest time runs it at startup within this long, else skips the day.
pub const DIGEST_CATCH_UP_MS: i64 = 3 * 60 * 60_000;
pub const DIGEST_NOT_ASKED: &str = "No morning digest was asked of this chat; use done, failed, needs_decision or urgent.";
pub const DIGEST_CLOSED: &str = "The morning digest was already put together. Report this as done or needs_decision instead.";
pub const DIGEST_RESURFACED_MAX: usize = 20;
pub const DIGEST_JOURNAL_SUGGESTIONS_MAX: usize = 20;
const MAX_ITEMS: usize = 12;
const MAX_ITEM: usize = 1000;

/// What every manager chat is asked: fixed PPM text, never anything a model wrote.
pub const DIGEST_ASK_TEXT: &str = "Morning digest. When you are free, call `report_to_assistant` with kind `digest` and at most 12 short \
`items`, one line each (the card shows only `items`, so leave `body` out): what is waiting on the user, what is \
running, what finished since the last digest. Do not start other work for this.";
/// Added to the ask while the user has card withdrawal on.
pub const DIGEST_ASK_WITHDRAW_TEXT: &str = "Also call `report_withdraw` with no `cards` to see your cards still waiting on the \
user, and withdraw the ones a newer card replaced or the user already handled (with a reason). Keep every card the \
user may still answer, however old.";

pub fn digest_ask_text(withdraw_on: bool) -> String {
    if withdraw_on { format!("{DIGEST_ASK_TEXT} {DIGEST_ASK_WITHDRAW_TEXT}") } else { DIGEST_ASK_TEXT.to_owned() }
}

// ── The run, as stored ────────────────────────────────────────────────────────

/// A JSON object whose key order is the insertion order (the card lists projects in the order they were asked, and
/// `serde_json::Map` sorts).
#[derive(Clone, Debug, PartialEq)]
pub struct OMap<T>(pub Vec<(String, T)>);

impl<T> Default for OMap<T> {
    fn default() -> Self {
        Self(vec![])
    }
}
impl<T> OMap<T> {
    pub fn get(&self, k: &str) -> Option<&T> {
        self.0.iter().find(|(key, _)| key == k).map(|(_, v)| v)
    }
    pub fn set(&mut self, k: &str, v: T) {
        match self.0.iter_mut().find(|(key, _)| key == k) {
            Some(slot) => slot.1 = v,
            None => self.0.push((k.to_owned(), v)),
        }
    }
    pub fn keys(&self) -> Vec<String> {
        self.0.iter().map(|(k, _)| k.clone()).collect()
    }
}
impl<T: Serialize> Serialize for OMap<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}
impl<'de, T: Deserialize<'de>> Deserialize<'de> for OMap<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = OMap<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<OMap<T>, A::Error> {
                let mut out = vec![];
                while let Some((k, v)) = a.next_entry::<String, T>()? {
                    out.push((k, v));
                }
                Ok(OMap(out))
            }
        }
        d.deserialize_map(V(std::marker::PhantomData))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Delivered {
    pub client_message_id: String,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    /// The user's local date the run belongs to ("YYYY-MM-DD").
    pub date: String,
    pub started_at: i64,
    /// Past this, the digest is put together with whatever came in.
    pub deadline: i64,
    /// Project key → the manager chat asked. Insertion order is the card's order.
    #[serde(default)]
    pub asked: OMap<String>,
    #[serde(default)]
    pub names: OMap<String>,
    #[serde(default)]
    pub delivered: OMap<Delivered>,
    /// Project key → a turn of that chat opened with the ask (or it answered).
    #[serde(default)]
    pub taken: OMap<bool>,
    /// Project key → the ask was handed over again after a restart; it never is twice.
    #[serde(default)]
    pub redelivered: OMap<bool>,
    #[serde(default)]
    pub answers: OMap<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
}

impl Run {
    fn is(map: &OMap<bool>, k: &str) -> bool {
        map.get(k) == Some(&true)
    }
}

/// The stored run, checked; None when there is none or it is not what this file writes.
pub fn parse_run(text: Option<&str>) -> Option<Run> {
    let mut run: Run = serde_json::from_str(text?).ok()?;
    let d = run.date.as_bytes();
    let shaped = d.len() == 10 && d.iter().enumerate().all(|(i, b)| if i == 4 || i == 7 { *b == b'-' } else { b.is_ascii_digit() });
    if !shaped {
        return None;
    }
    for (_, items) in run.answers.0.iter_mut() {
        items.truncate(MAX_ITEMS);
        for i in items.iter_mut() {
            *i = i.chars().take(MAX_ITEM).collect();
        }
    }
    Some(run)
}

pub trait StateStore: Send + Sync {
    fn read(&self) -> Option<Run>;
    fn write(&self, run: &Run) -> Result<(), String>;
}

/// The run in a settings row.
pub struct RowState(pub Arc<dyn RowStore>);
impl StateStore for RowState {
    fn read(&self) -> Option<Run> {
        let text = self.0.load();
        let run = parse_run(text.as_deref());
        if text.is_some() && run.is_none() {
            log_warn!("assistant-digest", "{DIGEST_STATE_ROW} is not a digest run; treating it as none");
        }
        run
    }
    fn write(&self, run: &Run) -> Result<(), String> {
        self.0.save(&serde_json::to_string(run).map_err(|e| e.to_string())?);
        Ok(())
    }
}

// ── When it fires (`digest-next-fire.ts`) ─────────────────────────────────────

/// The server's own zone, which applies when the user never saved one.
pub fn server_time_zone() -> String {
    jiff::tz::TimeZone::system().iana_name().map(str::to_owned).unwrap_or_else(|| "UTC".into())
}

/// The zone to use: the saved one when this runtime knows it, else the server's.
pub fn digest_zone(saved: Option<&str>) -> String {
    match saved {
        Some(z) if jiff::tz::TimeZone::get(z).is_ok() => z.to_owned(),
        _ => server_time_zone(),
    }
}

fn tz(zone: &str) -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::get(zone).unwrap_or(jiff::tz::TimeZone::UTC)
}
fn offset_ms(ms: i64, zone: &jiff::tz::TimeZone) -> i64 {
    jiff::Timestamp::from_millisecond(ms).map(|t| zone.to_offset(t).seconds() as i64 * 1000).unwrap_or(0)
}

/// The zone's calendar date at `ms`, as "YYYY-MM-DD".
pub fn local_date(ms: i64, zone: &str) -> String {
    let t = jiff::Timestamp::from_millisecond(ms).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    t.to_zoned(tz(zone)).date().strftime("%Y-%m-%d").to_string()
}

/// `date` moved by `days` on the calendar.
pub fn add_days(date: &str, days: i64) -> String {
    date.parse::<jiff::civil::Date>().ok().and_then(|d| d.checked_add(jiff::Span::new().days(days)).ok()).map(|d| d.strftime("%Y-%m-%d").to_string()).unwrap_or_else(|| date.to_owned())
}

/// The instant the zone's clock reads `hhmm` on `date`: the offset is read twice, once at the naive UTC reading of that
/// time and once at the first guess, which lands right on either side of a clock change. A time the clock skips becomes
/// the instant an hour later.
pub fn instant_of(date: &str, hhmm: &str, zone: &str) -> i64 {
    let z = tz(zone);
    let (h, m) = hhmm.split_once(':').map(|(h, m)| (h.parse::<i8>().unwrap_or(0), m.parse::<i8>().unwrap_or(0))).unwrap_or((0, 0));
    let d: jiff::civil::Date = date.parse().unwrap_or(jiff::civil::date(1970, 1, 1));
    let naive = jiff::civil::DateTime::from_parts(d, jiff::civil::time(h, m, 0, 0)).to_zoned(jiff::tz::TimeZone::UTC).map(|z| z.timestamp().as_millisecond()).unwrap_or(0);
    let guess = naive - offset_ms(naive, &z);
    naive - offset_ms(guess, &z)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fire {
    /// The user's date the digest belongs to.
    pub date: String,
    pub at: i64,
}

/// The next fire strictly after `now`.
pub fn next_digest_fire(now: i64, hhmm: &str, zone: &str) -> Fire {
    let today = local_date(now, zone);
    let at = instant_of(&today, hhmm, zone);
    if at > now {
        return Fire { date: today, at };
    }
    let tomorrow = add_days(&today, 1);
    Fire { at: instant_of(&tomorrow, hhmm, zone), date: tomorrow }
}

/// The latest fire at or before `now`: what a PPM that was off at the time may still owe.
pub fn last_digest_fire(now: i64, hhmm: &str, zone: &str) -> Fire {
    let today = local_date(now, zone);
    let at = instant_of(&today, hhmm, zone);
    if at <= now {
        return Fire { date: today, at };
    }
    let yesterday = add_days(&today, -1);
    Fire { at: instant_of(&yesterday, hhmm, zone), date: yesterday }
}

// ── The card (`digest-card-assembly.ts`) ──────────────────────────────────────

pub fn digest_title(projects: &[Value]) -> String {
    let items: usize = projects.iter().map(|p| p["items"].as_array().map_or(0, Vec::len)).sum();
    let plural = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    format!("Morning digest · {}, {}", plural(projects.len(), "project"), plural(items, "item"))
}

/// The morning digest card, built by PPM from a run: one section per project that was asked, in the order they were
/// asked, answered or not. `waiting` is PPM's own list of a project's waiting tasks (an object whose fields join the
/// section).
pub fn build_digest_card(
    run: &Run,
    title_only: &dyn Fn(&str) -> bool,
    waiting: Option<&dyn Fn(&str) -> Result<Value, String>>,
    resurfaced: &[Value],
    voice_learned: &[Value],
    journal_suggestions: &[Value],
) -> Value {
    let projects: Vec<Value> = run
        .asked
        .keys()
        .iter()
        .map(|key| {
            let items = run.answers.get(key);
            let mut p = json!({
                "name": run.names.get(key).map(String::as_str).unwrap_or("project"),
                "state": if items.is_some() { "answered" } else { "no_answer" },
                "items": items.cloned().unwrap_or_default(),
            });
            if title_only(key) {
                p["titleOnly"] = json!(true);
            }
            // The task store unreadable: the section keeps the manager's items.
            if let Some(Value::Object(extra)) = waiting.and_then(|w| w(key).ok()) {
                for (k, v) in extra {
                    p[k] = v;
                }
            }
            p
        })
        .collect();
    let mut payload = json!({"date": run.date, "projects": projects});
    if !resurfaced.is_empty() {
        payload["resurfaced"] = json!(resurfaced.iter().take(DIGEST_RESURFACED_MAX).collect::<Vec<_>>());
    }
    if !voice_learned.is_empty() {
        payload["voiceLearned"] = json!(voice_learned);
    }
    if !journal_suggestions.is_empty() {
        payload["journalSuggestions"] = json!(journal_suggestions.iter().take(DIGEST_JOURNAL_SUGGESTIONS_MAX).collect::<Vec<_>>());
    }
    json!({
        "kind": "digest", "projectName": null, "projectPath": null, "sessionId": null,
        "title": digest_title(&projects), "payload": payload,
        // The main Assistant session hears of it once, as news.
        "wake": true,
    })
}

// ── The service ───────────────────────────────────────────────────────────────

pub type Cancel = Box<dyn FnOnce() + Send>;

/// The time the Assistant's schedules run on (`assistant-clock.ts`): injectable, so a test moves time.
pub trait Clock: Send + Sync {
    fn now(&self) -> i64;
    fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel;
}

#[derive(Clone, Debug, PartialEq)]
pub struct DigestSettings {
    pub enabled: bool,
    /// "HH:MM", 24-hour, in the zone saved beside it.
    pub time: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Manager {
    pub project_key: String,
    pub project_name: String,
    pub project_path: String,
    pub session_id: String,
    pub provider_id: String,
    pub digest: bool,
    /// The project keeps its details off the phone.
    pub title_only: bool,
}

pub struct AskOut {
    pub client_message_id: String,
    /// The ask opened a turn there at once.
    pub started: bool,
}

type Opt<T> = Option<Arc<T>>;
pub struct Deps {
    pub clock: Arc<dyn Clock>,
    pub settings: Arc<dyn Fn() -> (DigestSettings, Option<String>) + Send + Sync>,
    pub managers: Arc<dyn Fn() -> Vec<Manager> + Send + Sync>,
    /// The main Assistant session: the sender the asks name.
    pub main_session: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    pub state: Arc<dyn StateStore>,
    /// Hands the ask to the manager chat (priority `later`, provenance `morning_digest`, text `digest_ask_text`).
    /// The third argument registers the generated `client_message_id` BEFORE submitting so a fast `turn_started`
    /// acknowledgement arriving before `deliver_ask` returns is never lost.
    pub deliver_ask: Arc<dyn Fn(Manager, String, Arc<dyn Fn(&str) + Send + Sync>) -> BoxFut<Result<AskOut, String>> + Send + Sync>,
    /// Hears the client id of every message a turn opened with; returns the way to stop listening.
    pub on_turn_bound: Arc<dyn Fn(Arc<dyn Fn(&str) + Send + Sync>) -> Cancel + Send + Sync>,
    /// The digest card already made for this date (a crash between making it and recording it).
    pub existing_card: Arc<dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync>,
    /// Persists the card; the id it got.
    pub create_card: Arc<dyn Fn(Value) -> Result<String, String> + Send + Sync>,
    pub canonical: Arc<dyn Fn(&str) -> String + Send + Sync>,
    pub waiting_tasks: Opt<dyn Fn(&str) -> Result<Value, String> + Send + Sync>,
    pub resurfaced: Opt<dyn Fn(&str) -> Result<Vec<Value>, String> + Send + Sync>,
    pub voice_learned: Opt<dyn Fn(&str) -> Result<Vec<Value>, String> + Send + Sync>,
    pub journal_suggestions: Opt<dyn Fn(&str) -> Result<Vec<Value>, String> + Send + Sync>,
}

#[derive(Debug, PartialEq)]
pub enum Answer {
    Ok,
    Refused(&'static str),
}

type Job = Box<dyn FnOnce(Digest) -> BoxFut<()> + Send>;

#[derive(Default)]
struct St {
    fire_timer: Option<Cancel>,
    deadline_timer: Option<Cancel>,
    off_binding: Option<Cancel>,
    started: bool,
    /// Client ids of asks not yet taken (registered before submit, or restored on resume), so an unrelated turn never
    /// reads the state row.
    pending: HashMap<String, String>,
    /// Client ids whose `turn_started` arrived while `deliver_ask` was still in flight (before `delivered` persisted).
    acknowledged: HashSet<String>,
}

struct Inner {
    deps: Deps,
    /// Serializes every read-modify-write of `deps.state` (lock order: `state_lock` outer, `st` inner; never across `.await`).
    state_lock: Mutex<()>,
    st: Mutex<St>,
    jobs: mpsc::UnboundedSender<Job>,
    queued: AtomicUsize,
    idle: Notify,
}

#[derive(Clone)]
pub struct Digest(Arc<Inner>);

fn warn(msg: &str) {
    log_warn!("assistant-digest", "morning digest: {msg}");
}

impl Digest {
    pub fn new(deps: Deps) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
        let inner = Arc::new(Inner {
            deps,
            state_lock: Mutex::new(()),
            st: Mutex::default(),
            jobs: tx,
            queued: AtomicUsize::new(0),
            idle: Notify::new(),
        });
        // Jobs run one at a time, in order; the worker holds the service weakly so dropping it ends the worker.
        let weak = Arc::downgrade(&inner);
        tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                let Some(inner) = weak.upgrade() else { return };
                job(Digest(inner.clone())).await;
                inner.queued.fetch_sub(1, Ordering::SeqCst);
                inner.idle.notify_waiters();
            }
        });
        Self(inner)
    }

    fn serial<F, Fut>(&self, f: F)
    where
        F: FnOnce(Digest) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.0.queued.fetch_add(1, Ordering::SeqCst);
        let _ = self.0.jobs.send(Box::new(move |d| Box::pin(f(d))));
    }

    /// Waits for whatever the digest is doing.
    #[cfg(test)]
    pub async fn settled(&self) {
        loop {
            let waiting = self.0.idle.notified();
            if self.0.queued.load(Ordering::SeqCst) == 0 {
                return;
            }
            waiting.await;
        }
    }

    fn clock(&self) -> &dyn Clock {
        &*self.0.deps.clock
    }
    fn now(&self) -> i64 {
        self.clock().now()
    }
    fn canon(&self, id: &str) -> String {
        (self.0.deps.canonical)(id)
    }

    /// Reads, changes and writes the run under the caller's held `state_lock`.
    fn update_unlocked(&self, change: impl FnOnce(&mut Run)) -> Result<Option<Run>, String> {
        let Some(mut run) = self.0.deps.state.read() else { return Ok(None) };
        change(&mut run);
        self.0.deps.state.write(&run)?;
        Ok(Some(run))
    }

    /// Reads, changes and writes the run in one serialized synchronous step.
    fn update(&self, change: impl FnOnce(&mut Run)) -> Result<Option<Run>, String> {
        let _guard = self.0.state_lock.lock().unwrap();
        self.update_unlocked(change)
    }

    fn asked_key(&self, run: &Run, session_id: &str) -> Option<String> {
        let id = self.canon(session_id);
        run.asked.0.iter().find(|(_, s)| self.canon(s) == id).map(|(k, _)| k.clone())
    }

    fn assemble(&self) {
        if let Err(e) = self.try_assemble() {
            warn(&e);
        }
    }

    fn try_assemble(&self) -> Result<(), String> {
        let d = &self.0.deps;
        let Some(run) = d.state.read() else { return Ok(()) };
        if run.card_id.is_some() {
            return Ok(());
        }
        if let Some(cancel) = self.0.st.lock().unwrap().deadline_timer.take() {
            cancel();
        }
        let detail: HashMap<String, bool> = (d.managers)().into_iter().map(|m| (m.project_key, m.title_only)).collect();
        let existing = (d.existing_card)(&run.date)?;
        let list = |f: &Opt<dyn Fn(&str) -> Result<Vec<Value>, String> + Send + Sync>, what: &str| -> Vec<Value> {
            f.as_ref().map(|f| f(&run.date).unwrap_or_else(|e| { warn(&format!("{what} unreadable: {e}")); vec![] })).unwrap_or_default()
        };
        let (mut resurfaced, mut voice, mut journal) = (vec![], vec![], vec![]);
        if existing.is_none() {
            journal = list(&d.journal_suggestions, "journal suggestions");
            resurfaced = list(&d.resurfaced, "snoozed tasks");
            voice = list(&d.voice_learned, "voice words");
        }
        let id = match existing {
            Some(id) => id,
            None => {
                let waiting = d.waiting_tasks.as_ref().map(|w| {
                    let w = w.clone();
                    move |k: &str| w(k)
                });
                let card = build_digest_card(
                    &run,
                    &|k| detail.get(k).copied().unwrap_or(false),
                    waiting.as_ref().map(|w| w as &dyn Fn(&str) -> Result<Value, String>),
                    &resurfaced,
                    &voice,
                    &journal,
                );
                (d.create_card)(card)?
            }
        };
        self.update(|r| r.card_id = Some(id.clone()))?;
        let mut st = self.0.st.lock().unwrap();
        for (_, delivered) in &run.delivered.0 {
            st.pending.remove(&delivered.client_message_id);
        }
        drop(st);
        log_info!("assistant-digest", "morning digest {}: card {id}, {} of {} answered", run.date, run.answers.0.len(), run.asked.0.len());
        Ok(())
    }

    fn arm_deadline(&self, run: &Run) {
        let me = self.clone();
        let cancel = self.clock().set_timer(
            Box::new(move || {
                me.0.st.lock().unwrap().deadline_timer = None;
                let again = me.clone();
                me.serial(move |_| async move { again.assemble() });
            }),
            run.deadline - self.now(),
        );
        if let Some(old) = self.0.st.lock().unwrap().deadline_timer.replace(cancel) {
            old();
        }
    }

    /// Hands the ask to each of these projects' managers, if it is still the chat that was asked.
    async fn ask(&self, keys: Vec<String>, again: bool) {
        let d = &self.0.deps;
        let Some(from) = (d.main_session)() else { return warn("no main Assistant session to ask from") };
        for key in keys {
            let Some(run) = d.state.read() else { return };
            if run.card_id.is_some() {
                return;
            }
            let Some(manager) = (d.managers)().into_iter().find(|m| m.project_key == key) else { continue };
            if self.canon(&manager.session_id) != self.canon(run.asked.get(&key).map(String::as_str).unwrap_or("")) {
                continue;
            }
            // Recorded before the hand-over, so a crash in it never earns a third ask.
            if again {
                if let Err(e) = self.update(|r| r.redelivered.set(&key, true)) {
                    return warn(&e);
                }
            }
            let name = manager.project_name.clone();
            let pre_registered: Arc<Mutex<Vec<String>>> = Arc::default();
            let register: Arc<dyn Fn(&str) + Send + Sync> = {
                let me = self.clone();
                let key = key.clone();
                let pre = pre_registered.clone();
                Arc::new(move |cid: &str| {
                    if cid.is_empty() {
                        return;
                    }
                    let mut st = me.0.st.lock().unwrap();
                    st.pending.insert(cid.to_owned(), key.clone());
                    pre.lock().unwrap().push(cid.to_owned());
                })
            };
            match (d.deliver_ask)(manager, from.clone(), register).await {
                Ok(out) => {
                    let at = self.now();
                    let id = out.client_message_id.clone();
                    let saved = {
                        let _guard = self.0.state_lock.lock().unwrap();
                        let mut st = self.0.st.lock().unwrap();
                        let early_acked = st.acknowledged.remove(&id);
                        let already_taken = out.started || early_acked;
                        for old in pre_registered.lock().unwrap().iter() {
                            if old != &id {
                                st.pending.remove(old);
                                st.acknowledged.remove(old);
                            }
                        }
                        if already_taken {
                            st.pending.remove(&id);
                        } else {
                            st.pending.insert(id.clone(), key.clone());
                        }
                        self.update_unlocked(|r| {
                            r.delivered.set(&key, Delivered { client_message_id: id.clone(), at });
                            if already_taken {
                                r.taken.set(&key, true);
                            }
                        })
                    };
                    if let Err(e) = saved {
                        return warn(&e);
                    }
                }
                Err(e) => {
                    let mut st = self.0.st.lock().unwrap();
                    for old in pre_registered.lock().unwrap().iter() {
                        st.pending.remove(old);
                        st.acknowledged.remove(old);
                    }
                    drop(st);
                    warn(&format!("the {name} manager could not be asked: {e}"));
                }
            }
        }
    }

    async fn run_for(&self, date: String) {
        let d = &self.0.deps;
        let previous = d.state.read();
        if previous.as_ref().is_some_and(|p| p.date == date) {
            return;
        }
        if previous.as_ref().is_some_and(|p| p.card_id.is_none()) {
            self.assemble();
        }
        let managers: Vec<Manager> = (d.managers)().into_iter().filter(|m| m.digest).collect();
        if managers.is_empty() {
            return log_info!("assistant-digest", "morning digest {date}: no manager chat has it on");
        }
        if (d.main_session)().is_none() {
            return warn(&format!("{date} skipped: there is no main Assistant session"));
        }
        let now = self.now();
        let mut run = Run {
            date: date.clone(),
            started_at: now,
            deadline: now + DIGEST_ANSWER_WINDOW_MS,
            asked: OMap::default(),
            names: OMap::default(),
            delivered: OMap::default(),
            taken: OMap::default(),
            redelivered: OMap::default(),
            answers: OMap::default(),
            card_id: None,
        };
        for m in &managers {
            run.asked.set(&m.project_key, m.session_id.clone());
            run.names.set(&m.project_key, m.project_name.clone());
        }
        // Before any ask: a crash loop finds the run for this date and never starts it again.
        if let Err(e) = d.state.write(&run) {
            return warn(&e);
        }
        log_info!("assistant-digest", "morning digest {date}: asking {} manager chat(s)", managers.len());
        self.arm_deadline(&run);
        self.ask(run.asked.keys(), false).await;
    }

    /// After a restart: finish an open run, and run a digest the server was off for.
    async fn resume(&self) {
        let d = &self.0.deps;
        if let Some(run) = d.state.read().filter(|r| r.card_id.is_none()) {
            {
                let mut st = self.0.st.lock().unwrap();
                for (key, delivered) in &run.delivered.0 {
                    if !Run::is(&run.taken, key) {
                        st.pending.insert(delivered.client_message_id.clone(), key.clone());
                    }
                }
            }
            if self.now() >= run.deadline {
                self.assemble();
            } else {
                self.arm_deadline(&run);
                let keys = run.asked.keys().into_iter().filter(|k| !Run::is(&run.taken, k) && run.answers.get(k).is_none() && !Run::is(&run.redelivered, k)).collect();
                self.ask(keys, true).await;
            }
        }
        let (digest, zone) = (d.settings)();
        if !digest.enabled {
            return;
        }
        let now = self.now();
        let last = last_digest_fire(now, &digest.time, &digest_zone(zone.as_deref()));
        if now - last.at <= DIGEST_CATCH_UP_MS {
            self.run_for(last.date).await;
        }
    }

    /// Arms the timer for the next fire after `from`; disarms it when the digest is off.
    fn arm(&self, from: i64) {
        if let Some(cancel) = self.0.st.lock().unwrap().fire_timer.take() {
            cancel();
        }
        let (digest, zone) = (self.0.deps.settings)();
        if !self.0.st.lock().unwrap().started || !digest.enabled {
            return;
        }
        let next = next_digest_fire(from, &digest.time, &digest_zone(zone.as_deref()));
        let me = self.clone();
        let (date, at) = (next.date.clone(), next.at);
        let cancel = self.clock().set_timer(
            Box::new(move || {
                me.0.st.lock().unwrap().fire_timer = None;
                let run = me.clone();
                me.serial(move |_| async move { run.run_for(date).await });
                me.arm(me.now().max(at));
            }),
            next.at - self.now(),
        );
        self.0.st.lock().unwrap().fire_timer = Some(cancel);
    }

    fn on_bound(&self, client_message_id: &str) {
        let _guard = self.0.state_lock.lock().unwrap();
        let mut st = self.0.st.lock().unwrap();
        let Some(key) = st.pending.remove(client_message_id) else { return };
        let id = client_message_id.to_owned();
        let Some(mut run) = self.0.deps.state.read() else { return };
        if run.delivered.get(&key).is_some_and(|d| d.client_message_id == id) {
            run.taken.set(&key, true);
            if let Err(e) = self.0.deps.state.write(&run) {
                warn(&e);
            }
        } else {
            // `turn_started` arrived while `deliver_ask` was still in flight (before `delivered` persisted):
            // hold the acknowledgement so `ask` records both `delivered` and `taken` atomically.
            st.acknowledged.insert(id);
        }
    }

    /// Starts the timer and finishes what a restart left; `settled` waits for the catch-up.
    pub fn start(&self) {
        {
            let mut st = self.0.st.lock().unwrap();
            if st.started {
                return;
            }
            st.started = true;
        }
        let me = self.clone();
        let off = (self.0.deps.on_turn_bound)(Arc::new(move |id| me.on_bound(id)));
        self.0.st.lock().unwrap().off_binding = Some(off);
        self.serial(|d| async move { d.resume().await });
        self.arm(self.now());
    }

    pub fn stop(&self) {
        let mut st = self.0.st.lock().unwrap();
        st.started = false;
        for cancel in [st.fire_timer.take(), st.deadline_timer.take(), st.off_binding.take()].into_iter().flatten() {
            cancel();
        }
        st.pending.clear();
        st.acknowledged.clear();
    }

    /// Settings changed: the next fire is recomputed.
    pub fn rearm(&self) {
        self.arm(self.now());
    }

    /// A manager's `report_to_assistant` with kind `digest`. An `Err` is a store that failed (the TypeScript call
    /// throws): the answer may or may not be kept, the caller sees the failure.
    pub fn answer(&self, session_id: &str, items: Vec<String>) -> Result<Answer, String> {
        let run = self.0.deps.state.read();
        let key = run.as_ref().and_then(|r| self.asked_key(r, session_id));
        let (Some(run), Some(key)) = (run, key) else { return Ok(Answer::Refused(DIGEST_NOT_ASKED)) };
        if run.card_id.is_some() || self.now() >= run.deadline {
            return Ok(Answer::Refused(DIGEST_CLOSED));
        }
        let after = self.update(|r| {
            r.answers.set(&key, items);
            r.taken.set(&key, true);
        })?;
        if after.is_some_and(|a| a.asked.keys().iter().all(|k| a.answers.get(k).is_some())) {
            self.try_assemble()?;
        }
        Ok(Answer::Ok)
    }
}

/// Replays the scenarios in `tests/contracts/digest-traces` (the golden traces come from the pinned TypeScript service,
/// `tests/contracts/digest-trace.ts`) and requires the same asks, cards, answers, stored run and live timers, step by step.
#[cfg(test)]
mod digest_trace {
    use super::*;
    use crate::assistant::restart_news::MemoryStore;
    use std::time::Duration;

    struct Timer {
        id: usize,
        at: i64,
        f: Option<Box<dyn FnOnce() + Send>>,
        live: bool,
    }
    struct FakeClock {
        t: Mutex<i64>,
        timers: Mutex<Vec<Arc<Mutex<Timer>>>>,
    }
    impl Clock for FakeClock {
        fn now(&self) -> i64 {
            *self.t.lock().unwrap()
        }
        fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel {
            let mut all = self.timers.lock().unwrap();
            let timer = Arc::new(Mutex::new(Timer { id: all.len(), at: self.now() + ms.max(0), f: Some(f), live: true }));
            all.push(timer.clone());
            Box::new(move || timer.lock().unwrap().live = false)
        }
    }
    impl FakeClock {
        fn new(t: i64) -> Self {
            Self { t: Mutex::new(t), timers: Mutex::default() }
        }
        fn live_count(&self) -> usize {
            self.timers.lock().unwrap().iter().filter(|t| t.lock().unwrap().live).count()
        }
        fn next_due(&self, target: i64) -> Option<Arc<Mutex<Timer>>> {
            let all = self.timers.lock().unwrap();
            all.iter().filter(|t| { let t = t.lock().unwrap(); t.live && t.at <= target }).min_by_key(|t| { let t = t.lock().unwrap(); (t.at, t.id) }).cloned()
        }
    }

    #[derive(Default)]
    struct World {
        log: Mutex<Vec<Value>>,
        settings: Mutex<Option<(DigestSettings, Option<String>)>>,
        managers: Mutex<Vec<Manager>>,
        main: Mutex<Option<String>>,
        ask_mode: Mutex<String>,
        fail_state_write: Mutex<bool>,
        listener: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
        cards: Mutex<Vec<(String, String)>>,
        card_no: Mutex<usize>,
        ask_no: Mutex<usize>,
    }

    struct State(Arc<MemoryStore>, Arc<World>);
    impl StateStore for State {
        fn read(&self) -> Option<Run> {
            parse_run(self.0.load().as_deref())
        }
        fn write(&self, run: &Run) -> Result<(), String> {
            if run.card_id.is_some() && std::mem::replace(&mut *self.1.fail_state_write.lock().unwrap(), false) {
                return Err("disk".into());
            }
            self.0.save(&serde_json::to_string(run).unwrap());
            Ok(())
        }
    }

    fn deps(w: &Arc<World>, clock: &Arc<FakeClock>, store: &Arc<MemoryStore>) -> Deps {
        let (w1, w2, w3, w4, w5, w6, w7, w8, w9) = (w.clone(), w.clone(), w.clone(), w.clone(), w.clone(), w.clone(), w.clone(), w.clone(), w.clone());
        Deps {
            clock: clock.clone(),
            settings: Arc::new(move || w1.settings.lock().unwrap().clone().unwrap()),
            managers: Arc::new(move || w2.managers.lock().unwrap().clone()),
            main_session: Arc::new(move || w3.main.lock().unwrap().clone()),
            state: Arc::new(State(store.clone(), w4.clone())),
            deliver_ask: Arc::new(move |m, from, _register| {
                let w = w5.clone();
                Box::pin(async move {
                    w.log.lock().unwrap().push(json!({"e": "ask", "project": m.project_key, "session": m.session_id, "from": from}));
                    let mode = w.ask_mode.lock().unwrap().clone();
                    if mode == "error" {
                        return Err("cannot deliver".to_owned());
                    }
                    let mut n = w.ask_no.lock().unwrap();
                    *n += 1;
                    Ok(AskOut { client_message_id: format!("cm-{n}"), started: mode == "started" })
                })
            }),
            on_turn_bound: Arc::new(move |l| {
                *w6.listener.lock().unwrap() = Some(l.clone());
                let w = w6.clone();
                Box::new(move || {
                    let mut slot = w.listener.lock().unwrap();
                    if slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, &l)) {
                        *slot = None;
                    }
                })
            }),
            existing_card: Arc::new(move |date| Ok(w7.cards.lock().unwrap().iter().find(|(d, _)| d == date).map(|(_, id)| id.clone()))),
            create_card: Arc::new(move |card| {
                let mut n = w8.card_no.lock().unwrap();
                *n += 1;
                let id = format!("card-{n}");
                let date = card["payload"]["date"].as_str().unwrap().to_owned();
                let mut cards = w8.cards.lock().unwrap();
                cards.retain(|(d, _)| *d != date);
                cards.push((date, id.clone()));
                w8.log.lock().unwrap().push(json!({"e": "card", "id": id, "card": card}));
                Ok(id)
            }),
            canonical: Arc::new(|id| id.strip_suffix("-old").unwrap_or(id).to_owned()),
            waiting_tasks: Some(Arc::new(|key| match key {
                "bad" => Err("task store unreadable".into()),
                "shop" => Ok(json!({"waiting": [{"ref": "ppm/1", "title": "Ship", "label": "Waiting on you", "mine": true, "until": null}], "waitingMine": 1})),
                _ => Ok(json!({})),
            })),
            resurfaced: Some(Arc::new(|_| Ok(vec![json!({"ref": "ppm/9", "title": "back"})]))),
            voice_learned: Some(Arc::new(|_| Err("voice words unreadable".into()))),
            journal_suggestions: Some(Arc::new(move |_| { let _ = &w9; Ok(vec![]) })),
        }
    }

    async fn settle(d: &Digest) {
        d.settled().await;
        tokio::time::sleep(Duration::from_millis(4)).await;
    }

    async fn replay(scenario: &str) -> Value {
        let scenario: Value = serde_json::from_str(scenario).unwrap();
        let start = scenario["start"].as_str().unwrap().parse::<jiff::Timestamp>().unwrap().as_millisecond();
        let clock = Arc::new(FakeClock { t: Mutex::new(start), timers: Mutex::default() });
        let w = Arc::new(World { ask_mode: Mutex::new("started".into()), main: Mutex::new(Some("main".into())), ..Default::default() });
        *w.settings.lock().unwrap() = Some((DigestSettings { enabled: true, time: "08:00".into() }, Some("Asia/Ho_Chi_Minh".into())));
        let store = Arc::new(MemoryStore::default());
        let mut digest = Digest::new(deps(&w, &clock, &store));
        let mut out = vec![];
        for (n, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            w.log.lock().unwrap().clear();
            let op = step["op"].as_str().unwrap();
            match op {
                "cfg" => {
                    *w.settings.lock().unwrap() = Some((
                        DigestSettings { enabled: step["enabled"].as_bool().unwrap_or(true), time: step["time"].as_str().unwrap_or("08:00").into() },
                        step["zone"].as_str().map(str::to_owned),
                    ))
                }
                "managers" => {
                    *w.managers.lock().unwrap() = step["managers"].as_array().unwrap().iter().map(|m| Manager {
                        project_key: m["key"].as_str().unwrap().into(), project_name: m["name"].as_str().unwrap().into(),
                        project_path: format!("/p/{}", m["key"].as_str().unwrap()), session_id: m["session"].as_str().unwrap().into(),
                        provider_id: "claude".into(), digest: m["digest"].as_bool().unwrap_or(true), title_only: m["titleOnly"].as_bool().unwrap_or(false),
                    }).collect()
                }
                "main" => *w.main.lock().unwrap() = step["value"].as_str().map(str::to_owned),
                "askMode" => *w.ask_mode.lock().unwrap() = step["value"].as_str().unwrap().into(),
                "failStateWrite" => *w.fail_state_write.lock().unwrap() = true,
                "start" => digest.start(),
                "stop" => digest.stop(),
                "restart" => {
                    digest.stop();
                    digest = Digest::new(deps(&w, &clock, &store));
                    digest.start();
                }
                "rearm" => digest.rearm(),
                "advance" => {
                    let target = clock.now() + step["ms"].as_i64().unwrap();
                    while let Some(due) = clock.next_due(target) {
                        let f = {
                            let mut t = due.lock().unwrap();
                            *clock.t.lock().unwrap() = clock.now().max(t.at);
                            t.live = false;
                            t.f.take().unwrap()
                        };
                        f();
                        settle(&digest).await;
                    }
                    *clock.t.lock().unwrap() = target;
                }
                "bound" => {
                    let l = w.listener.lock().unwrap().clone();
                    if let Some(l) = l {
                        l(step["id"].as_str().unwrap());
                    }
                }
                "answer" => {
                    let session = step["session"].as_str().unwrap();
                    let items = step["items"].as_array().unwrap().iter().map(|i| i.as_str().unwrap().to_owned()).collect();
                    let entry = match digest.answer(session, items) {
                        Ok(Answer::Ok) => json!({"e": "answer", "session": session, "ok": true}),
                        Ok(Answer::Refused(m)) => json!({"e": "answer", "session": session, "ok": false, "message": m}),
                        Err(_) => json!({"e": "answer", "session": session, "threw": true}),
                    };
                    w.log.lock().unwrap().push(entry);
                }
                other => panic!("unknown op {other}"),
            }
            settle(&digest).await;
            let cards: Vec<String> = w.cards.lock().unwrap().iter().map(|(_, id)| id.clone()).collect();
            let state = store.load().map(|t| serde_json::from_str::<Value>(&t).unwrap()).unwrap_or(Value::Null);
            out.push(json!({"step": n, "op": op, "events": w.log.lock().unwrap().clone(), "state": state, "timers": clock.live_count(), "cards": cards}));
        }
        digest.stop();
        Value::Array(out)
    }

    macro_rules! scenario {
        ($name:ident, $file:literal) => {
            #[tokio::test]
            async fn $name() {
                let got = replay(include_str!(concat!("../../../tests/contracts/digest-traces/", $file, ".json"))).await;
                let want: Value = serde_json::from_str(include_str!(concat!("../../../tests/contracts/digest-traces/", $file, ".golden.json"))).unwrap();
                assert_eq!(got, want, "{} differs from the pinned TypeScript digest", $file);
            }
        };
    }
    scenario!(basic_matches_ts, "basic");
    scenario!(deadline_matches_ts, "deadline");
    scenario!(restart_mid_run_matches_ts, "restart-mid-run");
    scenario!(crash_after_card_matches_ts, "crash-after-card");
    scenario!(catch_up_matches_ts, "catch-up");
    scenario!(catch_up_too_late_matches_ts, "catch-up-too-late");
    scenario!(skips_and_settings_match_ts, "skips-and-settings");
    scenario!(dst_spring_matches_ts, "dst-spring");
    scenario!(dst_fall_matches_ts, "dst-fall");
    scenario!(stopped_over_a_day_matches_ts, "stopped-over-a-day");

    fn fixed_manager(key: &str, name: &str, session: &str) -> Manager {
        Manager {
            project_key: key.into(),
            project_name: name.into(),
            project_path: key.into(),
            session_id: session.into(),
            provider_id: "claude".into(),
            digest: true,
            title_only: false,
        }
    }

    #[tokio::test]
    async fn on_bound_before_deliver_ask_persists_still_marks_taken_and_blocks_restart_redelivery() {
        let clock = Arc::new(FakeClock::new(instant_of("2026-12-01", "08:05", "UTC")));
        let store = Arc::new(MemoryStore::default());
        let listener: Arc<Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>> = Arc::default();
        let asks: Arc<Mutex<Vec<String>>> = Arc::default();

        let make_digest = |fire_early: bool| {
            let l1 = listener.clone();
            let l2 = listener.clone();
            let asks_c = asks.clone();
            Digest::new(Deps {
                clock: clock.clone(),
                settings: Arc::new(|| (DigestSettings { enabled: true, time: "08:00".into() }, Some("UTC".into()))),
                managers: Arc::new(|| vec![fixed_manager("/p/alpha", "alpha", "mgr-alpha")]),
                main_session: Arc::new(|| Some("main-1".into())),
                state: Arc::new(RowState(store.clone())),
                deliver_ask: Arc::new(move |_m, _from, register| {
                    let l = l1.clone();
                    let asks_c = asks_c.clone();
                    Box::pin(async move {
                        let cid = format!("session-{}", asks_c.lock().unwrap().len() + 1);
                        asks_c.lock().unwrap().push(cid.clone());
                        register(&cid);
                        if fire_early {
                            // Fast turn start: `turn_started` arrives BEFORE `deliver_ask` returns and before `delivered` persists.
                            let cb = l.lock().unwrap().clone().expect("turn bound listener registered");
                            cb(&cid);
                        }
                        Ok(AskOut { client_message_id: cid, started: false })
                    })
                }),
                on_turn_bound: Arc::new(move |cb| {
                    *l2.lock().unwrap() = Some(cb);
                    Box::new(|| {})
                }),
                existing_card: Arc::new(|_| Ok(None)),
                create_card: Arc::new(|_| Ok("card-1".into())),
                canonical: Arc::new(|id| id.to_owned()),
                waiting_tasks: None,
                resurfaced: None,
                voice_learned: None,
                journal_suggestions: None,
            })
        };

        let first = make_digest(true);
        first.start();
        settle(&first).await;
        first.stop();

        let run = parse_run(store.load().as_deref()).expect("digest run persisted");
        assert_eq!(run.delivered.get("/p/alpha").map(|d| d.client_message_id.as_str()), Some("session-1"));
        assert_eq!(run.taken.get("/p/alpha"), Some(&true), "early on_bound must persist taken=true with delivered");
        assert_eq!(asks.lock().unwrap().len(), 1);

        // Restarting after an early-acknowledged ask must NOT redeliver it.
        let second = make_digest(false);
        second.start();
        settle(&second).await;
        second.stop();
        let after_restart = parse_run(store.load().as_deref()).unwrap();
        assert_eq!(after_restart.redelivered.get("/p/alpha"), None);
        assert_eq!(asks.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn restart_before_on_bound_redelivers_once_and_late_on_bound_marks_taken() {
        let clock = Arc::new(FakeClock::new(instant_of("2026-12-01", "08:05", "UTC")));
        let store = Arc::new(MemoryStore::default());
        let listener: Arc<Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>> = Arc::default();
        let asks: Arc<Mutex<Vec<String>>> = Arc::default();

        let make_digest = || {
            let l2 = listener.clone();
            let asks_c = asks.clone();
            Digest::new(Deps {
                clock: clock.clone(),
                settings: Arc::new(|| (DigestSettings { enabled: true, time: "08:00".into() }, Some("UTC".into()))),
                managers: Arc::new(|| vec![fixed_manager("/p/beta", "beta", "mgr-beta")]),
                main_session: Arc::new(|| Some("main-1".into())),
                state: Arc::new(RowState(store.clone())),
                deliver_ask: Arc::new(move |_m, _from, register| {
                    let asks_c = asks_c.clone();
                    Box::pin(async move {
                        let cid = format!("session-{}", asks_c.lock().unwrap().len() + 1);
                        asks_c.lock().unwrap().push(cid.clone());
                        register(&cid);
                        Ok(AskOut { client_message_id: cid, started: false })
                    })
                }),
                on_turn_bound: Arc::new(move |cb| {
                    *l2.lock().unwrap() = Some(cb);
                    Box::new(|| {})
                }),
                existing_card: Arc::new(|_| Ok(None)),
                create_card: Arc::new(|_| Ok("card-1".into())),
                canonical: Arc::new(|id| id.to_owned()),
                waiting_tasks: None,
                resurfaced: None,
                voice_learned: None,
                journal_suggestions: None,
            })
        };

        // Boot 1: enqueued without turn_started -> taken MUST remain unset.
        let boot1 = make_digest();
        boot1.start();
        settle(&boot1).await;
        boot1.stop();
        let r1 = parse_run(store.load().as_deref()).unwrap();
        assert_eq!(r1.delivered.get("/p/beta").map(|d| d.client_message_id.as_str()), Some("session-1"));
        assert_eq!(r1.taken.get("/p/beta"), None, "enqueue alone must not mark taken");

        // Boot 2: restart redelivers ONCE, still un-taken until late `on_bound` fires.
        let boot2 = make_digest();
        boot2.start();
        settle(&boot2).await;
        let r2_before = parse_run(store.load().as_deref()).unwrap();
        assert_eq!(r2_before.redelivered.get("/p/beta"), Some(&true));
        assert_eq!(r2_before.delivered.get("/p/beta").map(|d| d.client_message_id.as_str()), Some("session-2"));
        assert_eq!(r2_before.taken.get("/p/beta"), None);
        // Late `turn_started` arrives after `delivered` persisted -> flips taken=true.
        listener.lock().unwrap().clone().unwrap()("session-2");
        let r2_after = parse_run(store.load().as_deref()).unwrap();
        assert_eq!(r2_after.taken.get("/p/beta"), Some(&true));
        boot2.stop();

        // Boot 3: already taken -> never redelivered again.
        let boot3 = make_digest();
        boot3.start();
        settle(&boot3).await;
        boot3.stop();
        assert_eq!(asks.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn deliver_ask_error_cleans_up_pre_registered_pending_and_acknowledged() {
        let clock = Arc::new(FakeClock::new(instant_of("2026-12-01", "08:05", "UTC")));
        let store = Arc::new(MemoryStore::default());
        let listener: Arc<Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>> = Arc::default();
        let l1 = listener.clone();
        let l2 = listener.clone();
        let digest = Digest::new(Deps {
            clock: clock.clone(),
            settings: Arc::new(|| (DigestSettings { enabled: true, time: "08:00".into() }, Some("UTC".into()))),
            managers: Arc::new(|| vec![fixed_manager("/p/err", "err", "mgr-err")]),
            main_session: Arc::new(|| Some("main-1".into())),
            state: Arc::new(RowState(store.clone())),
            deliver_ask: Arc::new(move |_m, _from, register| {
                let l = l1.clone();
                Box::pin(async move {
                    register("session-fail");
                    if let Some(cb) = l.lock().unwrap().clone() {
                        cb("session-fail");
                    }
                    Err("submit failed".into())
                })
            }),
            on_turn_bound: Arc::new(move |cb| {
                *l2.lock().unwrap() = Some(cb);
                Box::new(|| {})
            }),
            existing_card: Arc::new(|_| Ok(None)),
            create_card: Arc::new(|_| Ok("card-1".into())),
            canonical: Arc::new(|id| id.to_owned()),
            waiting_tasks: None,
            resurfaced: None,
            voice_learned: None,
            journal_suggestions: None,
        });
        digest.start();
        settle(&digest).await;
        let st = digest.0.st.lock().unwrap();
        assert!(st.pending.is_empty(), "failed deliver_ask must clear pending");
        assert!(st.acknowledged.is_empty(), "failed deliver_ask must clear acknowledged");
        drop(st);
        let run = parse_run(store.load().as_deref()).unwrap();
        assert_eq!(run.delivered.get("/p/err"), None);
        assert_eq!(run.taken.get("/p/err"), None);
        digest.stop();
    }
}
