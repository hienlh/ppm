//! The scheduler (`scheduler-core.ts`): one timer armed for the earliest due schedule, a minute at
//! most; a tick moves each due schedule on to its next fire and starts a prompt run for it. A run's
//! row, its session and its outcome are `run.rs`'s. After a restart nothing missed is caught up: every
//! enabled schedule's next fire is read again from now.
use super::{cron, run, store};
use crate::{api, Server};
use rusqlite::types::Value as Sql;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

const MAX_SLEEP_MS: i64 = 60_000;
const MIN_SLEEP_MS: i64 = 20;
/// How long the scheduler's own writes (a fire recorded, a next fire moved on) keep trying while the database is busy.
const WRITE_BUDGET: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
pub struct State(Arc<Inner>);
#[derive(Default)]
struct Inner {
    /// Runs in flight per schedule: a run-now can overlap a tick's run, and the first to finish must
    /// not clear the other's mark.
    active: Mutex<HashMap<i64, usize>>,
    wake: Notify,
    /// Script schedules' live processes (pid), always-on statuses, blocked schedules (the previous
    /// child's pid) and each schedule's log ring.
    scripts: Mutex<HashMap<i64, super::script::process::ScriptProcess>>,
    always: super::script::always_on::Supervisor,
    dispatch: super::dispatch::Dispatcher,
    /// Set once the previous server's children are settled: no script starts before.
    ready: (AtomicBool, Notify),
    blocked: Mutex<HashMap<i64, u32>>,
    rings: Mutex<HashMap<i64, super::script::log::SharedRing>>,
}

/// What is running now, read once for a response.
#[derive(Default)]
pub struct Live {
    pub prompt: HashSet<i64>,
    pub scripts: HashMap<i64, u32>,
    pub always_on: HashMap<i64, Value>,
    pub blocked: HashMap<i64, u32>,
    /// Chats whose pending session schedules wait after a Stop.
    pub held: HashSet<String>,
    /// The live state of every open chat, for the routes that answer a chat's mode as the chat socket does
    /// (`chatTargetMode`); `None` where the stored-or-default answer stands in.
    pub chats: Option<HashMap<String, ChatTargetState>>,
}

/// What the chat socket knows of a chat's mode right now (`ChatDeliveryState`).
#[derive(Clone, Debug, Default)]
pub struct ChatTargetState {
    pub provider: String,
    /// A turn is running: a message joins it.
    pub running: bool,
    /// The mode the running turn started in.
    pub live_mode: Option<String>,
    /// The mode the chat's latest message asked for.
    pub entry_mode: Option<String>,
}

impl State {
    pub fn live(&self) -> Live {
        Live {
            prompt: self.0.active.lock().unwrap().keys().copied().collect(),
            scripts: self.0.scripts.lock().unwrap().iter().map(|(id, p)| (*id, p.pid)).collect(),
            always_on: self.0.always.statuses(),
            blocked: self.0.blocked.lock().unwrap().clone(),
            held: self.0.dispatch.held_sessions(),
            chats: None,
        }
    }
    /// The schedule's log ring, made on first use (`logRing`).
    pub fn ring(&self, id: i64) -> super::script::log::SharedRing {
        self.0.rings.lock().unwrap().entry(id).or_default().clone()
    }
    pub fn script(&self, id: i64) -> Option<super::script::process::ScriptProcess> {
        self.0.scripts.lock().unwrap().get(&id).cloned()
    }
    pub fn set_script(&self, id: i64, child: super::script::process::ScriptProcess) {
        self.0.scripts.lock().unwrap().insert(id, child);
    }
    /// Forgets the child, unless a newer one has taken its place.
    pub fn clear_script(&self, id: i64, pid: u32) {
        let mut scripts = self.0.scripts.lock().unwrap();
        if scripts.get(&id).is_some_and(|p| p.pid == pid) {
            scripts.remove(&id);
        }
    }
    pub fn is_blocked(&self, id: i64) -> bool {
        self.0.blocked.lock().unwrap().contains_key(&id)
    }
    pub fn blocked_by(&self, id: i64) -> Option<u32> {
        self.0.blocked.lock().unwrap().get(&id).copied()
    }
    pub fn block(&self, id: i64, pid: u32) {
        self.0.blocked.lock().unwrap().insert(id, pid);
    }
    pub fn unblock(&self, id: i64) {
        self.0.blocked.lock().unwrap().remove(&id);
    }
    pub fn dispatch(&self) -> &super::dispatch::Dispatcher {
        &self.0.dispatch
    }
    pub fn always(&self) -> &super::script::always_on::Supervisor {
        &self.0.always
    }
    fn set_ready(&self) {
        self.0.ready.0.store(true, Ordering::SeqCst);
        self.0.ready.1.notify_waiters();
    }
    /// Waits until the previous server's children are settled.
    pub async fn wait_ready(&self) {
        loop {
            let notified = self.0.ready.1.notified();
            if self.0.ready.0.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }
    pub fn drop_ring(&self, id: i64) {
        self.0.rings.lock().unwrap().remove(&id);
    }
    /// Look again at the schedules as saved, after anything that may have changed them.
    pub fn rearm(&self) {
        self.0.wake.notify_one();
    }
    #[cfg(test)]
    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.0.wake.notified()
    }
    fn running(&self, id: i64) -> bool {
        self.0.active.lock().unwrap().get(&id).is_some_and(|n| *n > 0) || self.0.always.is_running(id)
    }
    fn begin(&self, id: i64) {
        *self.0.active.lock().unwrap().entry(id).or_default() += 1;
    }
    fn end(&self, id: i64) {
        let mut active = self.0.active.lock().unwrap();
        if let Some(n) = active.get_mut(&id) {
            *n -= 1;
            if *n == 0 {
                active.remove(&id);
            }
        }
    }
}

