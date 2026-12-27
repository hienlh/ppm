//! Sends a session schedule's pending fire into its chat as a turn of its own, once that chat is
//! idle: no turn running, no card on screen (`session-schedule-dispatcher.ts`). A busy chat is waited
//! out on the chat's own events, never polled. One schedule turn per chat at a time; several
//! schedules pending for one chat go one after another.
//!
//! A fire counts as run only from the turn its own message opened. A Stop in the chat holds its
//! pending schedules until a later turn ends or a fire comes due. A failure that may pass is tried
//! again after 1, 5 and 15 minutes, and then the chat's schedules pause together, and the chat and the project's
//! manager are told (`pause_notice`). A failure that is the account's (usage cap, signed out) is not counted: the fire
//! waits and the chat is tried again every `ACCOUNT_RETRY` (hourly after six hours, with one more word to the manager). The hold, the
//! backoff and the waiting list live in memory; the database (`pending_since`) is the truth, and a
//! restart hands every pending fire over again. No chat is ever created.
use super::{pause_notice, run_block, session, store};
use crate::{api, chat::socket::{open_for_delivery, DeliveryChat}, notifications, Server};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::task::AbortHandle;

const FLIGHT_CHECK: Duration = Duration::from_secs(60);
const QUEUED_CHECK: Duration = Duration::from_secs(3);
const BACKOFF: [Duration; 3] = [Duration::from_secs(60), Duration::from_secs(300), Duration::from_secs(900)];
/// How long a chat waits before it is tried again after a failure that is its account's (capped, signed out): not the
/// schedule's fault, so no count and no pause, and no point in trying sooner than the account can change.
const ACCOUNT_RETRY: Duration = Duration::from_secs(900);
/// After this long on the account, the chat is tried only every `ACCOUNT_RETRY_LONG`, and the manager is told once.
const ACCOUNT_LONG_AFTER: Duration = Duration::from_secs(6 * 3600);
const ACCOUNT_RETRY_LONG: Duration = Duration::from_secs(3600);
/// Idle looks a message still said to be queued survives before it is taken as lost.
const QUEUED_IDLE_CHECKS: u32 = 3;
const OUTPUT_KEEP: usize = 2000;
/// How long one piece of delivery's database work keeps trying while the database is busy. Not long: the dispatcher
/// pumps one chat after another.
const DB_BUDGET: Duration = Duration::from_secs(30);
/// When a chat is tried again after its schedule could not go in because the database was busy.
const BUSY_RETRY: Duration = Duration::from_secs(15);
/// How many tries in a row may meet a busy database (about five minutes) before it counts as an ordinary failure,
/// told to the user like any other: the database stuck that long is a fault, and a provider's own error that happens to
/// say "database is locked" must not be sent again forever.
const BUSY_TRIES: usize = 20;

#[derive(Clone)]
struct Chat {
    session_id: String,
    project: String,
    provider: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Sending,
    Queued,
    Started,
}

#[derive(Clone, Default)]
struct End {
    cancelled: bool,
    /// `done`, `stopped` (a stop notice came with it) or `failed` (an error and nothing else).
    outcome: String,
    error: Option<String>,
    stop_subtype: Option<String>,
    stop_title: Option<String>,
    final_text: String,
}

struct Flight {
    schedule: Value,
    chat: Chat,
    client: String,
    phase: Phase,
    run_id: Option<i64>,
    opened: bool,
    /// The turn the message opened (`turn_started`'s id), kept on the run so the Schedules window opens it there.
    turn_id: Option<String>,
    worked: bool,
    early_end: Option<End>,
    check: Option<AbortHandle>,
    idle_checks: u32,
}

#[derive(Default)]
struct Backoff {
    failures: usize,
    until_ms: Option<i64>,
    timer: Option<AbortHandle>,
    /// Tries in a row that met a busy database (`wait_for_database`), not counted as failures up to `BUSY_TRIES`.
    busy: usize,
    /// The user was already told the chat waits on its account, so a retry that meets the same trouble stays quiet.
    account_told: bool,
    /// When the chat first waited on its account in this streak (epoch ms).
    account_since: Option<i64>,
    /// The manager was told the wait has gone past `ACCOUNT_LONG_AFTER`.
    account_long_told: bool,
}

#[derive(Default)]
struct D {
    started: bool,
    waiting: HashMap<String, BTreeSet<i64>>,
    flights: HashMap<String, Flight>,
    held: HashSet<String>,
    backoff: HashMap<String, Backoff>,
    /// `<schedule id>@<pending since>`: the pending periods the user was already told were held up.
    told: HashSet<String>,
    watchers: HashSet<String>,
    /// Chats to look at again: a loop started with the dispatcher pumps each, so that delivery never
    /// awaits itself (a retry timer, a turn's end).
    wake: Option<tokio::sync::mpsc::UnboundedSender<String>>,
}

#[derive(Clone, Default)]
pub struct Dispatcher(Arc<Mutex<D>>);

impl Dispatcher {
    /// Starts delivery; the receiver yields the chats to pump, for a loop the caller runs.
    pub fn start(&self) -> tokio::sync::mpsc::UnboundedReceiver<String> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut d = self.0.lock().unwrap();
        d.started = true;
        d.wake = Some(tx);
        rx
    }
    fn send(&self, session: &str) {
        if let Some(tx) = &self.0.lock().unwrap().wake {
            let _ = tx.send(session.to_owned());
        }
    }
    pub fn held_sessions(&self) -> HashSet<String> {
        self.0.lock().unwrap().held.clone()
    }
    /// When the chat is tried again after a failed send or turn (epoch ms).
    pub fn retry_at(&self, session: &str) -> Option<i64> {
        self.0.lock().unwrap().backoff.get(session).filter(|b| b.timer.is_some()).and_then(|b| b.until_ms)
    }
    /// The provider renamed the chat: everything kept under the old id follows it.
    pub fn rename(&self, old: &str, new: &str) {
        if old == new || old.is_empty() || new.is_empty() {
            return;
        }
        let mut d = self.0.lock().unwrap();
        if let Some(ids) = d.waiting.remove(old) {
            d.waiting.entry(new.to_owned()).or_default().extend(ids);
        }
        if let Some(b) = d.backoff.remove(old) {
            d.backoff.insert(new.to_owned(), b);
        }
        if d.held.remove(old) {
            d.held.insert(new.to_owned());
        }
        if let Some(mut f) = d.flights.remove(old) {
            f.chat.session_id = new.to_owned();
            d.flights.insert(new.to_owned(), f);
        }
        if d.watchers.remove(old) {
            d.watchers.insert(new.to_owned());
        }
    }
}

