//! "Tell me when that chat finishes" (`assistant-watch.service.ts`): watches an Assistant session sets on the user's
//! chats, kept in `assistant_watches` so they outlive a restart, and the news that reports on them.
//!
//! A watched chat's run ending (done, stopped, interrupted by a restart, or the watch expiring after 24 hours) is
//! recorded on the watch, then reported by waking the Assistant session for one short turn through the wake queue
//! (this service is one of its `WakeSource`s). A card on a watched chat wakes nothing: `watch_decision` goes to the
//! `emit` hook, where the Telegram relay (pending the shared card service) shows it with buttons. A report counts as
//! delivered only when its turn ends with an answer; after `MAX_REPORT_ATTEMPTS` failures a push names the chat
//! instead; a turn the user stopped closes its news with no retry and no push.
//!
//! Driven by `ports::Lifecycle`: `UserMessage` (arms a watch, notes when the user last asked), `ApprovalShown`,
//! `TurnEnded`, `Migrated`. The wake queue reads the news through `WakeSource`. Everything outside is in `Deps`.
use super::{
    telegram::ports::{ChatControl, Lifecycle, Outcome},
    wake::{WakeItem, WakeQueue, WakeSource},
};
use crate::notifications::{DetailStyle, Payload};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
};
use tokio::sync::broadcast;

/// Process-wide channel for `watch_decision` / `watch_reported` events consumed by the Telegram relay.
static WATCH_EVENTS: LazyLock<broadcast::Sender<(String, Value)>> = LazyLock::new(|| broadcast::channel(64).0);

pub fn watch_events() -> &'static broadcast::Sender<(String, Value)> {
    &WATCH_EVENTS
}

pub const MAX_ACTIVE_WATCHES: usize = 20;
pub const WATCH_TTL_MS: i64 = 24 * 3_600_000;
pub const MAX_REPORT_ATTEMPTS: u32 = 3;
const MAX_ASKED_RECORDS: usize = 1000;
const NOT_RUNNING: &str = "Watching chats is not available in this PPM process.";

#[derive(Clone, Debug, PartialEq)]
pub struct Watch {
    pub id: String,
    pub assistant_session_id: String,
    pub target_session_id: String,
    pub target_project: String,
    pub target_provider: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub armed_running: bool,
    pub status: String,
    pub last_event: Option<String>,
    pub fired_at: Option<i64>,
    pub delivered_at: Option<i64>,
    pub event_json: Option<String>,
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Watch> {
    Ok(Watch {
        id: r.get("id")?,
        assistant_session_id: r.get("assistant_session_id")?,
        target_session_id: r.get("target_session_id")?,
        target_project: r.get("target_project")?,
        target_provider: r.get("target_provider")?,
        created_at: r.get("created_at")?,
        expires_at: r.get("expires_at")?,
        armed_running: r.get::<_, i64>("armed_running")? != 0,
        status: r.get("status")?,
        last_event: r.get("last_event")?,
        fired_at: r.get("fired_at")?,
        delivered_at: r.get("delivered_at")?,
        event_json: r.get("event_json")?,
    })
}

// ── Storage (`assistant-hub-db.ts`) ───────────────────────────────────────────

pub fn get(db: &Connection, id: &str) -> rusqlite::Result<Option<Watch>> {
    Ok(db.query_row("SELECT * FROM assistant_watches WHERE id=?", [id], row).optional()?.map(|w| canonical_watch(db, w)))
}

fn canonical_watch(db: &Connection, mut watch: Watch) -> Watch {
    watch.assistant_session_id = crate::basic::sessions::live_id(db, &watch.assistant_session_id);
    watch.target_session_id = crate::basic::sessions::live_id(db, &watch.target_session_id);
    watch
}

#[derive(Default)]
pub struct Filter<'a> {
    pub status: Option<&'a str>,
    pub assistant: Option<&'a str>,
    pub target: Option<&'a str>,
}

pub fn list(db: &Connection, f: &Filter) -> rusqlite::Result<Vec<Watch>> {
    let assistant = f.assistant.map(|id| crate::basic::sessions::live_id(db, id));
    let target = f.target.map(|id| crate::basic::sessions::live_id(db, id));
    let mut stmt = db.prepare("SELECT * FROM assistant_watches ORDER BY created_at, id")?;
    let all = stmt.query_map([], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(all
        .into_iter()
        .map(|w| canonical_watch(db, w))
        .filter(|w| f.status.is_none_or(|s| w.status == s))
        .filter(|w| assistant.as_ref().is_none_or(|a| &w.assistant_session_id == a))
        .filter(|w| target.as_ref().is_none_or(|t| &w.target_session_id == t))
        .collect())
}

#[derive(Default)]
pub struct Patch {
    pub status: Option<&'static str>,
    pub armed_running: Option<bool>,
    pub last_event: Option<String>,
    pub fired_at: Option<i64>,
    pub delivered_at: Option<i64>,
    pub event_json: Option<String>,
}

/// Applies the patch; with `if_status` only while the watch is still in it. False when nothing changed.
pub fn update(db: &Connection, id: &str, p: &Patch, if_status: Option<&str>) -> rusqlite::Result<bool> {
    let mut sets: Vec<&str> = vec![];
    let mut values: Vec<rusqlite::types::Value> = vec![];
    macro_rules! set {
        ($col:literal, $v:expr) => {
            if let Some(v) = $v {
                sets.push(concat!($col, "=?"));
                values.push(v.into());
            }
        };
    }
    set!("status", p.status.map(str::to_owned));
    set!("armed_running", p.armed_running.map(i64::from));
    set!("last_event", p.last_event.clone());
    set!("fired_at", p.fired_at);
    set!("delivered_at", p.delivered_at);
    set!("event_json", p.event_json.clone());
    if sets.is_empty() {
        return Ok(get(db, id)?.is_some());
    }
    let mut sql = format!("UPDATE assistant_watches SET {} WHERE id=?", sets.join(","));
    values.push(id.to_owned().into());
    if let Some(s) = if_status {
        sql.push_str(" AND status=?");
        values.push(s.to_owned().into());
    }
    Ok(db.execute(&sql, rusqlite::params_from_iter(values))? > 0)
}

/// A session deleted: the watches it set and those on it go with it.
pub fn delete_for(db: &Connection, session_id: &str) -> rusqlite::Result<usize> {
    db.execute("DELETE FROM assistant_watches WHERE assistant_session_id=?1 OR target_session_id=?1", [session_id])
}

// ── State kept in `event_json` (`watch-state.ts`) ─────────────────────────────

const NOTIFY_KINDS: [&str; 2] = ["done", "stopped"];

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub notify_on: Vec<String>,
    /// Set once the watched chat's run ended (or the watch expired).
    pub event: Option<Value>,
    pub attempts: u32,
}