/// Every use here is a schedule coming due or finishing a run.
fn announce(s: &Server) {
    super::announce_run(s);
}

/// Boot hygiene and the timer. Runs for the life of the server.
pub async fn serve(s: Server) {
    if let Err(e) = start(&s).await {
        plog!(Error, "scheduler", "", "Scheduler start failed: {}", e.1);
    }
    super::task_reminder::sweep(&s).await;
    super::task_milestones::run(&s).await;
    tokio::spawn(super::task_milestones::follow_task_writes(s.clone()));
    let wakes = s.schedules.dispatch().start();
    tokio::spawn(super::dispatch::run(s.clone(), wakes));
    if let Some(ports) = crate::assistant::telegram::ports::get() {
        let mut rx = ports.lifecycle.subscribe();
        let migrated_s = s.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(crate::assistant::telegram::ports::Lifecycle::Migrated {
                        old_session_id,
                        new_session_id,
                    }) => {
                        super::dispatch::on_migrated(&migrated_s, &old_session_id, &new_session_id)
                            .await;
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }
    let settle = s.clone();
    tokio::spawn(async move {
        super::script::always_on::prepare(&settle).await;
        settle.schedules.set_ready();
        super::script::always_on::sync(&settle).await;
        super::dispatch::hand_over_pending(&settle).await;
    });
    loop {
        let delay = next_delay(&s).await;
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(delay as u64)) => tick(&s).await,
            _ = s.schedules.0.wake.notified() => resync(&s),
        }
    }
}

/// Stops every always-on script schedule when PPM shuts down (`scheduler-core.ts::stop`).
pub async fn stop(s: &Server) {
    super::script::always_on::stop_all(s, "PPM stopped").await;
}