/// Follows a chat a provider renamed (`session-schedule-lifecycle.ts::followRenamedChats` +
/// `session-schedule-dispatcher.ts::onMigrated`): moves in-memory delivery state and retargets
/// stored session schedules to the chat's new id.
pub async fn on_migrated(s: &Server, old: &str, new: &str) {
    if old == new || old.is_empty() || new.is_empty() {
        return;
    }
    s.schedules.dispatch().rename(old, new);
    let (old_id, new_id) = (old.to_owned(), new.to_owned());
    if q(s, move |db| session::retarget(db, &old_id, &new_id)).await.unwrap_or(0) > 0 {
        // Schedules now aim at another chat: a change the task-time pass must see.
        super::announce(s);
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Delivery's database work, tried again while the database is busy; `None` (logged) when it still fails. `f` may run
/// more than once, so it must be one statement, one transaction, or reads before a single write.
#[track_caller]
fn q<T: Send + 'static>(
    s: &Server,
    f: impl Fn(&Connection) -> rusqlite::Result<T> + Send + Sync + 'static,
) -> impl std::future::Future<Output = Option<T>> + Send {
    let work = api::db_retry(s.clone(), DB_BUDGET, move |db| Ok(f(db)?));
    async move {
        match work.await {
            Ok(v) => Some(v),
            Err(e) => {
                plog!(Warn, "scheduler", "", "schedule delivery: database error: {}", e.1);
                None
            }
        }
    }
}

/// A session schedule that is on, not paused, and has a fire waiting.
fn deliverable(row: &Value) -> bool {
    row["kind"] == "session" && row["enabled"].as_i64() == Some(1) && row["paused_reason"].is_null() && !row["pending_since"].is_null() && !row["target_session_id"].is_null()
}

/// A delivery's progress (due, started, ended, failed, held up, paused): a schedule running its course.
fn announce(s: &Server) {
    super::announce_run(s);
}

fn canonical(db: &Connection, id: &str) -> String {
    crate::basic::sessions::live_id(db, id)
}

/// The target as delivery may use it. A Claude chat whose conversation is gone from disk is refused:
/// resumed, the provider would start it fresh under the same id, and a schedule never creates a chat.
fn delivery_target(db: &Connection, id: &str) -> Result<session::Target, String> {
    let target = session::resolve_target(db, id)?;
    if target.provider == "claude" && !crate::chat::socket::transcript_exists(&target.project_path, &target.session_id) { // provider-lint: allow(only a Claude chat is lost when its transcript is gone)
        return Err("The chat's conversation is no longer on this machine.".into());
    }
    Ok(target)
}

// ---- the scheduler's side ---------------------------------------------------------------------------

/// The scheduler says this schedule has a fire waiting to be delivered.
pub async fn due(s: &Server, schedule_id: i64) {
    let Some(schedule) = q(s, move |db| store::get(db, schedule_id)).await.flatten() else { return };
    if !s.schedules.dispatch().0.lock().unwrap().started || !deliverable(&schedule) {
        return;
    }
    let raw = schedule["target_session_id"].as_str().unwrap_or("").to_owned();
    let session = q(s, {
        let raw = raw.clone();
        move |db| Ok(canonical(db, &raw))
    })
    .await
    .unwrap_or(raw.clone());
    // A chat renamed while PPM was not listening: the schedules follow it now.
    if session != raw && q(s, { let (a, b) = (raw.clone(), session.clone()); move |db| session::retarget(db, &a, &b) }).await.unwrap_or(0) > 0 {
        announce(s);
    }
    {
        let mut d = s.schedules.dispatch().0.lock().unwrap();
        d.waiting.entry(session.clone()).or_default().insert(schedule_id);
        // A fire coming due (or Run now) is the user's timer speaking again: it ends a Stop's hold.
        if d.held.remove(&session) {
            drop(d);
            announce(s);
        }
    }
    pump(s, session).await;
}

// ---- delivery -----------------------------------------------------------------------------------------

/// Sends the oldest pending schedule of this chat, if the chat is idle and nothing is in flight.
pub async fn pump(s: &Server, asked: String) {
    let d = s.schedules.dispatch().clone();
    let session = q(s, { let a = asked.clone(); move |db| Ok(canonical(db, &a)) }).await.unwrap_or(asked);
    let ids: Vec<i64> = {
        let g = d.0.lock().unwrap();
        // Stopped by the user, backing off after a failure, or one already on its way.
        if !g.started || g.flights.contains_key(&session) || g.held.contains(&session) || g.backoff.get(&session).is_some_and(|b| b.timer.is_some()) {
            return;
        }
        g.waiting.get(&session).map(|w| w.iter().copied().collect()).unwrap_or_default()
    };
    if ids.is_empty() {
        return;
    }
    // The ids read here; one added meanwhile (another fire of this chat due at the same moment) is not dropped below.
    let asked: HashSet<i64> = ids.iter().copied().collect();
    let rows = q(s, move |db| {
        let mut out = Vec::new();
        for id in &ids {
            if let Some(r) = store::get(db, *id)? {
                out.push(r);
            }
        }
        Ok(out)
    })
    .await;
    // Unread (the database still busy after the retries): the fires stay waiting for the next look, not dropped.
    let Some(rows) = rows else { return };
    let mut ready: Vec<Value> = rows.iter().filter(|r| deliverable(r)).cloned().collect();
    {
        let mut g = d.0.lock().unwrap();
        let keep: HashSet<i64> = ready.iter().filter_map(|r| r["id"].as_i64()).collect();
        if let Some(w) = g.waiting.get_mut(&session) {
            w.retain(|id| !asked.contains(id) || keep.contains(id));
            if w.is_empty() {
                g.waiting.remove(&session);
            }
        }
    }
    ready.sort_by(|a, b| a["pending_since"].as_str().cmp(&b["pending_since"].as_str()).then(a["id"].as_i64().cmp(&b["id"].as_i64())));
    let Some(schedule) = ready.into_iter().next() else { return };
    let target = q(s, { let session = session.clone(); move |db| Ok(delivery_target(db, &session)) }).await;
    let target = match target {
        Some(Ok(t)) => t,
        Some(Err(reason)) => return pause_all(s, &session, &reason).await,
        None => return,
    };
    let chat = Chat { session_id: target.session_id.clone(), project: target.project_name.clone(), provider: target.provider.clone() };
    let delivery = match open_for_delivery(s.clone(), chat.project.clone(), session.clone()).await {
        Ok(c) => c,
        Err(e) => return failed(s, &session, schedule, chat, format!("PPM could not send it into its chat: {}.", e.1), false).await,
    };
    ensure_watcher(s, &session, &delivery);
    let live = delivery.live();
    if live.card {
        return held_up(s, &schedule, &chat).await;
    }
    if live.running {
        // Its turn's end brings this back.
        return;
    }
    let client = format!("schedule-{}", uuid::Uuid::new_v4());
    {
        let mut g = d.0.lock().unwrap();
        if g.flights.contains_key(&session) {
            return;
        }
        g.flights.insert(session.clone(), Flight { schedule: schedule.clone(), chat: chat.clone(), client: client.clone(), phase: Phase::Sending, run_id: None, opened: false, turn_id: None, worked: false, early_end: None, check: None, idle_checks: 0 });
    }
    let reference = run_block::reference(&schedule, now_ms());
    let text = run_block::neutralize_ppm_tags(schedule["prompt"].as_str().unwrap_or(""));
    let content = match run_block::encode(&text, &reference, &chat.provider) {
        Ok(c) => c,
        Err(e) => {
            d.0.lock().unwrap().flights.remove(&session);
            return failed(s, &session, schedule, chat, format!("PPM could not send it into its chat: {e}."), false).await;
        }
    };
    let submitted = delivery.submit(json!({"type":"message","clientMessageId":client,"content":content,"origin":"schedule"}));
    let key = d.0.lock().unwrap().flights.iter().find(|(_, f)| f.client == client).map(|(k, _)| k.clone());
    let Some(current) = key else { return }; // stopped meanwhile
    let queued = match submitted {
        Ok(q) => q,
        Err(e) => {
            d.0.lock().unwrap().flights.remove(&current);
            let reachable = q(s, { let c = current.clone(); move |db| Ok(delivery_target(db, &c)) }).await;
            if let Some(Err(reason)) = reachable {
                return pause_all(s, &current, &reason).await;
            }
            return failed(s, &current, schedule, chat, format!("PPM could not send it into its chat: {e}."), false).await;
        }
    };
    let (early, opened) = {
        let mut g = d.0.lock().unwrap();
        let Some(f) = g.flights.get_mut(&current) else { return };
        (f.early_end.take(), f.opened)
    };
    if !queued {
        begin(s, &current).await;
        if let Some(end) = early {
            end_flight(s, &current, end, false).await;
        }
        return;
    }
    // Queued behind a turn that began after the quiet check: only the turn naming this message as
    // its own is its run.
    if opened {
        return begin(s, &current).await;
    }
    {
        let mut g = d.0.lock().unwrap();
        if let Some(f) = g.flights.get_mut(&current) {
            f.phase = Phase::Queued;
        }
    }
    watch(s, &current, if early.is_some() { QUEUED_CHECK } else { FLIGHT_CHECK });
}

/// Listens to the chat while it has anything waiting or in flight.
fn ensure_watcher(s: &Server, session: &str, chat: &DeliveryChat) {
    let d = s.schedules.dispatch().clone();
    if !d.0.lock().unwrap().watchers.insert(session.to_owned()) {
        return;
    }
    let (s, mut session, mut events) = (s.clone(), session.to_owned(), chat.events());
    tokio::spawn(async move {
        let mut turn = End::default();
        let mut saw_done = false;
        loop {
            let event = match events.recv().await {
                Ok(e) => e,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            };
            match event["type"].as_str() {
                Some("session_migrated") => {
                    if let (Some(old), Some(new)) = (event["oldSessionId"].as_str(), event["newSessionId"].as_str()) {
                        if old == session && !new.is_empty() && new != old {
                            on_migrated(&s, old, new).await;
                            session = new.to_owned();
                        }
                    }
                }
                Some("turn_started") => on_turn_started(&s, &session, event["clientMessageId"].as_str(), event["turnId"].as_str()).await,
                Some("text") | Some("tool_use") => {
                    let shows = event["type"] == "tool_use" || event["content"].as_str().is_some_and(|c| !c.trim().is_empty());
                    if shows {
                        let mut g = s.schedules.dispatch().0.lock().unwrap();
                        if let Some(f) = g.flights.get_mut(&session) {
                            if f.phase != Phase::Queued || f.opened {
                                f.worked = true;
                                if event["type"] == "text" {
                                    turn.final_text.push_str(event["content"].as_str().unwrap_or(""));
                                }
                            }
                        }
                    }
                }
                Some("error") => turn.error = event["message"].as_str().map(str::to_owned),
                Some("turn_stop") => {
                    turn.stop_subtype = event["stop"]["subtype"].as_str().map(str::to_owned);
                    turn.stop_title = event["stop"]["message"].as_str().map(|m| m.lines().next().unwrap_or("").to_owned());
                }
                Some("done") => {
                    saw_done = true;
                    let mut end = std::mem::take(&mut turn);
                    end.outcome = if end.stop_subtype.is_some() { "stopped" } else if end.error.is_some() { "failed" } else { "done" }.into();
                    turn_ended(&s, &session, end).await;
                }
                Some("phase_changed") if event["phase"] == "idle" => {
                    // A turn that ended without `done` was stopped on request.
                    if !std::mem::take(&mut saw_done) {
                        let end = End { cancelled: true, outcome: "stopped".into(), ..std::mem::take(&mut turn) };
                        turn_ended(&s, &session, end).await;
                    }
                    turn = End::default();
                }
                Some("approval_resolved") => wake(&s, &session),
                _ => {}
            }
            // Nothing waiting and nothing in flight: no reason to listen.
            let mut g = s.schedules.dispatch().0.lock().unwrap();
            if !g.waiting.contains_key(&session) && !g.flights.contains_key(&session) && !g.held.contains(&session) && !g.backoff.contains_key(&session) {
                g.watchers.remove(&session);
                return;
            }
        }
        s.schedules.dispatch().0.lock().unwrap().watchers.remove(&session);
    });
}

async fn on_turn_started(s: &Server, session: &str, client: Option<&str>, turn_id: Option<&str>) {
    let mut delivered = None;
    let (begin_now, record) = {
        let mut g = s.schedules.dispatch().0.lock().unwrap();
        match (g.flights.get_mut(session), client) {
            (Some(f), Some(c)) if f.client == c => {
                if !f.opened {
                    delivered = Some((f.schedule["id"].clone(), f.schedule["name"].as_str().unwrap_or("").to_owned()));
                }
                f.opened = true;
                let mut record = None;
                if let Some(t) = turn_id.filter(|t| !t.is_empty() && f.turn_id.is_none()) {
                    f.turn_id = Some(t.to_owned());
                    // The run may already be recorded: a message the chat took at once starts before its turn is named.
                    record = f.run_id.map(|run| (run, t.to_owned()));
                }
                (f.phase == Phase::Queued, record)
            }
            _ => (false, None),
        }
    };
    if let Some((id, name)) = delivered {
        plog!(Info, "scheduler", "", "session={session}: schedule {id} ({name}) delivered; its turn {} started", turn_id.unwrap_or("?"));
    }
    if let Some((run, turn)) = record {
        if let Err(e) = api::db(s.clone(), move |db| Ok(store::set_run_turn(db, run, &turn)?)).await {
            log_warn!("scheduler", "could not record the turn of run {run}: {}", e.1);
        }
        announce(s);
    }
    if begin_now {
        begin(s, session).await;
    }
}

async fn turn_ended(s: &Server, session: &str, end: End) {
    let d = s.schedules.dispatch().clone();
    let mut announce_hold = false;
    let action = {
        let mut g = d.0.lock().unwrap();
        // A turn stopped on request holds what is pending for this chat; any other end releases it.
        if end.cancelled {
            if g.waiting.contains_key(session) && g.held.insert(session.to_owned()) {
                announce_hold = true;
            }
        } else if g.held.remove(session) {
            announce_hold = true;
        }
        match g.flights.get_mut(session) {
            None => 0,
            Some(f) if f.phase == Phase::Sending => {
                f.early_end = Some(end.clone());
                1
            }
            Some(f) if f.phase == Phase::Queued => 2,
            Some(_) => 3,
        }
    };
    if announce_hold {
        announce(s);
    }
    match action {
        0 => wake(s, session),
        2 => watch(s, session, QUEUED_CHECK),
        3 => end_flight(s, session, end, false).await,
        _ => {}
    }
}

/// A chat event that may have freed the chat: look again once the event has played out.
fn wake(s: &Server, session: &str) {
    let has = s.schedules.dispatch().0.lock().unwrap().waiting.contains_key(session);
    if has {
        wake_soon(s, session);
    }
}
fn wake_soon(s: &Server, session: &str) {
    s.schedules.dispatch().send(session);
}

/// The loop that pumps every chat the dispatcher asks to look at again.
pub async fn run(s: Server, mut wakes: tokio::sync::mpsc::UnboundedReceiver<String>) {
    while let Some(session) = wakes.recv().await {
        pump(&s, session).await;
    }
}

/// Look at the flight's chat again after `after`, replacing any look already planned.
fn watch(s: &Server, session: &str, after: Duration) {
    let (server, key) = (s.clone(), session.to_owned());
    let handle = tokio::spawn(async move {
        tokio::time::sleep(after).await;
        look(&server, &key).await;
    });
    let mut g = s.schedules.dispatch().0.lock().unwrap();
    match g.flights.get_mut(session) {
        Some(f) => {
            if let Some(old) = f.check.replace(handle.abort_handle()) {
                old.abort();
            }
        }
        None => handle.abort(),
    }
}

/// A flight checked against the chat's live state, so nothing PPM failed to hear holds the chat forever.
async fn look(s: &Server, asked: &str) {
    let session = q(s, { let a = asked.to_owned(); move |db| Ok(canonical(db, &a)) }).await.unwrap_or_else(|| asked.to_owned());
    let session = session.as_str();
    let (phase, project) = {
        let mut g = s.schedules.dispatch().0.lock().unwrap();
        let Some(f) = g.flights.get_mut(session) else { return };
        f.check = None;
        (f.phase, f.chat.project.clone())
    };
    let idle = s.chats.live(&project, session).is_none_or(|l| !l.running && !l.card);
    match phase {
        Phase::Started => {
            if idle {
                plog!(Warn, "scheduler", "", "session={session}: a schedule's turn ended unheard; the run is closed");
                end_flight(s, session, End { outcome: "stopped".into(), error: Some("PPM did not hear how this turn ended.".into()), ..Default::default() }, true).await;
            } else {
                watch(s, session, FLIGHT_CHECK);
            }
        }
        Phase::Queued => {
            if !idle {
                if let Some(f) = s.schedules.dispatch().0.lock().unwrap().flights.get_mut(session) {
                    f.idle_checks = 0;
                }
                return watch(s, session, FLIGHT_CHECK);
            }
            let lost = {
                let mut g = s.schedules.dispatch().0.lock().unwrap();
                match g.flights.get_mut(session) {
                    Some(f) => {
                        f.idle_checks += 1;
                        f.idle_checks >= QUEUED_IDLE_CHECKS
                    }
                    None => return,
                }
            };
            if !lost {
                return watch(s, session, FLIGHT_CHECK);
            }
            s.schedules.dispatch().0.lock().unwrap().flights.remove(session);
            plog!(Info, "scheduler", "", "session={session}: a schedule's queued message was dropped before its turn opened; it stays pending");
            wake_soon(s, session);
        }
        Phase::Sending => {}
    }
}

async fn begin(s: &Server, session: &str) {
    let (schedule, recurring) = {
        let mut g = s.schedules.dispatch().0.lock().unwrap();
        let Some(f) = g.flights.get_mut(session) else { return };
        f.phase = Phase::Started;
        let id = f.schedule["id"].as_i64().unwrap_or(0);
        let schedule = f.schedule.clone();
        if let Some(w) = g.waiting.get_mut(session) {
            w.remove(&id);
            if w.is_empty() {
                g.waiting.remove(session);
            }
        }
        g.told.retain(|k| !k.starts_with(&format!("{id}@")));
        (schedule, id)
    };
    watch(s, session, FLIGHT_CHECK);
    let _ = recurring;
    let (id, sid) = (schedule["id"].as_i64().unwrap_or(0), session.to_owned());
    let turn = s.schedules.dispatch().0.lock().unwrap().flights.get(session).and_then(|f| f.turn_id.clone());
    let turn_written = turn.is_some();
    // Read again: the schedule may have been edited or deleted while its message went in.
    let run_id = q(s, move |db| {
        // One transaction: tried again after a busy answer, it must not leave a second run row behind.
        let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
        let Some(current) = store::get(&tx, id)? else { return Ok(None) };
        if current["recurring"].as_i64() == Some(1) {
            tx.execute("UPDATE schedules SET pending_since=NULL, updated_at=datetime('now') WHERE id=?", [id])?;
        }
        tx.execute("UPDATE schedules SET last_run_at=?, updated_at=datetime('now') WHERE id=?", rusqlite::params![store::iso_now(), id])?;
        let run = store::insert_run(&tx, id, Some(&sid), "running")?;
        if let Some(turn) = turn.as_deref() {
            store::set_run_turn(&tx, run, turn)?;
        }
        tx.commit()?;
        Ok(Some(run))
    })
    .await
    .flatten();
    attach_run(s, session, run_id, turn_written).await;
    announce(s);
}

/// Puts the run `begin` recorded on its flight. A turn named after `begin` read the flight but before the run was on it
/// found no run to write its id on and only kept it on the flight (`on_turn_started`); it is written now, or the run
/// would never know its turn. A turn `begin` already wrote is not written again.
async fn attach_run(s: &Server, session: &str, run_id: Option<i64>, turn_written: bool) {
    let late = {
        let mut g = s.schedules.dispatch().0.lock().unwrap();
        let Some(f) = g.flights.get_mut(session) else { return };
        f.run_id = run_id;
        run_id.zip(f.turn_id.clone().filter(|_| !turn_written))
    };
    if let Some((run, turn)) = late {
        if let Err(e) = api::db(s.clone(), move |db| Ok(store::set_run_turn(db, run, &turn)?)).await {
            log_warn!("scheduler", "could not record the turn of run {run}: {}", e.1);
        }
    }
}

/// `turnFailed`: the provider threw, or an error (not the user, not the turn limit) cut it off.
fn turn_failed(end: &End) -> bool {
    if end.cancelled {
        return false;
    }
    end.outcome == "failed" || (end.outcome == "stopped" && end.stop_subtype.as_deref() != Some("error_max_turns"))
}

/// The schedule's turn is over. A one-shot goes only when that turn did not fail. A failed turn that
/// did nothing visible is tried again; one that failed after it started working is not, since its
/// tools may already have acted. `unheard`: PPM closed the turn itself.
async fn end_flight(s: &Server, session: &str, end: End, unheard: bool) {
    let flight = {
        let mut g = s.schedules.dispatch().0.lock().unwrap();
        let Some(f) = g.flights.remove(session) else { return };
        if let Some(c) = &f.check {
            c.abort();
        }
        f
    };
    if let Some(run_id) = flight.run_id {
        let ok = end.outcome == "done" && end.stop_subtype.is_none();
        let why = if end.cancelled { Some("stopped by user".to_owned()) } else { end.error.clone().or(end.stop_title.clone()).or_else(|| (!ok).then(|| format!("the turn {}", end.outcome))) };
        let output: String = end.final_text.chars().take(OUTPUT_KEEP).collect();
        let error = if ok { None } else { Some(why.unwrap_or_else(|| "the turn did not finish".into()).chars().take(OUTPUT_KEEP).collect::<String>()) };
        q(s, move |db| {
            db.execute(
                "UPDATE schedule_runs SET status=?, ended_at=?, output_truncated=?, error=? WHERE id=?",
                rusqlite::params![if ok { "done" } else { "error" }, store::iso_now(), (!output.is_empty()).then_some(output.as_str()), error, run_id],
            )?;
            Ok(())
        })
        .await;
    }
    let id = flight.schedule["id"].as_i64().unwrap_or(0);
    let schedule = q(s, move |db| store::get(db, id)).await.flatten();
    match schedule {
        Some(schedule) if !unheard && turn_failed(&end) => {
            let why = end.error.clone().or(end.stop_title.clone()).unwrap_or_else(|| format!("the turn {}", end.outcome));
            let why = why.trim_end_matches('.').to_owned();
            if flight.worked || !end.final_text.trim().is_empty() {
                failed_partway(s, session, &schedule, &flight.chat, &why).await;
            } else {
                if schedule["recurring"].as_i64() == Some(1) {
                    let since = flight.schedule["pending_since"].as_str().map(str::to_owned).unwrap_or_else(store::iso_now);
                    q(s, move |db| {
                        db.execute("UPDATE schedules SET pending_since=COALESCE(pending_since,?), updated_at=datetime('now') WHERE id=?", rusqlite::params![since, id])?;
                        Ok(())
                    })
                    .await;
                }
                let current = q(s, move |db| store::get(db, id)).await.flatten().unwrap_or(schedule);
                failed(s, session, current, flight.chat.clone(), format!("Its turn failed: {why}."), true).await;
            }
        }
        other => {
            let mut deleted = false;
            if other.filter(|r| r["recurring"].as_i64() != Some(1)).is_some() {
                deleted = q(s, move |db| db.execute("DELETE FROM schedules WHERE id=?", [id])).await.unwrap_or(0) > 0;
            }
            // Counted only once the turn is over: a turn that fails before doing anything is retried.
            succeeded(s, session);
            // A one-shot that is gone frees a place in its chat (at most `MAX_PER_CHAT` schedules), which a task time
            // may be waiting for: that is a change the task-time pass must see, unlike a schedule merely finishing a run.
            if deleted {
                super::announce(s);
            } else {
                announce(s);
            }
        }
    }
    wake_after(s, session);
}

fn wake_after(s: &Server, session: &str) {
    wake(s, session);
}

// ---- what happens to a schedule that cannot go out now --------------------------------------------

fn succeeded(s: &Server, session: &str) {
    // Dropping the entry also forgets what the user was told about the account.
    if let Some(b) = s.schedules.dispatch().0.lock().unwrap().backoff.remove(session) {
        if let Some(t) = b.timer {
            t.abort();
        }
    }
}

async fn notify(s: &Server, chat: &Chat, schedules: &[Value], key: String, title: String, body: String, relevant: Option<Box<dyn Fn() -> bool + Send + Sync>>) {
    let payload = notifications::Payload {
        title,
        body,
        project: chat.project.clone(),
        session_id: chat.session_id.clone(),
        schedule_id: (schedules.len() == 1).then(|| schedules[0]["id"].as_i64().unwrap_or(0).to_string()),
        provider_id: (!chat.provider.is_empty()).then(|| chat.provider.clone()),
        ..Default::default()
    };
    let options = notifications::Options { own_key: Some(format!("session-schedule-{key}")), still_unseen: relevant, ..Default::default() };
    let server = s.clone();
    tokio::spawn(async move { notifications::broadcast(&server, "schedule", payload, options).await });
}

fn names(schedules: &[Value]) -> String {
    schedules.iter().map(|s| format!("\"{}\"", s["name"].as_str().unwrap_or(""))).collect::<Vec<_>>().join(", ")
}

/// Once per pending period: the schedule waits behind a card the user has to answer first.
async fn held_up(s: &Server, schedule: &Value, chat: &Chat) {
    let key = format!("{}@{}", schedule["id"], schedule["pending_since"].as_str().unwrap_or(""));
    if !s.schedules.dispatch().0.lock().unwrap().told.insert(key) {
        return;
    }
    let (project, session) = (chat.project.clone(), chat.session_id.clone());
    let server = s.clone();
    let title = q(s, { let session = session.clone(); move |db| {
        use rusqlite::OptionalExtension;
        Ok(db.query_row("SELECT title FROM session_titles WHERE session_id=?", [&session], |r| r.get::<_, String>(0)).optional()?)
    } }).await.flatten().unwrap_or_else(|| format!("Session {}", &chat.session_id[..8.min(chat.session_id.len())]));
    let relevant: Box<dyn Fn() -> bool + Send + Sync> = Box::new(move || server.chats.live(&project, &session).is_some_and(|l| l.card));
    notify(
        s,
        chat,
        std::slice::from_ref(schedule),
        format!("waiting:{}", schedule["id"]),
        "Schedule is waiting".into(),
        format!("Schedule {} is waiting: an approval is pending in {title}", schedule["name"].as_str().unwrap_or("")),
        Some(relevant),
    )
    .await;
}

fn describe_wait(d: Duration) -> String {
    let minutes = (d.as_secs_f64() / 60.0).round().max(1.0) as u64;
    if minutes == 1 { "1 minute".into() } else { format!("{minutes} minutes") }
}

/// A failure that may pass: the fire stays pending and the chat is tried again after a wait that grows
/// with each failure in a row; once the waits are spent the chat's pending schedules pause together.
async fn failed(s: &Server, session: &str, schedule: Value, chat: Chat, reason: String, tell_first: bool) {
    if crate::storage::busy_wait::is_busy_message(&reason) && wait_for_database(s, session, &schedule, &reason) {
        return;
    }
    if pause_notice::account_trouble(&reason) {
        return wait_for_account(s, session, &schedule, &chat, &reason).await;
    }
    let d = s.schedules.dispatch().clone();
    let (failures, delay) = {
        let mut g = d.0.lock().unwrap();
        // Still waiting: it goes again first when the chat's wait is over, or pauses with the others.
        g.waiting.entry(session.to_owned()).or_default().insert(schedule["id"].as_i64().unwrap_or(0));
        let b = g.backoff.entry(session.to_owned()).or_default();
        if let Some(t) = b.timer.take() {
            t.abort();
        }
        b.until_ms = None;
        b.failures += 1;
        match BACKOFF.get(b.failures - 1) {
            Some(delay) => {
                b.until_ms = Some(now_ms() + delay.as_millis() as i64);
                (b.failures, Some(*delay))
            }
            None => {
                let n = b.failures;
                g.backoff.remove(session);
                (n, None)
            }
        }
    };
    match delay {
        None => {
            let why = format!("{reason} Schedules in this chat failed {failures} times in a row.");
            let paused = take_all(s, session).await;
            for p in &paused {
                pause(s, p, &why).await;
            }
            if !paused.is_empty() {
                notify_paused(s, &paused, &chat, &why).await;
            }
        }
        Some(delay) => {
            plog!(Warn, "scheduler", "", "session={session} schedule {} ({}) failure {failures} in a row: {reason} Trying the chat again in {}", schedule["id"], schedule["name"].as_str().unwrap_or(""), describe_wait(delay));
            arm_retry(s, session, delay);
            if tell_first && failures == 1 {
                notify(
                    s,
                    &chat,
                    std::slice::from_ref(&schedule),
                    format!("retrying:{}", schedule["id"]),
                    format!("Schedule did not run: {}", schedule["name"].as_str().unwrap_or("")),
                    format!("{reason} PPM will send it again in {}.", describe_wait(delay)),
                    None,
                )
                .await;
            }
        }
    }
    announce(s);
}

/// Tries the chat again after `delay`: the wait is kept in its backoff entry, so nothing else pumps it meanwhile.
fn arm_retry(s: &Server, session: &str, delay: Duration) {
    let (server, key) = (s.clone(), session.to_owned());
    let timer = tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let key = q(&server, { let k = key.clone(); move |db| Ok(canonical(db, &k)) }).await.unwrap_or(key);
        if let Some(b) = server.schedules.dispatch().0.lock().unwrap().backoff.get_mut(&key) {
            b.timer = None;
            b.until_ms = None;
        }
        server.schedules.dispatch().send(&key);
    });
    if let Some(b) = s.schedules.dispatch().0.lock().unwrap().backoff.get_mut(session) {
        b.timer = Some(timer.abort_handle());
    }
}