/// `notifyOn` as an agent sent it: a non-empty list of known kinds, each once; all when absent. A list naming only the
/// legacy `decision` would wake the Assistant for nothing, so it is refused.
pub fn parse_notify_on(raw: Option<&Value>, allow_empty: bool) -> Result<Vec<String>, String> {
    let Some(raw) = raw.filter(|v| !v.is_null()) else { return Ok(NOTIFY_KINDS.map(str::to_owned).to_vec()) };
    let known = |k: &Value| k == "decision" || NOTIFY_KINDS.iter().any(|n| k == n);
    let list = raw.as_array().filter(|a| !a.is_empty() && a.iter().all(known));
    let Some(list) = list else {
        return Err("`notifyOn` must be a non-empty list of \"done\", \"stopped\".".into());
    };
    let value: Vec<String> = NOTIFY_KINDS.iter().filter(|k| list.iter().any(|v| v == *k)).map(|k| (*k).to_owned()).collect();
    if value.is_empty() && !allow_empty {
        return Err("`notifyOn` must name \"done\", \"stopped\" or both. The watched chat's approval cards go to the user whatever it says.".into());
    }
    Ok(value)
}

pub fn read_state(w: &Watch) -> State {
    let all = || NOTIFY_KINDS.map(str::to_owned).to_vec();
    let Some(parsed) = w.event_json.as_deref().and_then(|j| serde_json::from_str::<Value>(j).ok()) else {
        return State { notify_on: all(), event: None, attempts: 0 };
    };
    State {
        notify_on: parse_notify_on(parsed.get("notifyOn"), true).unwrap_or_else(|_| all()),
        event: parsed.get("event").filter(|e| e.is_object()).cloned(),
        attempts: parsed["attempts"].as_u64().unwrap_or(0) as u32,
    }
}

pub fn write_state(s: &State) -> String {
    let mut v = json!({"notifyOn": s.notify_on});
    if let Some(e) = &s.event {
        v["event"] = e.clone();
    }
    if s.attempts > 0 {
        v["attempts"] = json!(s.attempts);
    }
    v.to_string()
}

/// Whether news of this kind wakes the Assistant: an expiry always does, an interruption counts as a stop.
pub fn wakes_for(kind: &str, notify_on: &[String]) -> bool {
    kind == "expired" || notify_on.iter().any(|k| k == if kind == "interrupted" { "stopped" } else { kind })
}

/// A watch fired, expired or not, whose news has not reached the user yet.
pub fn awaits_delivery(w: &Watch) -> bool {
    (w.status == "fired" || w.status == "expired") && w.delivered_at.is_none()
}

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map(|t| t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()).unwrap_or_default()
}

/// A watch as the Assistant's tools show it.
pub fn view(w: &Watch, title: &str) -> Value {
    let s = read_state(w);
    let mut v = json!({
        "watchId": w.id, "project": w.target_project, "sessionId": w.target_session_id, "providerId": w.target_provider,
        "title": title, "status": w.status, "notifyOn": s.notify_on, "createdAt": iso(w.created_at), "expiresAt": iso(w.expires_at),
    });
    if let Some(e) = &s.event {
        v["event"] = e["kind"].clone();
        v["eventAt"] = json!(iso(e["at"].as_i64().unwrap_or(0)));
    }
    if w.status == "fired" || w.status == "expired" {
        v["reported"] = json!(w.delivered_at.is_some());
    }
    v
}

// ── Pushes (`watch-push.ts`) ──────────────────────────────────────────────────

pub fn first_line(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.chars().count() > max {
        format!("{}…", line.chars().take(max - 1).collect::<String>())
    } else {
        line.to_owned()
    }
}
fn s<'a>(e: &'a Value, k: &str) -> &'a str {
    e[k].as_str().unwrap_or("")
}
fn title_of(e: &Value) -> String {
    let t = first_line(s(e, "title"), 80);
    if t.is_empty() { format!("Session {}", s(e, "sessionId").chars().take(8).collect::<String>()) } else { t }
}
fn headline(events: &[Value]) -> String {
    if let [e] = events {
        let head = match s(e, "kind") {
            "done" => "Chat finished",
            "stopped" => "Chat stopped",
            "interrupted" => "Chat interrupted by a restart",
            _ => "Watch expired, chat not finished",
        };
        return format!("{head}: {}", title_of(e));
    }
    format!("{} watched chats have news: {}", events.len(), events.iter().map(title_of).collect::<Vec<_>>().join(", "))
}

/// The Assistant reported: the push opens its session, where the report is, and quotes the first line.
pub fn reported_push(events: &[Value], report: &str, session_id: &str, provider_id: &str) -> Payload {
    let mut projects: Vec<&str> = vec![];
    for e in events {
        if !projects.contains(&s(e, "project")) {
            projects.push(s(e, "project"));
        }
    }
    Payload {
        title: headline(events),
        body: format!("{} — reported by PPM Assistant", projects.join(", ")),
        project: crate::assistant::sessions::PROJECT.into(),
        session_id: session_id.into(),
        provider_id: Some(provider_id.into()),
        session_title: Some(if let [e] = events { s(e, "title").to_owned() } else { "PPM Assistant".into() }),
        detail: Some(first_line(report, 300)),
        detail_style: Some(DetailStyle::Quote),
        ..Default::default()
    }
}