/// At start, before the timer is armed: a session schedule's fire missed while PPM was off becomes
/// one pending fire, and its next fire is counted from now. A paused schedule is not touched.
fn catch_up(db: &rusqlite::Connection, schedule: &Value) {
    if !schedule["paused_reason"].is_null() {
        return;
    }
    let id = schedule["id"].as_i64().unwrap_or(0);
    let now = chrono::Utc::now();
    let result = (|| -> rusqlite::Result<()> {
        let due = schedule["next_fire_at"].as_str().is_some_and(|n| chrono::DateTime::parse_from_rfc3339(n).is_ok_and(|d| d.with_timezone(&chrono::Utc) <= now));
        if due {
            let following = following_fire(schedule, now);
            db.execute("UPDATE schedules SET pending_since=COALESCE(pending_since,?), next_fire_at=?, updated_at=datetime('now') WHERE id=?", rusqlite::params![schedule["next_fire_at"].as_str(), following, id])?;
            plog!(Info, "scheduler", "", "Schedule {id} ({}) came due while PPM was off; it is delivered once", schedule["name"].as_str().unwrap_or(""));
        } else if schedule["recurring"].as_i64() == Some(1) {
            let next = cron::next_fire_at(schedule["cron_expr"].as_str().unwrap_or(""), schedule["timezone"].as_str(), now).unwrap_or(None);
            store::update(db, id, &[("next_fire_at", next.map_or(Sql::Null, Sql::Text))])?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        plog!(Warn, "scheduler", "", "failed to reschedule schedule {id}: {e}");
    }
}

/// The fire after the one that just came due; a one-shot has none.
fn following_fire(schedule: &Value, from: chrono::DateTime<chrono::Utc>) -> Option<String> {
    if schedule["recurring"].as_i64() != Some(1) {
        return None;
    }
    match cron::next_fire_at(schedule["cron_expr"].as_str().unwrap_or(""), schedule["timezone"].as_str(), from) {
        Ok(n) => n,
        Err(e) => {
            plog!(Warn, "scheduler", "", "invalid cron for schedule {} ({}): {e}", schedule["id"], schedule["name"].as_str().unwrap_or(""));
            None
        }
    }
}

/// A due fire from the timer: pending at its scheduled time, next fire from now, dispatcher told.
async fn mark_due(s: &Server, schedule: &Value) {
    let id = schedule["id"].as_i64().unwrap_or(0);
    let now = chrono::Utc::now();
    let since = schedule["next_fire_at"].as_str().map(str::to_owned).unwrap_or_else(|| cron::to_iso(now));
    let following = following_fire(schedule, now);
    let recorded = api::db_retry(s.clone(), WRITE_BUDGET, move |db| {
        db.execute("UPDATE schedules SET pending_since=COALESCE(pending_since,?), next_fire_at=?, updated_at=datetime('now') WHERE id=?", rusqlite::params![since, following, id])?;
        Ok(())
    })
    .await;
    if let Err(e) = recorded {
        return plog!(Warn, "scheduler", "", "failed to record the fire of schedule {id}: {}", e.1);
    }
    plog!(Info, "scheduler", "", "Schedule {id} ({}) came due for session {}", schedule["name"].as_str().unwrap_or(""), schedule["target_session_id"].as_str().unwrap_or(""));
    announce(s);
    // Delivered on its own task: a chat slow to take it must not hold back the other schedules due in this tick.
    let server = s.clone();
    tokio::spawn(async move { super::dispatch::due(&server, id).await });
}

/// A change was made to the schedules: processes are made to match them once the boot settling is over.
fn resync(s: &Server) {
    let s = s.clone();
    tokio::spawn(async move {
        s.schedules.wait_ready().await;
        super::script::always_on::sync(&s).await;
    });
}

async fn start(s: &Server) -> Result<(), api::Failure> {
    api::db(s.clone(), |db| {
        // A run still "running" two hours on belongs to a server that is gone; runs older than 30 days go. Each is
        // asked first: an UPDATE or DELETE takes the write lock for its whole scan even when it changes nothing.
        use crate::storage::write_guard::any_row;
        let orphaned = "WHERE status='running' AND started_at < datetime('now','-2 hours') AND schedule_id NOT IN (SELECT id FROM schedules WHERE kind='script')";
        if any_row(db, &format!("SELECT 1 FROM schedule_runs {orphaned}"))? {
            db.execute(&format!("UPDATE schedule_runs SET status='error', error='orphaned: server restart', ended_at=datetime('now') {orphaned}"), [])?;
        }
        // Found by a read (no index starts with `started_at`, so this scans the table), then deleted by id a few
        // hundred at a time: each DELETE holds the write lock only as long as its own short batch.
        let old: Vec<i64> = db
            .prepare("SELECT id FROM schedule_runs WHERE started_at < datetime('now','-30 days')")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for batch in old.chunks(500) {
            let ids = batch.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
            db.execute(&format!("DELETE FROM schedule_runs WHERE id IN ({ids})"), [])?;
        }
        for row in store::query(db, "SELECT * FROM schedules WHERE enabled=1 ORDER BY id", [])? {
            if row["kind"] == "session" {
                catch_up(db, &row);
                continue;
            }
            if row["mode"] != "tick" {
                continue;
            }
            let id = row["id"].as_i64().unwrap_or(0);
            match cron::next_fire_at(row["cron_expr"].as_str().unwrap_or(""), row["timezone"].as_str(), chrono::Utc::now()) {
                Ok(next) => store::update(db, id, &[("next_fire_at", next.map_or(Sql::Null, Sql::Text))])?,
                Err(e) => plog!(Warn, "scheduler", "", "invalid cron for schedule {id} ({}): {e}", row["name"].as_str().unwrap_or("")),
            }
        }
        Ok(())
    })
    .await
}

/// How long the timer sleeps: until the earliest due schedule (its offset included, `cron::due_at`), within the
/// bounds above.
async fn next_delay(s: &Server) -> i64 {
    let earliest = api::db(s.clone(), |db| {
        let rows = store::query(
            db,
            "SELECT id,kind,recurring,cron_expr,next_fire_at FROM schedules WHERE enabled=1 AND paused_reason IS NULL AND next_fire_at IS NOT NULL",
            [],
        )?;
        Ok(rows.iter().filter_map(cron::due_at).min())
    })
    .await;
    match earliest {
        Ok(Some(at)) => (at.timestamp_millis() - chrono::Utc::now().timestamp_millis()).clamp(MIN_SLEEP_MS, MAX_SLEEP_MS),
        Ok(None) => MAX_SLEEP_MS,
        Err(e) => {
            plog!(Warn, "scheduler", "", "could not read when the next schedule is due: {}", e.1);
            MAX_SLEEP_MS
        }
    }
}

/// One pass: move each due schedule on to its next fire, then start it or note that it was skipped.
async fn tick(s: &Server) {
    let due = api::db(s.clone(), |db| {
        let now = chrono::Utc::now();
        let rows = store::query(
            db,
            "SELECT * FROM schedules WHERE enabled=1 AND paused_reason IS NULL AND next_fire_at IS NOT NULL AND next_fire_at <= ? ORDER BY id",
            [store::iso_now()],
        )?;
        // Its cron time has passed; it fires once its offset has passed too.
        Ok(rows.into_iter().filter(|r| cron::due_at(r).is_some_and(|at| at <= now)).collect::<Vec<_>>())
    })
    .await;
    let due = match due {
        Ok(d) => d,
        Err(e) => return plog!(Warn, "scheduler", "", "tick query failed: {}", e.1),
    };
    for schedule in due {
        // Delivered into its chat once that chat is idle, never run here.
        if schedule["kind"] == "session" {
            mark_due(s, &schedule).await;
            continue;
        }
        advance(s, &schedule).await;
        if schedule["mode"] != "tick" {
            continue;
        }
        let id = schedule["id"].as_i64().unwrap_or(0);
        if s.schedules.running(id) {
            // A script ticking every few seconds would bury its history under these rows.
            if schedule["kind"] == "script" {
                continue;
            }
            plog!(Info, "scheduler", "", "skipped {id} ({}): previous run still active", schedule["name"].as_str().unwrap_or(""));
            let _ = api::db(s.clone(), move |db| {
                let run = store::insert_run(db, id, None, "skipped")?;
                db.execute("UPDATE schedule_runs SET ended_at=? WHERE id=?", rusqlite::params![store::iso_now(), run])?;
                Ok(())
            })
            .await;
            continue;
        }
        fire(s, schedule, "tick").await;
    }
}

/// Move a due schedule on before it runs, so it is not due again at every wake-up while it runs.
/// A cron that no longer parses gets no next fire.
async fn advance(s: &Server, schedule: &Value) {
    let id = schedule["id"].as_i64().unwrap_or(0);
    let next = if schedule["mode"] != "tick" { None } else { match cron::next_fire_at(schedule["cron_expr"].as_str().unwrap_or(""), schedule["timezone"].as_str(), chrono::Utc::now()) {
        Ok(n) => n,
        Err(e) => {
            plog!(Warn, "scheduler", "", "invalid cron for schedule {id}: {e}");
            None
        }
    } };
    if let Err(e) = api::db_retry(s.clone(), WRITE_BUDGET, move |db| Ok(store::update(db, id, &[("next_fire_at", next.clone().map_or(Sql::Null, Sql::Text))])?)).await {
        plog!(Warn, "scheduler", "", "failed to advance schedule {id}: {}", e.1);
    }
}

/// Start one run, fire-and-forget; answers its run id.
async fn fire(s: &Server, schedule: Value, trigger: &str) -> Option<i64> {
    let id = schedule["id"].as_i64().unwrap_or(0);
    if schedule["kind"] == "script" {
        s.schedules.begin(id);
        announce(s);
        plog!(Debug, "scheduler", "", "Schedule {id} ({}) fired ({trigger})", schedule["name"].as_str().unwrap_or(""));
        let server = s.clone();
        tokio::spawn(async move {
            server.schedules.wait_ready().await;
            super::script::tick::run(&server, &schedule).await;
            after_run(&server, id).await;
        });
        return None;
    }
    let session = schedule["session_id"].as_str().map(str::to_owned);
    let run_id = match api::db_retry(s.clone(), WRITE_BUDGET, move |db| Ok(store::insert_run(db, id, session.as_deref(), "running")?)).await {
        Ok(r) => r,
        Err(e) => {
            plog!(Warn, "scheduler", "", "Schedule {id} could not start a run: {}", e.1);
            return None;
        }
    };
    s.schedules.begin(id);
    announce(s);
    plog!(Info, "scheduler", "", "Schedule {id} ({}) fired: run {run_id} ({trigger})", schedule["name"].as_str().unwrap_or(""));
    let server = s.clone();
    tokio::spawn(async move {
        run::execute(&server, &schedule, run_id).await;
        after_run(&server, id).await;
    });
    Some(run_id)
}

/// Every run moves `last_run_at` on, and the next fire after it unless the schedule is off.
async fn after_run(s: &Server, id: i64) {
    s.schedules.end(id);
    let result = api::db_retry(s.clone(), WRITE_BUDGET, move |db| {
        // Read again: the cron may have been edited while this ran, or the schedule deleted.
        let Some(current) = store::get(db, id)? else { return Ok(()) };
        let mut fields: Vec<(&str, Sql)> = vec![("last_run_at", Sql::Text(store::iso_now()))];
        if current["mode"] == "tick" && current["enabled"].as_i64() == Some(1) {
            let next = cron::next_fire_at(current["cron_expr"].as_str().unwrap_or(""), current["timezone"].as_str(), chrono::Utc::now()).unwrap_or(None);
            fields.push(("next_fire_at", next.map_or(Sql::Null, Sql::Text)));
        }
        Ok(store::update(db, id, &fields)?)
    })
    .await;
    if let Err(e) = result {
        plog!(Warn, "scheduler", "", "failed to advance schedule {id}: {}", e.1);
    }
    s.schedules.rearm();
    announce(s);
}

/// Manual trigger: a prompt runs even over its previous run, by explicit user action.
pub enum Failure {
    Plain(String),
    /// A script tick never runs over its previous one: 409.
    Busy(String),
}

pub async fn run_now(s: &Server, id: i64) -> Result<Value, Failure> {
    let schedule = api::db(s.clone(), move |db| Ok(store::get(db, id)?)).await.map_err(|e| Failure::Plain(e.1))?.ok_or_else(|| Failure::Plain(format!("Schedule {id} not found")))?;
    if schedule["kind"] == "session" {
        // A fire asked for by hand: pending now, the cron's own next fire left as it is.
        if let Some(reason) = schedule["paused_reason"].as_str() {
            return Err(Failure::Plain(format!("This schedule is paused: {reason}")));
        }
        let session = schedule["target_session_id"].as_str().unwrap_or("").to_owned();
        if let Some(at) = s.schedules.dispatch().retry_at(&session) {
            let when = chrono::DateTime::from_timestamp_millis(at).unwrap_or_default().with_timezone(&chrono::Local).format("%H:%M:%S");
            return Err(Failure::Busy(format!("Waiting to retry after a failed send into its chat; next attempt at {when}.")));
        }
        let now = cron::to_iso(chrono::Utc::now());
        api::db(s.clone(), move |db| {
            db.execute("UPDATE schedules SET pending_since=COALESCE(pending_since,?), updated_at=datetime('now') WHERE id=?", rusqlite::params![now, id])?;
            Ok(())
        })
        .await
        .map_err(|e| Failure::Plain(e.1))?;
        plog!(Info, "scheduler", "", "Schedule {id} ({}) queued by hand for session {session}", schedule["name"].as_str().unwrap_or(""));
        let server = s.clone();
        tokio::spawn(async move { super::dispatch::due(&server, id).await });
        return Ok(json!({"runId":Value::Null,"wasRunning":false}));
    }
    let was_running = s.schedules.running(id);
    if schedule["kind"] == "script" && schedule["mode"] == "always-on" {
        if schedule["enabled"].as_i64() != Some(1) {
            return Err(Failure::Plain("Turn the schedule on to start it".into()));
        }
        let server = s.clone();
        tokio::spawn(async move {
            server.schedules.wait_ready().await;
            if let Err(e) = super::script::always_on::restart(&server, id).await {
                plog!(Warn, "scheduler", "", "Schedule {id} could not be restarted: {e}");
            }
        });
        return Ok(json!({"runId":Value::Null,"wasRunning":was_running}));
    }
    if was_running && schedule["kind"] == "script" {
        return Err(Failure::Busy("This schedule is running now".into()));
    }
    let run_id = fire(s, schedule, if was_running { "manual, previous run still active" } else { "manual" }).await;
    Ok(json!({"runId":run_id,"wasRunning":was_running}))
}

#[cfg(test)]
#[path = "database_busy_tests.rs"]
mod database_busy_tests;