/// The turn failed because of the account behind the chat (capped, signed out, rate limited): nothing is wrong with the
/// schedule, so the failure is not counted toward a pause. The fire stays pending, the chat is tried again after
/// `ACCOUNT_RETRY` (hourly once the wait passes `ACCOUNT_LONG_AFTER`), the user is told once that it waits on the
/// account, and the manager once more when the wait turns long. Never paused.
async fn wait_for_account(s: &Server, session: &str, schedule: &Value, chat: &Chat, reason: &str) {
    let now = now_ms();
    let (first, long_first, delay) = {
        let mut g = s.schedules.dispatch().0.lock().unwrap();
        g.waiting.entry(session.to_owned()).or_default().insert(schedule["id"].as_i64().unwrap_or(0));
        let b = g.backoff.entry(session.to_owned()).or_default();
        if let Some(t) = b.timer.take() {
            t.abort();
        }
        let since = *b.account_since.get_or_insert(now);
        let long = now - since >= ACCOUNT_LONG_AFTER.as_millis() as i64;
        let delay = if long { ACCOUNT_RETRY_LONG } else { ACCOUNT_RETRY };
        b.until_ms = Some(now + delay.as_millis() as i64);
        (!std::mem::replace(&mut b.account_told, true), long && !std::mem::replace(&mut b.account_long_told, true), delay)
    };
    plog!(Warn, "scheduler", "", "session={session} schedule {} ({}) waits on its account, not counted as a failure: {reason} Trying the chat again in {}", schedule["id"], schedule["name"].as_str().unwrap_or(""), describe_wait(delay));
    arm_retry(s, session, delay);
    if long_first {
        let (server, schedule, reason) = (s.clone(), schedule.clone(), reason.to_owned());
        tokio::spawn(async move { pause_notice::tell_long_wait(&pause_notice::LiveEnv(server), &schedule, &reason).await });
    }
    if first {
        notify(
            s,
            chat,
            std::slice::from_ref(schedule),
            format!("account:{}", schedule["id"]),
            format!("Schedule is waiting on its account: {}", schedule["name"].as_str().unwrap_or("")),
            format!("{reason} This is the account's problem, not the schedule's, so PPM keeps the schedule waiting and does not pause it. It tries again in {}.", describe_wait(delay)),
            None,
        )
        .await;
    }
    announce(s);
}