/// The Assistant could not report: the push says what happened by itself.
pub fn unreported_push(events: &[Value], session_id: &str, provider_id: &str) -> Payload {
    let only = if let [e] = events { Some(e) } else { None };
    let detail = only
        .map(|e| match s(e, "kind") {
            "done" => first_line(s(e, "finalText"), 300),
            "stopped" => first_line(s(e, "stopReason"), 300),
            _ => String::new(),
        })
        .unwrap_or_default();
    Payload {
        title: headline(events),
        body: match only {
            Some(e) => format!("{} — PPM Assistant could not write a report", s(e, "project")),
            None => "PPM Assistant could not write a report".into(),
        },
        project: only.map(|e| s(e, "project").to_owned()).unwrap_or_else(|| crate::assistant::sessions::PROJECT.into()),
        session_id: only.map(|e| s(e, "sessionId").to_owned()).unwrap_or_else(|| session_id.into()),
        provider_id: Some(only.map(|e| s(e, "providerId")).unwrap_or(provider_id).into()),
        session_title: Some(only.map(|e| s(e, "title")).unwrap_or("PPM Assistant").into()),
        detail: (!detail.is_empty()).then_some(detail),
        detail_style: (!detail_is_empty(only)).then_some(DetailStyle::Quote),
        ..Default::default()
    }
}
fn detail_is_empty(only: Option<&Value>) -> bool {
    only.is_none_or(|e| match s(e, "kind") {
        "done" => first_line(s(e, "finalText"), 300).is_empty(),
        "stopped" => first_line(s(e, "stopReason"), 300).is_empty(),
        _ => true,
    })
}

// ── The service ───────────────────────────────────────────────────────────────

/// How a turn of a watched chat ended, read back from the trace for a restart or an already-ended chat.
#[derive(Clone, Debug, PartialEq)]
pub struct TraceTurnEnd {
    pub kind: &'static str,
    pub at: i64,
    pub stop_reason: Option<String>,
}

pub struct Deps {
    pub db: Arc<dyn Fn() -> Result<crate::storage::Db, String> + Send + Sync>,
    pub control: Arc<dyn ChatControl>,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub canon: Arc<dyn Fn(&str) -> String + Send + Sync>,
    pub title: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    pub provider: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    pub bound_chats: Arc<dyn Fn(&str) -> Vec<String> + Send + Sync>,
    pub notify: Arc<dyn Fn(Payload) + Send + Sync>,
    pub turn_end_since: Arc<dyn Fn(&str, i64) -> Option<TraceTurnEnd> + Send + Sync>,
    /// `watch_decision` / `watch_reported`, for whoever relays them (the Telegram side).
    pub emit: Arc<dyn Fn(&str, Value) + Send + Sync>,
}

pub struct Request {
    pub assistant_session_id: String,
    pub target_session_id: String,
    pub target_project: String,
    pub target_provider: String,
    pub notify_on: Vec<String>,
    /// The chat is known to be starting a turn now, whatever its state reads.
    pub armed: bool,
}

#[derive(Debug, PartialEq)]
pub enum WatchResult {
    Watching { created: bool, watch: Value },
    AlreadyEnded(Value),
    Refused(String),
}

struct Inner {
    deps: Deps,
    queue: WakeQueue,
    running: Mutex<bool>,
    handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// When the user last wrote in each session (insertion order), what "already finished" is measured against.
    asked_at: Mutex<Vec<(String, i64)>>,
}

#[derive(Clone)]
pub struct WatchService(Arc<Inner>);

impl WatchService {
    pub fn new(deps: Deps, queue: WakeQueue) -> Self {
        Self(Arc::new(Inner { deps, queue, running: Mutex::new(false), handle: Mutex::new(None), asked_at: Mutex::default() }))
    }

    pub fn running(&self) -> bool {
        *self.0.running.lock().unwrap()
    }