/// The schedule could not go in because PPM's database was busy (its turn never started): nothing ran, so it is not
/// a failure of the schedule. It is not counted, nobody is told, and the chat is tried again shortly; the fire stays
/// pending.
/// Answers false once `BUSY_TRIES` tries in a row met a busy database: the caller then counts it as a failure.
fn wait_for_database(s: &Server, session: &str, schedule: &Value, reason: &str) -> bool {
    {
        let mut g = s.schedules.dispatch().0.lock().unwrap();
        let b = g.backoff.entry(session.to_owned()).or_default();
        if b.busy >= BUSY_TRIES {
            b.busy = 0;
            return false;
        }
        b.busy += 1;
        let until = now_ms() + BUSY_RETRY.as_millis() as i64;
        // A longer wait already set after a real failure is kept: a busy database does not cut it short.
        let longer = b.timer.is_some() && b.until_ms.is_some_and(|at| at > until);
        if !longer {
            if let Some(t) = b.timer.take() {
                t.abort();
            }
            b.until_ms = Some(until);
        }
        g.waiting.entry(session.to_owned()).or_default().insert(schedule["id"].as_i64().unwrap_or(0));
        if longer {
            drop(g);
            announce(s);
            return true;
        }
    }
    plog!(Info, "scheduler", "", "session={session} schedule {} ({}) waits for the database ({reason}); trying the chat again in {} s", schedule["id"], schedule["name"].as_str().unwrap_or(""), BUSY_RETRY.as_secs());
    arm_retry(s, session, BUSY_RETRY);
    announce(s);
    true
}

/// Its turn failed after it had already done something visible: not sent again.
async fn failed_partway(s: &Server, session: &str, schedule: &Value, chat: &Chat, why: &str) {
    succeeded(s, session);
    let recurring = schedule["recurring"].as_i64() == Some(1);
    if !recurring {
        pause(s, schedule, &format!("The scheduled turn failed partway ({why}); resume it to try again.")).await;
    } else {
        plog!(Warn, "scheduler", "", "Schedule {} ({}) failed partway: {why}. Not sent again; it waits for its next fire", schedule["id"], schedule["name"].as_str().unwrap_or(""));
    }
    let after = if recurring { "It runs again at its next time." } else { "It is paused; turn it back on to run it again." };
    notify(
        s,
        chat,
        std::slice::from_ref(schedule),
        format!("failed:{}", schedule["id"]),
        format!("Schedule failed partway: {}", schedule["name"].as_str().unwrap_or("")),
        format!("Its turn failed after it had started working: {why}. PPM did not send it again, so nothing it did runs twice. {after}"),
        None,
    )
    .await;
    if !recurring {
        tell_pause(s, vec![schedule.clone()], chat, format!("The scheduled turn failed partway ({why})"));
    }
    announce(s);
}

/// The chat cannot be reached any more: every schedule waiting for it pauses, with one notice.
async fn pause_all(s: &Server, session: &str, reason: &str) {
    let paused = take_all(s, session).await;
    succeeded(s, session);
    for p in &paused {
        pause(s, p, reason).await;
    }
    if paused.is_empty() {
        return;
    }
    notify_paused(s, &paused, &Chat { session_id: session.to_owned(), project: String::new(), provider: String::new() }, reason).await;
    announce(s);
}