    /// Subscribes, settles what a restart left behind and joins the wake queue. Calling it twice changes nothing.
    pub fn start(&self, mut rx: broadcast::Receiver<Lifecycle>) {
        if std::mem::replace(&mut *self.0.running.lock().unwrap(), true) {
            return;
        }
        self.0.queue.add_source(Arc::new(self.clone()));
        if let Err(e) = self.reconcile() {
            log_warn!("assistant-watch", "could not settle the watches a restart left: {e}");
        }
        let me = self.clone();
        *self.0.handle.lock().unwrap() = Some(tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => me.on_event(ev),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        }));
        self.tick();
    }

    pub fn stop(&self) {
        *self.0.running.lock().unwrap() = false;
        if let Some(h) = self.0.handle.lock().unwrap().take() {
            h.abort();
        }
    }

    fn db(&self) -> Result<crate::storage::Db, String> {
        (self.0.deps.db)()
    }
    fn canon(&self, id: &str) -> String {
        let current = (self.0.deps.canon)(id);
        self.db().map(|db| crate::basic::sessions::live_id(&db, &current)).unwrap_or(current)
    }
    fn now(&self) -> i64 {
        (self.0.deps.now)()
    }

    /// One name per chat on every surface a watch feeds.
    fn name_of(&self, session_id: &str) -> String {
        (self.0.deps.title)(session_id).unwrap_or_else(|| format!("Session {}", session_id.chars().take(8).collect::<String>()))
    }

    // ── What the Assistant's tools call ──────────────────────────────────────

    pub fn watch(&self, req: Request) -> WatchResult {
        if !self.running() {
            return WatchResult::Refused(NOT_RUNNING.into());
        }
        let (assistant, target) = (self.canon(&req.assistant_session_id), self.canon(&req.target_session_id));
        if assistant == target {
            return WatchResult::Refused("A session cannot watch itself.".into());
        }
        let Ok(db) = self.db() else { return WatchResult::Refused(NOT_RUNNING.into()) };
        let mine = list(&db, &Filter { status: Some("active"), assistant: Some(&assistant), ..Default::default() }).unwrap_or_default();
        if let Some(existing) = mine.iter().find(|w| w.target_session_id == target) {
            return WatchResult::Watching { created: false, watch: self.view(existing) };
        }
        if mine.len() >= MAX_ACTIVE_WATCHES {
            return WatchResult::Refused(format!("This conversation already watches {MAX_ACTIVE_WATCHES} chats; stop one with chat_unwatch first."));
        }
        let live = self.0.deps.control.live_state(&target);
        let running = req.armed || live.as_ref().is_some_and(|l| l.running);
        if !running {
            // It may have finished between the user asking and this call: say so rather than wait for a next run.
            let since = self.0.asked_at.lock().unwrap().iter().find(|(id, _)| *id == assistant).map(|(_, t)| *t).unwrap_or_else(|| self.now());
            if let Some(e) = (self.0.deps.turn_end_since)(&target, since) {
                let mut v = json!({"kind": e.kind, "endedAt": iso(e.at)});
                if let Some(r) = e.stop_reason {
                    v["stopReason"] = json!(r);
                }
                return WatchResult::AlreadyEnded(v);
            }
        }
        let now = self.now();
        let id = new_id();
        let inserted = db.execute(
            "INSERT INTO assistant_watches(id,assistant_session_id,target_session_id,target_project,target_provider,created_at,expires_at,armed_running,status,event_json)
             VALUES(?,?,?,?,?,?,?,?, 'active', ?)",
            params![id, assistant, target, req.target_project, req.target_provider, now, now + WATCH_TTL_MS, i64::from(running), write_state(&State { notify_on: req.notify_on, event: None, attempts: 0 })],
        );
        if let Err(e) = inserted {
            return WatchResult::Refused(e.to_string());
        }
        let watch = get(&db, &id).ok().flatten().expect("inserted");
        // A card already up is one the user should see now, not at the next one.
        if live.as_ref().is_some_and(|l| l.card) {
            self.relay_card(&watch, &Value::Null);
        }
        WatchResult::Watching { created: true, watch: self.view(&watch) }
    }

    /// Stops a watch this session set, its unreported news included.
    pub fn unwatch(&self, assistant_session_id: &str, watch_id: &str) -> Result<Value, String> {
        if !self.running() {
            return Err(NOT_RUNNING.into());
        }
        let db = self.db()?;
        let w = get(&db, watch_id).map_err(|e| e.to_string())?;
        let Some(w) = w.filter(|w| w.assistant_session_id == self.canon(assistant_session_id)) else {
            return Err("This conversation has no watch with that id; see chat_list_watches.".into());
        };
        if w.status != "active" && !awaits_delivery(&w) {
            return Err(format!("That watch is already over ({}).", w.status));
        }
        if !update(&db, &w.id, &Patch { status: Some("cancelled"), ..Default::default() }, Some(&w.status)).map_err(|e| e.to_string())? {
            return Err("That watch changed meanwhile; see chat_list_watches.".into());
        }
        Ok(self.view(&get(&db, &w.id).map_err(|e| e.to_string())?.expect("exists")))
    }

    /// This session's watches: running ones, unreported news, and those of the last day.
    pub fn list(&self, assistant_session_id: &str) -> Vec<Value> {
        let since = self.now() - WATCH_TTL_MS;
        let Ok(db) = self.db() else { return vec![] };
        let all = list(&db, &Filter { assistant: Some(&self.canon(assistant_session_id)), ..Default::default() }).unwrap_or_default();
        let kept: Vec<&Watch> = all.iter().filter(|w| w.status == "active" || awaits_delivery(w) || w.created_at >= since).collect();
        kept.iter().skip(kept.len().saturating_sub(50)).map(|w| self.view(w)).collect()
    }

    fn view(&self, w: &Watch) -> Value {
        view(w, &self.name_of(&w.target_session_id))
    }

    // ── Lifecycle ────────────────────────────────────────────────────────────

    pub fn on_event(&self, ev: Lifecycle) {
        let Ok(db) = self.db() else { return };
        match ev {
            Lifecycle::UserMessage { session_id, origin, .. } => {
                let id = self.canon(&session_id);
                if origin == "ws" || origin == "telegram" {
                    self.note_asked(&id);
                }
                // A watched chat starting a turn: if PPM stops before it ends, the turn was interrupted.
                for w in list(&db, &Filter { status: Some("active"), target: Some(&id), ..Default::default() }).unwrap_or_default() {
                    if !w.armed_running {
                        let _ = update(&db, &w.id, &Patch { armed_running: Some(true), ..Default::default() }, Some("active"));
                    }
                }
            }
            Lifecycle::ApprovalShown { session_id, request_id, card } => {
                // A deferred script schedule offered off PPM holds nothing: the chat goes on, so no watch hears it.
                if crate::collab::deferred::is_deferred_id(&request_id) {
                    return;
                }
                // Every watch on the chat relays it: `notifyOn` picks which ends wake the Assistant.
                for w in list(&db, &Filter { status: Some("active"), target: Some(&self.canon(&session_id)), ..Default::default() }).unwrap_or_default() {
                    self.relay_card(&w, &card);
                }
            }
            Lifecycle::TurnEnded { session_id, outcome, final_text, error, .. } => {
                let id = self.canon(&session_id);
                for w in list(&db, &Filter { status: Some("active"), target: Some(&id), ..Default::default() }).unwrap_or_default() {
                    let mut e = json!({"kind": if outcome == Outcome::Done { "done" } else { "stopped" }, "at": self.now()});
                    if let Some(t) = final_text.as_deref().filter(|t| !t.is_empty()) {
                        e["finalText"] = json!(t);
                    }
                    if outcome != Outcome::Done {
                        e["stopReason"] = json!(error.clone().unwrap_or_else(|| "Its turn was stopped before it finished.".into()));
                    }
                    self.fire(&db, &w, self.notice(&w, e), true);
                }
            }
            Lifecycle::Migrated { old_session_id, new_session_id } => {
                let mut asked = self.0.asked_at.lock().unwrap();
                if let Some(i) = asked.iter().position(|(id, _)| *id == old_session_id) {
                    let (_, t) = asked.remove(i);
                    asked.push((new_session_id, t));
                }
            }
            // The reference's watch hears only `approval_shown`: a queued card, a password card or a lost MCP sign-in is
            // not relayed.
            Lifecycle::Stream { .. } | Lifecycle::ApprovalResolved { .. } | Lifecycle::ApprovalQueued { .. } | Lifecycle::PpmOnlyCardShown { .. } | Lifecycle::McpSignInNeeded { .. } | Lifecycle::Woken { .. } => {}
        }
    }

    fn note_asked(&self, id: &str) {
        let mut asked = self.0.asked_at.lock().unwrap();
        asked.retain(|(i, _)| i != id);
        asked.push((id.to_owned(), self.now()));
        if asked.len() > MAX_ASKED_RECORDS {
            asked.remove(0);
        }
    }

    /// The Assistant's own "Chat completed" is held back while a report turn runs where a push of ours replaces it.
    pub fn holds_alert_for(&self, session_id: &str) -> bool {
        let id = self.canon(session_id);
        self.0.queue.reporting(&id) && (self.0.deps.bound_chats)(&id).is_empty()
    }

    // ── News ─────────────────────────────────────────────────────────────────

    fn notice(&self, w: &Watch, mut e: Value) -> Value {
        e["watchId"] = json!(w.id);
        e["project"] = json!(w.target_project);
        e["sessionId"] = json!(w.target_session_id);
        e["providerId"] = json!(w.target_provider);
        e["title"] = json!(self.name_of(&w.target_session_id));
        e
    }

    /// Records the news once (the first event wins); news nobody asked for ends the watch quietly. `report: false`
    /// leaves the turn to the caller, which records several and then starts one turn for all of them.
    fn fire(&self, db: &Connection, w: &Watch, event: Value, report: bool) {
        let mut state = read_state(w);
        let kind = s(&event, "kind").to_owned();
        let silent = !wakes_for(&kind, &state.notify_on);
        let now = self.now();
        state.event = Some(event);
        let recorded = update(
            db,
            &w.id,
            &Patch {
                status: Some(if kind == "expired" { "expired" } else { "fired" }),
                last_event: Some(kind),
                fired_at: Some(now),
                event_json: Some(write_state(&state)),
                delivered_at: silent.then_some(now),
                ..Default::default()
            },
            Some("active"),
        )
        .unwrap_or(false);
        if recorded && !silent && report {
            self.0.queue.schedule(&w.assistant_session_id);
        }
    }

    fn relay_card(&self, w: &Watch, card: &Value) {
        (self.0.deps.emit)(
            "watch_decision",
            json!({
                "watchId": w.id, "assistantSessionId": w.assistant_session_id, "targetSessionId": w.target_session_id,
                "targetProject": w.target_project, "targetProvider": w.target_provider,
                "targetTitle": self.name_of(&w.target_session_id), "card": card,
            }),
        );
    }

    // ── Clock and restart ────────────────────────────────────────────────────

    pub fn tick(&self) {
        if self.running() {
            self.0.queue.tick();
        }
    }

    /// A restart ends every running turn with no event. A watch armed on a running chat whose trace shows no end since
    /// the watch was set saw its turn cut off: interrupted. One whose trace does show an end missed only the event.
    fn reconcile(&self) -> Result<(), String> {
        let db = self.db()?;
        let now = self.now();
        for w in list(&db, &Filter { status: Some("active"), ..Default::default() }).map_err(|e| e.to_string())? {
            if w.expires_at <= now {
                self.fire(&db, &w, self.notice(&w, json!({"kind":"expired","at":now})), false);
                continue;
            }
            if !w.armed_running || self.0.deps.control.live_state(&w.target_session_id).is_some_and(|l| l.running) {
                continue;
            }
            let ended = (self.0.deps.turn_end_since)(&w.target_session_id, w.created_at);
            let e = match ended {
                Some(e) => {
                    let mut v = json!({"kind": e.kind, "at": e.at});
                    if let Some(r) = e.stop_reason {
                        v["stopReason"] = json!(r);
                    }
                    v
                }
                None => json!({"kind":"interrupted","at":now}),
            };
            self.fire(&db, &w, self.notice(&w, e), false);
        }
        // Reported by the tick that follows, one turn per Assistant session.
        Ok(())
    }

    fn rows_of(&self, db: &Connection, items: &[WakeItem]) -> Vec<Watch> {
        items.iter().filter_map(|i| get(db, &i.key).ok().flatten()).filter(awaits_delivery).collect()
    }
}