async fn notify_paused(s: &Server, paused: &[Value], chat: &Chat, reason: &str) {
    let one = paused.len() == 1;
    notify(
        s,
        chat,
        paused,
        if one { format!("paused:{}", paused[0]["id"]) } else { format!("paused-chat:{}", chat.session_id) },
        if one { format!("Schedule paused: {}", paused[0]["name"].as_str().unwrap_or("")) } else { format!("{} schedules paused", paused.len()) },
        if one {
            format!("{reason} Turn it back on once the chat can take it again.")
        } else {
            format!("{reason} Paused: {}. Turn them back on once the chat can take them again.", names(paused))
        },
        None,
    )
    .await;
    tell_pause(s, paused.to_vec(), chat, reason.to_owned());
}

/// Tells the chat the schedules belong to and the project's manager that PPM paused them, off the dispatcher's own
/// path: a manager's wake can take a while. A chat with no project (`pause_all`: it cannot be reached) gets no note.
fn tell_pause(s: &Server, paused: Vec<Value>, chat: &Chat, reason: String) {
    let (server, chat) = (s.clone(), chat.clone());
    tokio::spawn(async move {
        let owner = (!chat.project.is_empty()).then(|| pause_notice::Owner { session: &chat.session_id, project: &chat.project, provider: &chat.provider });
        pause_notice::tell(&pause_notice::LiveEnv(server), &paused, owner, &reason).await;
    });
}

/// Every schedule still waiting for the chat, removed from the list.
async fn take_all(s: &Server, session: &str) -> Vec<Value> {
    let ids: Vec<i64> = s.schedules.dispatch().0.lock().unwrap().waiting.remove(session).map(|w| w.into_iter().collect()).unwrap_or_default();
    q(s, move |db| {
        let mut out = Vec::new();
        for id in &ids {
            if let Some(r) = store::get(db, *id)?.filter(deliverable) {
                out.push(r);
            }
        }
        Ok(out)
    })
    .await
    .unwrap_or_default()
}

/// Stop the schedule firing until someone turns it back on; its pending fire is given up.
async fn pause(s: &Server, schedule: &Value, reason: &str) {
    let (id, reason) = (schedule["id"].as_i64().unwrap_or(0), reason.to_owned());
    plog!(Warn, "scheduler", "", "Schedule {id} ({}) paused: {reason}", schedule["name"].as_str().unwrap_or(""));
    q(s, move |db| {
        db.execute("UPDATE schedules SET paused_reason=?, updated_at=datetime('now') WHERE id=?", rusqlite::params![reason, id])?;
        db.execute("UPDATE schedules SET pending_since=NULL, updated_at=datetime('now') WHERE id=?", [id])?;
        Ok(())
    })
    .await;
}