fn new_id() -> String {
    let mut b = [0u8; 16];
    crate::platform::fill_random_bytes(&mut b).expect("no random source");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

impl WakeSource for WatchService {
    fn name(&self) -> &'static str {
        "watch"
    }
    fn sessions(&self) -> Vec<String> {
        let Ok(db) = self.db() else { return vec![] };
        let mut out: Vec<String> = vec![];
        for w in list(&db, &Filter::default()).unwrap_or_default().into_iter().filter(awaits_delivery) {
            if !out.contains(&w.assistant_session_id) {
                out.push(w.assistant_session_id);
            }
        }
        out
    }
    fn pending(&self, assistant_session_id: &str) -> Vec<WakeItem> {
        if !self.running() {
            return vec![];
        }
        let Ok(db) = self.db() else { return vec![] };
        let mut rows: Vec<Watch> =
            list(&db, &Filter { assistant: Some(&self.canon(assistant_session_id)), ..Default::default() }).unwrap_or_default().into_iter().filter(awaits_delivery).collect();
        rows.sort_by_key(|w| w.fired_at.unwrap_or(0));
        rows.into_iter()
            .filter_map(|w| read_state(&w).event.map(|e| WakeItem { key: w.id.clone(), at: w.fired_at.unwrap_or(0), urgent: false, cap_exempt: false, watch: Some(e), news: None }))
            .collect()
    }
    fn delivered(&self, id: &str, items: &[WakeItem], text: &str) {
        let Ok(db) = self.db() else { return };
        let now = self.now();
        let mut reported: Vec<Value> = vec![];
        for w in self.rows_of(&db, items) {
            if !update(&db, &w.id, &Patch { delivered_at: Some(now), ..Default::default() }, Some(&w.status)).unwrap_or(false) {
                continue;
            }
            let Some(event) = read_state(&w).event else { continue };
            (self.0.deps.emit)(
                "watch_reported",
                json!({
                    "watchId": w.id, "assistantSessionId": id, "targetSessionId": w.target_session_id, "targetProject": w.target_project,
                    "targetTitle": event["title"], "kind": event["kind"], "text": text,
                }),
            );
            reported.push(event);
        }
        // An answer that says there is nothing to add needs no push of its own.
        if !reported.is_empty() && (self.0.deps.bound_chats)(id).is_empty() && text.trim().to_lowercase() != "[no reply]" {
            let provider = (self.0.deps.provider)(id).unwrap_or_else(|| "claude".into());
            (self.0.deps.notify)(reported_push(&reported, text, id, &provider));
        }
    }
    /// News whose report the user cut short: closed without a retry, a push or `watch_reported`.
    fn ended(&self, id: &str, items: &[WakeItem], by: &str) {
        let Ok(db) = self.db() else { return };
        let rows = self.rows_of(&db, items);
        log_info!("assistant-watch", "session={id} watch turn stopped by {by}: {} watch(es) closed unreported", rows.len());
        let now = self.now();
        for w in rows {
            let _ = update(&db, &w.id, &Patch { delivered_at: Some(now), ..Default::default() }, Some(&w.status));
        }
    }
    /// One more failed attempt for each watch; those out of attempts are pushed to the user as they are.
    fn failed(&self, id: &str, items: &[WakeItem], _why: &str) -> bool {
        let Ok(db) = self.db() else { return false };
        let now = self.now();
        let (mut exhausted, mut retry) = (vec![], false);
        for w in self.rows_of(&db, items) {
            let mut state = read_state(&w);
            state.attempts += 1;
            let done = state.attempts >= MAX_REPORT_ATTEMPTS;
            let saved = update(&db, &w.id, &Patch { event_json: Some(write_state(&state)), delivered_at: done.then_some(now), ..Default::default() }, Some(&w.status)).unwrap_or(false);
            if !saved {
                continue;
            }
            match (done, state.event) {
                (true, Some(e)) => exhausted.push(e),
                (false, _) => retry = true,
                _ => {}
            }
        }
        if !exhausted.is_empty() {
            let provider = (self.0.deps.provider)(id).unwrap_or_else(|| "claude".into());
            (self.0.deps.notify)(unreported_push(&exhausted, id, &provider));
        }
        retry
    }
    /// Watches past their time fire as expired.
    fn expire(&self) {
        if !self.running() {
            return;
        }
        let Ok(db) = self.db() else { return };
        let now = self.now();
        for w in list(&db, &Filter { status: Some("active"), ..Default::default() }).unwrap_or_default() {
            if w.expires_at <= now {
                self.fire(&db, &w, self.notice(&w, json!({"kind":"expired","at":now})), false);
            }
        }
    }
}