/// Hands every fire still pending to the dispatcher: a pending fire outlives a restart.
pub async fn hand_over_pending(s: &Server) {
    let pending = q(s, |db| store::query(db, "SELECT * FROM schedules WHERE kind='session' AND enabled=1 AND paused_reason IS NULL AND pending_since IS NOT NULL ORDER BY pending_since, id", [])).await.unwrap_or_default();
    for p in pending {
        due(s, p["id"].as_i64().unwrap_or(0)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rename_moves_waiting_held_backoff_flights_and_watchers_to_new_id() {
        let d = Dispatcher::default();
        let dummy = tokio::spawn(async { tokio::time::sleep(Duration::from_secs(60)).await }).abort_handle();
        {
            let mut g = d.0.lock().unwrap();
            g.waiting.entry("orig-1".into()).or_default().insert(42);
            g.held.insert("orig-1".into());
            g.backoff.insert(
                "orig-1".into(),
                Backoff { failures: 2, until_ms: Some(9_999), timer: Some(dummy.clone()), busy: 0, ..Default::default() },
            );
            g.flights.insert(
                "orig-1".into(),
                Flight {
                    schedule: json!({"id": 42}),
                    chat: Chat { session_id: "orig-1".into(), project: "demo".into(), provider: "codex".into() },
                    client: "schedule-1".into(),
                    phase: Phase::Started,
                    run_id: Some(7),
                    opened: true,
                    turn_id: None,
                    worked: false,
                    early_end: None,
                    check: None,
                    idle_checks: 0,
                },
            );
            g.watchers.insert("orig-1".into());
        }

        d.rename("orig-1", "thread-1");
        assert_eq!(d.retry_at("orig-1"), None);
        assert_eq!(d.retry_at("thread-1"), Some(9_999));
        assert!(!d.held_sessions().contains("orig-1"));
        assert!(d.held_sessions().contains("thread-1"));
        {
            let g = d.0.lock().unwrap();
            assert!(!g.waiting.contains_key("orig-1"));
            assert!(g.waiting.get("thread-1").is_some_and(|ids| ids.contains(&42)));
            assert!(!g.flights.contains_key("orig-1"));
            assert_eq!(g.flights.get("thread-1").unwrap().chat.session_id, "thread-1");
            assert!(!g.watchers.contains("orig-1"));
            assert!(g.watchers.contains("thread-1"));
        }
        dummy.abort();
    }

    /// A turn named while `begin` writes the run (it read no turn; the turn found no run yet) is written onto the run
    /// once the run is put on the flight; a turn `begin` already wrote is left as it is.
    #[tokio::test]
    async fn a_turn_named_while_the_run_is_written_still_reaches_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let flight = |turn: Option<&str>| Flight {
            schedule: json!({"id": 1}),
            chat: Chat { session_id: "chat-1".into(), project: "demo".into(), provider: "claude".into() },
            client: "schedule-1".into(),
            phase: Phase::Started,
            run_id: None,
            opened: true,
            turn_id: turn.map(str::to_owned),
            worked: false,
            early_end: None,
            check: None,
            idle_checks: 0,
        };
        let turn_of = |run: i64| -> Option<String> {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            db.query_row("SELECT turn_id FROM schedule_runs WHERE id=?1", [run], |r| r.get(0)).unwrap()
        };
        let (late, first) = {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,target_session_id,enabled)
                 VALUES('Late turn','0 0 1 1 *','claude','/p','ping','session','chat-1',1)",
                [],
            )
            .unwrap();
            let id = db.last_insert_rowid();
            let late = store::insert_run(&db, id, Some("chat-1"), "running").unwrap();
            let first = store::insert_run(&db, id, Some("chat-1"), "running").unwrap();
            store::set_run_turn(&db, first, "t-5").unwrap();
            (late, first)
        };
        server.schedules.dispatch().0.lock().unwrap().flights.insert("chat-1".into(), flight(Some("t-4")));
        attach_run(&server, "chat-1", Some(late), false).await;
        assert_eq!(turn_of(late).as_deref(), Some("t-4"));
        assert_eq!(server.schedules.dispatch().0.lock().unwrap().flights.get("chat-1").unwrap().run_id, Some(late));
        server.schedules.dispatch().0.lock().unwrap().flights.insert("chat-1".into(), flight(Some("t-other")));
        attach_run(&server, "chat-1", Some(first), true).await;
        assert_eq!(turn_of(first).as_deref(), Some("t-5"));
    }

    #[tokio::test]
    async fn on_migrated_retargets_session_schedules_moves_dispatcher_state_and_canonicalizes_codex() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let proj = dir.path().to_string_lossy().into_owned();
        let orig = "00000000-0000-4000-8000-000000001111";
        let thread = "00000000-0000-4000-8000-000000002222";
        {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj]).unwrap();
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Codex chat','2026-12-02T00:00:00.000Z')",
                [orig],
            )
            .unwrap();
            db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES(?1,?2)", rusqlite::params![orig, thread])
                .unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,target_session_id,enabled)
                 VALUES('Follow rename','0 0 1 1 *','codex',?1,'ping','session',?2,1)",
                rusqlite::params![proj, orig],
            )
            .unwrap();
        }

        server.schedules.dispatch().0.lock().unwrap().held.insert(orig.into());
        let mut rx = server.events.subscribe();
        on_migrated(&server, orig, thread).await;

        assert!(!server.schedules.dispatch().held_sessions().contains(orig));
        assert!(server.schedules.dispatch().held_sessions().contains(thread));
        let ev: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(ev["type"], "schedules:changed");

        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        let target: String = db
            .query_row("SELECT target_session_id FROM schedules WHERE name='Follow rename'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(target, thread);
        assert_eq!(canonical(&db, orig), thread);
        assert_eq!(canonical(&db, thread), thread);
        assert_eq!(session::resolve_target(&db, orig).unwrap().session_id, thread);
        assert_eq!(session::resolve_target(&db, thread).unwrap().session_id, thread);
    }

    #[tokio::test]
    async fn a_delivery_that_met_a_busy_database_is_not_a_failure_and_tells_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let target = "00000000-0000-4000-8000-000000003333";
        let schedule = json!({"id": 5, "name": "watch", "kind": "session", "recurring": 1});
        let chat = Chat { session_id: target.into(), project: "demo".into(), provider: "claude".into() };
        failed(&server, target, schedule.clone(), chat.clone(), "Its turn failed: database is locked.".into(), true).await;
        {
            let g = server.schedules.dispatch().0.lock().unwrap();
            assert!(g.waiting.get(target).is_some_and(|w| w.contains(&5)), "the fire still waits for the chat");
            let b = g.backoff.get(target).expect("the chat is tried again after a pause");
            assert_eq!(b.failures, 0, "a busy database is not counted as a failure");
            assert!(b.timer.is_some() && b.until_ms.is_some());
        }
        // A database that stays busy for every try is a failure in the end.
        for _ in 1..BUSY_TRIES {
            failed(&server, target, schedule.clone(), chat.clone(), "Its turn failed: database is locked.".into(), false).await;
        }
        assert_eq!(server.schedules.dispatch().0.lock().unwrap().backoff.get(target).map(|b| (b.failures, b.busy)), Some((0, BUSY_TRIES)));
        failed(&server, target, schedule.clone(), chat.clone(), "Its turn failed: database is locked.".into(), false).await;
        assert_eq!(server.schedules.dispatch().0.lock().unwrap().backoff.get(target).map(|b| (b.failures, b.busy)), Some((1, 0)));
        // Any other reason counts at once.
        failed(&server, target, schedule.clone(), chat.clone(), "Its turn failed: the provider crashed.".into(), false).await;
        let longer = server.schedules.dispatch().0.lock().unwrap().backoff.get(target).and_then(|b| b.until_ms);
        // A busy database then does not cut the longer wait short.
        failed(&server, target, schedule, chat, "Its turn failed: database is locked.".into(), false).await;
        let mut g = server.schedules.dispatch().0.lock().unwrap();
        let b = g.backoff.get_mut(target).unwrap();
        assert_eq!(b.failures, 2);
        assert_eq!(b.until_ms, longer, "the longer wait is kept");
        if let Some(t) = b.timer.take() {
            t.abort();
        }
    }
}

#[cfg(test)]
#[path = "dispatch_pause_tests.rs"]
mod pause_tests;

#[cfg(test)]
#[path = "dispatch_one_shot_tests.rs"]
mod one_shot_tests;