#[allow(dead_code)]
type _Asked = HashMap<String, i64>;

#[cfg(test)]
mod tests {
    use super::super::{
        telegram::ports::{Live, Outcome},
        wake::{tests as wt, WATCH_OPENER},
    };
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    struct Rig {
        wake: wt::Rig,
        svc: WatchService,
        dir: tempfile::TempDir,
        pushes: Arc<Mutex<Vec<Payload>>>,
        emitted: Arc<Mutex<Vec<(String, Value)>>>,
        chats: Arc<Mutex<Vec<String>>>,
        end: Arc<Mutex<Option<TraceTurnEnd>>>,
        clock: Arc<AtomicI64>,
    }
    fn rig() -> Rig {
        let wake = wt::rig();
        wake.queue.stop();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        Connection::open(&path).unwrap().execute_batch(include_str!("schema.sql")).unwrap();
        let (pushes, emitted, chats, end) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(None)));
        let clock = wake.clock.clone();
        let (p, e, c, t, ck, tt) = (pushes.clone(), emitted.clone(), chats.clone(), end.clone(), clock.clone(), path.clone());
        let deps = Deps {
            db: Arc::new(move || Connection::open(&tt).map(Into::into).map_err(|e| e.to_string())),
            control: wake.control.clone(),
            now: Arc::new(move || ck.load(Ordering::SeqCst)),
            canon: Arc::new(|id| id.to_owned()),
            title: Arc::new(|id| (id == "t1").then(|| "Deploy staging".to_owned())),
            provider: Arc::new(|_| Some("claude".into())),
            bound_chats: Arc::new(move |_| c.lock().unwrap().clone()),
            notify: Arc::new(move |x| p.lock().unwrap().push(x)),
            turn_end_since: Arc::new(move |_, _| t.lock().unwrap().clone()),
            emit: Arc::new(move |n, v| e.lock().unwrap().push((n.to_owned(), v))),
        };
        let svc = WatchService::new(deps, wake.queue.clone());
        let rx2 = wake.tx.subscribe();
        wake.queue.start(wake.tx.subscribe());
        svc.start(rx2);
        Rig { wake, svc, dir, pushes, emitted, chats, end, clock }
    }
    fn request(armed: bool) -> Request {
        Request { assistant_session_id: "a1".into(), target_session_id: "t1".into(), target_project: "shop".into(), target_provider: "claude".into(), notify_on: vec!["done".into(), "stopped".into()], armed }
    }
    fn target_done(text: &str) -> Lifecycle {
        Lifecycle::TurnEnded {
            session_id: "t1".into(), outcome: Outcome::Done, final_text: Some(text.into()), error: None, cancelled_by: None,
            turn_still_running: false, origin: Some("ws".into()), stop: None,
        }
    }
    async fn settle() {
        for _ in 0..6 {
            tokio::task::yield_now().await;
            tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        }
    }
    fn watch_of(r: &Rig) -> Watch {
        list(&Connection::open(r.dir.path().join("t.db")).unwrap(), &Filter::default()).unwrap().remove(0)
    }

    #[tokio::test]
    async fn migrated_watch_keeps_both_owner_and_target_aliases_and_fires() {
        let r = rig();
        let db = Connection::open(r.dir.path().join("t.db")).unwrap();
        db.execute_batch("CREATE TABLE codex_sessions(id TEXT PRIMARY KEY,thread_id TEXT);
            CREATE TABLE antigravity_sessions(id TEXT PRIMARY KEY,acp_id TEXT);
            CREATE TABLE cursor_sessions(id TEXT PRIMARY KEY,cli_id TEXT);
            INSERT INTO codex_sessions(id) VALUES('a1'),('t1');").unwrap();
        let WatchResult::Watching { created: true, watch } = r.svc.watch(request(true)) else { panic!("watching") };
        db.execute_batch("UPDATE codex_sessions SET thread_id='owner-thread' WHERE id='a1';
            UPDATE codex_sessions SET thread_id='target-thread' WHERE id='t1';").unwrap();
        for owner in ["a1", "owner-thread"] {
            for target in ["t1", "target-thread"] {
                let rows = list(&db, &Filter { assistant: Some(owner), target: Some(target), ..Default::default() }).unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].assistant_session_id, "owner-thread");
                assert_eq!(rows[0].target_session_id, "target-thread");
                let mut req = request(true);
                req.assistant_session_id = owner.into();
                req.target_session_id = target.into();
                assert!(matches!(r.svc.watch(req), WatchResult::Watching { created: false, .. }));
            }
        }
        let mut end = target_done("Finished after migration");
        if let Lifecycle::TurnEnded { session_id, .. } = &mut end { *session_id = "target-thread".into(); }
        r.svc.on_event(end);
        assert_eq!(get(&db, watch["watchId"].as_str().unwrap()).unwrap().unwrap().status, "fired");
        assert!(r.svc.unwatch("owner-thread", watch["watchId"].as_str().unwrap()).is_ok());
    }

    #[tokio::test]
    async fn a_watched_chat_ending_wakes_the_assistant_once_and_the_report_is_pushed() {
        let r = rig();
        *r.wake.control.live.lock().unwrap() = Some(Live { running: true, card: false, provider_id: None, turn_id: None });
        let WatchResult::Watching { created: true, watch } = r.svc.watch(request(false)) else { panic!("watching") };
        assert_eq!(watch["title"], "Deploy staging");
        assert_eq!(watch["status"], "active");
        // The same chat again is the same watch.
        assert!(matches!(r.svc.watch(request(false)), WatchResult::Watching { created: false, .. }));
        *r.wake.control.live.lock().unwrap() = None;
        r.wake.tx.send(target_done("Deployed <ok>")).unwrap();
        settle().await;
        let sent = r.wake.control.sent.lock().unwrap().clone();
        assert_eq!(sent, [("a1".to_owned(), WATCH_OPENER, 1, 0)]);
        assert_eq!(watch_of(&r).status, "fired");
        r.wake.tx.send(wt::done("Staging deployed.")).unwrap();
        settle().await;
        assert!(watch_of(&r).delivered_at.is_some());
        let pushes = r.pushes.lock().unwrap();
        assert_eq!(pushes.len(), 1, "no Telegram chat talks to this Assistant session");
        assert_eq!(pushes[0].title, "Chat finished: Deploy staging");
        assert_eq!(pushes[0].detail.as_deref(), Some("Staging deployed."));
        assert_eq!(r.emitted.lock().unwrap()[0].0, "watch_reported");
    }

    #[tokio::test]
    async fn a_bound_telegram_chat_and_a_no_reply_answer_need_no_push_and_notify_on_filters() {
        let r = rig();
        *r.chats.lock().unwrap() = vec!["5".into()];
        let mut req = request(true);
        req.notify_on = vec!["stopped".into()];
        r.svc.watch(req);
        r.wake.tx.send(target_done("x")).unwrap();
        settle().await;
        assert!(r.wake.control.sent.lock().unwrap().is_empty(), "done is not asked for");
        let w = watch_of(&r);
        assert!((w.status.as_str(), w.delivered_at.is_some()) == ("fired", true), "closed quietly");
        let r = rig();
        *r.chats.lock().unwrap() = vec!["5".into()];
        r.svc.watch(request(true));
        r.wake.tx.send(target_done("x")).unwrap();
        settle().await;
        r.wake.tx.send(wt::done("[no reply]")).unwrap();
        settle().await;
        assert!(r.pushes.lock().unwrap().is_empty());
        assert_eq!(r.emitted.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_limits_self_watch_unwatch_and_already_ended() {
        let r = rig();
        assert!(matches!(r.svc.watch(Request { target_session_id: "a1".into(), ..request(true) }), WatchResult::Refused(m) if m.contains("itself")));
        *r.end.lock().unwrap() = Some(TraceTurnEnd { kind: "done", at: 5_000, stop_reason: None });
        let WatchResult::AlreadyEnded(v) = r.svc.watch(request(false)) else { panic!("already ended") };
        assert_eq!(v["kind"], "done");
        assert_eq!(v["endedAt"], "1970-01-01T00:00:05.000Z");
        let WatchResult::Watching { watch, .. } = r.svc.watch(request(true)) else { panic!() };
        let id = watch["watchId"].as_str().unwrap().to_owned();
        assert!(r.svc.unwatch("someone-else", &id).is_err());
        assert_eq!(r.svc.unwatch("a1", &id).unwrap()["status"], "cancelled");
        assert!(r.svc.unwatch("a1", &id).unwrap_err().contains("already over"));
        assert_eq!(r.svc.list("a1").len(), 1);
        for n in 0..MAX_ACTIVE_WATCHES {
            r.svc.watch(Request { target_session_id: format!("c{n}"), ..request(true) });
        }
        assert!(matches!(r.svc.watch(Request { target_session_id: "c99".into(), ..request(true) }), WatchResult::Refused(m) if m.contains("20")));
    }

    #[tokio::test]
    async fn an_overdue_watch_expires_and_a_restart_settles_armed_watches() {
        let r = rig();
        r.svc.watch(request(false));
        r.clock.fetch_add(WATCH_TTL_MS + 1, Ordering::SeqCst);
        r.svc.0.queue.tick();
        settle().await;
        let w = watch_of(&r);
        assert_eq!((w.status.as_str(), w.last_event.as_deref()), ("expired", Some("expired")));
        assert_eq!(r.wake.control.sent.lock().unwrap().len(), 1, "an expiry always wakes the Assistant");
        // A restart: a watch armed on a chat whose trace shows no end was interrupted; one that did end is fired from the trace.
        for (end, kind) in [(None, "interrupted"), (Some(TraceTurnEnd { kind: "stopped", at: 7, stop_reason: Some("cut".into()) }), "stopped")] {
            let r = rig();
            r.svc.watch(request(true));
            r.svc.stop();
            *r.end.lock().unwrap() = end;
            let again = WatchService::new(
                Deps {
                    db: r.svc.0.deps.db.clone(), control: r.svc.0.deps.control.clone(), now: r.svc.0.deps.now.clone(), canon: r.svc.0.deps.canon.clone(),
                    title: r.svc.0.deps.title.clone(), provider: r.svc.0.deps.provider.clone(), bound_chats: r.svc.0.deps.bound_chats.clone(),
                    notify: r.svc.0.deps.notify.clone(), turn_end_since: r.svc.0.deps.turn_end_since.clone(), emit: r.svc.0.deps.emit.clone(),
                },
                r.wake.queue.clone(),
            );
            let (_tx, rx) = broadcast::channel(4);
            again.start(rx);
            assert_eq!(watch_of(&r).last_event.as_deref(), Some(kind));
        }
    }

    #[tokio::test]
    async fn a_report_that_keeps_failing_is_pushed_after_three_attempts_and_a_stopped_one_is_closed() {
        let r = rig();
        r.svc.watch(request(true));
        r.wake.tx.send(target_done("done")).unwrap();
        settle().await;
        for attempt in 1..=3 {
            r.wake.tx.send(Lifecycle::TurnEnded {
                session_id: "a1".into(), outcome: Outcome::Failed, final_text: None, error: Some("boom".into()), cancelled_by: None,
                turn_still_running: false, origin: None, stop: None,
            }).unwrap();
            settle().await;
            r.clock.fetch_add(61_000, Ordering::SeqCst);
            r.svc.0.queue.tick();
            settle().await;
            assert_eq!(read_state(&watch_of(&r)).attempts, attempt.min(3));
        }
        assert!(watch_of(&r).delivered_at.is_some());
        assert_eq!(r.pushes.lock().unwrap().len(), 1);
        assert!(r.pushes.lock().unwrap()[0].body.contains("could not write a report"));
        let r = rig();
        r.svc.watch(request(true));
        r.wake.tx.send(target_done("done")).unwrap();
        settle().await;
        r.wake.tx.send(Lifecycle::TurnEnded {
            session_id: "a1".into(), outcome: Outcome::Stopped, final_text: None, error: None, cancelled_by: Some("user".into()),
            turn_still_running: false, origin: None, stop: None,
        }).unwrap();
        settle().await;
        assert!(watch_of(&r).delivered_at.is_some() && r.pushes.lock().unwrap().is_empty() && r.emitted.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn cards_on_a_watched_chat_are_relayed_not_woken_for_and_notify_on_is_parsed() {
        let r = rig();
        r.svc.watch(request(true));
        r.wake.tx.send(Lifecycle::ApprovalShown { session_id: "t1".into(), request_id: "q".into(), card: json!({"tool":"Bash"}) }).unwrap();
        settle().await;
        let e = r.emitted.lock().unwrap().clone();
        assert_eq!((e[0].0.as_str(), e[0].1["card"]["tool"].clone()), ("watch_decision", json!("Bash")));
        assert!(r.wake.control.sent.lock().unwrap().is_empty());
        assert_eq!(parse_notify_on(None, false).unwrap(), ["done", "stopped"]);
        assert!(parse_notify_on(Some(&json!(["decision"])), false).is_err());
        assert!(parse_notify_on(Some(&json!(["decision"])), true).unwrap().is_empty());
        assert!(parse_notify_on(Some(&json!([])), false).is_err());
        assert!(wakes_for("expired", &[]) && wakes_for("interrupted", &["stopped".into()]) && !wakes_for("done", &["stopped".into()]));
    }

    #[tokio::test]
    async fn holds_alert_for_tracks_wake_reporting_and_unbound_telegram_chats() {
        let r = rig();
        assert!(!r.wake.queue.reporting("a1"));
        assert!(!r.svc.holds_alert_for("a1"));

        r.svc.watch(request(true));
        r.wake.tx.send(target_done("build green")).unwrap();
        settle().await;

        // While the Assistant's watch-report turn is running with no bound Telegram chats,
        // the chat's own "Chat completed" alert is held back because the watch push replaces it.
        assert!(r.wake.queue.reporting("a1"));
        assert!(r.svc.holds_alert_for("a1"));

        // If a Telegram chat is bound to the Assistant session, holds_alert_for yields to Telegram.
        r.chats.lock().unwrap().push("tg-chat-1".into());
        assert!(!r.svc.holds_alert_for("a1"));
        r.chats.lock().unwrap().clear();
        assert!(r.svc.holds_alert_for("a1"));

        // Once the Assistant's report turn finishes, reporting and holds_alert_for clear.
        r.wake.tx.send(Lifecycle::TurnEnded {
            session_id: "a1".into(), outcome: Outcome::Done, final_text: Some("Build is green.".into()), error: None, cancelled_by: None,
            turn_still_running: false, origin: Some("ppm".into()), stop: None,
        }).unwrap();
        settle().await;
        assert!(!r.wake.queue.reporting("a1"));
        assert!(!r.svc.holds_alert_for("a1"));
    }
}
