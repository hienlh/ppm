//! Keeps the process of every enabled always-on script schedule running, the way systemd's
//! `Restart=always` kept the bots running (`always-on-supervisor.ts`): a process that exits for any
//! reason other than PPM stopping it — a crash, a script that returned, one that stopped answering its
//! heartbeat — starts again after 5, 10, 20, 40, 80, 160, then every 300 s, back to 5 s once a process
//! has lived 10 minutes. Turning a schedule off, deleting it, editing it or restarting it stops the
//! process and waits for it to be gone before anything starts again: never two at once. Each
//! process's life is one run row, from start to exit, holding its log.
use super::{guard, launch::{launch, Launched}, process::ScriptExit};
use crate::{api, schedules::{cron, store}, Server};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, task::AbortHandle};

const BACKOFF_MS: [i64; 7] = [5_000, 10_000, 20_000, 40_000, 80_000, 160_000, 300_000];
/// A process that lived this long was not crash-looping: the next restart waits 5 s again.
const STABLE_MS: i64 = 10 * 60_000;
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(60);
const STOP_GRACE: Duration = Duration::from_secs(5);

struct Entry {
    state: &'static str,
    run: Option<Arc<Launched>>,
    /// Of the schedule the process was started from (or failed to start from).
    fingerprint: String,
    started_ms: i64,
    run_id: Option<i64>,
    crashes: usize,
    cancel: Option<AbortHandle>,
    restart_at: Option<i64>,
    last_error: Option<String>,
    /// What follows the exit of a process PPM is stopping.
    then_restart: bool,
    stopped: Option<watch::Sender<bool>>,
    /// A start is under way (its launch awaits the database): no second one begins.
    launching: bool,
}

impl Entry {
    fn new() -> Self {
        Entry { state: "failed", run: None, fingerprint: String::new(), started_ms: 0, run_id: None, crashes: 0, cancel: None, restart_at: None, last_error: None, then_restart: false, stopped: None, launching: false }
    }
    fn status(&self) -> Value {
        let iso = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).map(cron::to_iso);
        json!({
            "state": self.state,
            "pid": self.run.as_ref().map(|r| r.child.pid),
            "since": self.run.as_ref().and_then(|_| iso(self.started_ms)),
            "restartAt": self.restart_at.and_then(iso),
            "restarts": self.crashes,
            "lastError": self.last_error,
        })
    }
}

#[derive(Default)]
pub struct Supervisor {
    entries: Mutex<HashMap<i64, Entry>>,
    shut_down: AtomicBool,
}

impl Supervisor {
    pub fn is_running(&self, id: i64) -> bool {
        self.entries.lock().unwrap().get(&id).is_some_and(|e| e.state == "running")
    }
    pub fn statuses(&self) -> HashMap<i64, Value> {
        self.entries.lock().unwrap().iter().map(|(id, e)| (*id, e.status())).collect()
    }
    #[cfg(test)]
    pub(crate) fn is_shut_down(&self) -> bool {
        self.shut_down.load(Ordering::SeqCst)
    }
}

pub fn is_always_on(row: &Value) -> bool {
    row["kind"] == "script" && row["mode"] == "always-on"
}

/// What a running process was started from; a change means it runs out of date. The name is not part of it.
fn fingerprint(row: &Value) -> String {
    ["script", "inputs_json", "input_values_json", "secrets_enc", "project_path", "provider_id", "permission_mode"]
        .iter()
        .map(|k| row[*k].as_str().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\0")
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

async fn wait(mut rx: watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

/// Once, before any script schedule starts: what the previous server left behind is settled.
pub async fn prepare(s: &Server) {
    // A process that was running when the server went away has ended with it — not failed.
    let _ = api::db(s.clone(), |db| {
        // Asked first: the UPDATE would take the write lock for its whole scan even with nothing to settle.
        let running = "SELECT 1 FROM schedule_runs WHERE status='running' AND schedule_id IN (SELECT id FROM schedules WHERE kind='script')";
        if crate::storage::write_guard::any_row(db, running)? {
            db.execute(
                "UPDATE schedule_runs SET status='done', ended_at=? WHERE status='running' AND schedule_id IN (SELECT id FROM schedules WHERE kind='script')",
                [store::iso_now()],
            )?;
        }
        super::chat::cleanup_turns(db)?;
        Ok(())
    })
    .await;
    guard::reconcile_leftovers(s).await;
}

/// Start, stop or restart processes so that they match the schedules as saved now.
pub async fn sync(s: &Server) {
    let sup = &s.schedules.always().entries;
    if s.schedules.always().shut_down.load(Ordering::SeqCst) {
        return;
    }
    let wanted = match api::db(s.clone(), |db| Ok(store::query(db, "SELECT * FROM schedules WHERE enabled=1 AND kind='script' AND mode='always-on' ORDER BY id", [])?)).await {
        Ok(w) => w,
        Err(e) => return plog!(Warn, "scheduler", "", "could not read the always-on schedules: {}", e.1),
    };
    let (mut stops, mut starts) = (Vec::new(), Vec::new());
    {
        let mut entries = sup.lock().unwrap();
        for (id, entry) in entries.iter_mut() {
            match wanted.iter().find(|w| w["id"].as_i64() == Some(*id)) {
                None => stops.push((*id, "it was turned off", false)),
                Some(_) if entry.state == "stopping" => entry.then_restart = true,
                Some(w) if fingerprint(w) != entry.fingerprint => {
                    if entry.state == "running" {
                        stops.push((*id, "it was edited", true));
                    } else {
                        starts.push(*id);
                    }
                }
                Some(_) => {}
            }
        }
        for w in &wanted {
            let id = w["id"].as_i64().unwrap_or(0);
            if !entries.contains_key(&id) {
                starts.push(id);
            }
        }
    }
    for (id, reason, restart) in stops {
        stop_entry(s, id, reason, restart);
    }
    for id in starts {
        begin_start(s, id);
    }
}

/// Stop the process and start it again at once, with the backoff back at its start.
pub async fn restart(s: &Server, id: i64) -> Result<(), String> {
    let schedule = api::db(s.clone(), move |db| Ok(store::get(db, id)?)).await.map_err(|e| e.1)?;
    let Some(schedule) = schedule.filter(is_always_on) else { return Err(format!("Schedule {id} is not an always-on script")) };
    if schedule["enabled"].as_i64() != Some(1) {
        return Err("Turn the schedule on to start it".into());
    }
    guard::retry_blocked(s, id).await;
    let has_run = {
        let mut entries = s.schedules.always().entries.lock().unwrap();
        entries.get_mut(&id).map(|e| {
            e.crashes = 0;
            e.run.is_some()
        })
    };
    if has_run == Some(true) {
        if let Some(rx) = stop_entry(s, id, "it was restarted", true) {
            wait(rx).await;
        }
        return Ok(());
    }
    begin_start(s, id);
    Ok(())
}

/// Stop the process and wait until it is gone, for a schedule about to be deleted.
pub async fn stop(s: &Server, id: i64) {
    if let Some(rx) = stop_entry(s, id, "it was deleted", false) {
        wait(rx).await;
    }
}

/// PPM is going away and cannot wait: every process is told to stop, and each one's run row is
/// closed with the log it has so far.
pub async fn stop_all(s: &Server, reason: &str) {
    let sup = s.schedules.always();
    sup.shut_down.store(true, Ordering::SeqCst);
    let mut closing = Vec::new();
    {
        let mut entries = sup.entries.lock().unwrap();
        for entry in entries.values_mut() {
            if let Some(h) = entry.cancel.take() {
                h.abort();
            }
            let Some(run) = entry.run.clone() else { continue };
            entry.state = "stopping";
            entry.then_restart = false;
            closing.push((run, entry.run_id.take()));
        }
    }
    let mut stops = Vec::with_capacity(closing.len());
    for (run, run_id) in closing {
        close_life_run(s, run_id, &run, None).await;
        let reason = reason.to_owned();
        stops.push(async move {
            let _ = tokio::time::timeout(
                STOP_GRACE + Duration::from_secs(1),
                run.child.stop(&reason, STOP_GRACE),
            )
            .await;
        });
    }
    futures_util::future::join_all(stops).await;
}

/// Starts nothing by itself: marks the entry as launching and does the work in a task.
fn begin_start(s: &Server, id: i64) {
    {
        let mut entries = s.schedules.always().entries.lock().unwrap();
        let entry = entries.entry(id).or_insert_with(Entry::new);
        if entry.launching {
            return;
        }
        entry.launching = true;
        if let Some(h) = entry.cancel.take() {
            h.abort();
        }
        entry.restart_at = None;
    }
    let s = s.clone();
    tokio::spawn(async move { start_now(&s, id).await });
}

fn forget(s: &Server, id: i64) {
    s.schedules.always().entries.lock().unwrap().remove(&id);
    changed(s);
}

/// Open Schedules windows read the list again: it shows each process's state (running, restarting, failed), which
/// nothing else announces, and they no longer poll for it.
fn changed(s: &Server) {
    crate::schedules::announce_run(s);
}

async fn start_now(s: &Server, id: i64) {
    let schedule = api::db(s.clone(), move |db| Ok(store::get(db, id)?)).await.ok().flatten();
    let Some(schedule) = schedule.filter(|r| is_always_on(r) && r["enabled"].as_i64() == Some(1)) else { return forget(s, id) };
    if s.schedules.always().shut_down.load(Ordering::SeqCst) {
        return forget(s, id);
    }
    let name = schedule["name"].as_str().unwrap_or("").to_owned();
    if let Some(e) = s.schedules.always().entries.lock().unwrap().get_mut(&id) {
        e.fingerprint = fingerprint(&schedule);
    }
    match launch(s, &schedule, Some(HEARTBEAT_TIMEOUT)).await {
        Err(error) => {
            // Not retried on a timer: nothing changes until the schedule is edited or restarted.
            plog!(Warn, "scheduler", "", "Schedule {id} ({name}) could not start: {error}");
            if let Some(e) = s.schedules.always().entries.lock().unwrap().get_mut(&id) {
                e.state = "failed";
                e.last_error = Some(error.clone());
                e.launching = false;
            }
            let started = now_ms();
            let _ = api::db(s.clone(), move |db| {
                store::insert_finished_run(db, id, "error", started, "", Some(&error), None)?;
                db.execute("UPDATE schedule_runtime SET last_error=? WHERE schedule_id=?", rusqlite::params![error, id])?;
                Ok(())
            })
            .await;
            changed(s);
        }
        Ok(launched) => {
            let run = Arc::new(launched);
            let run_id = api::db(s.clone(), move |db| Ok(store::insert_run(db, id, None, "running")?)).await.ok();
            let placed = {
                let mut entries = s.schedules.always().entries.lock().unwrap();
                match entries.get_mut(&id) {
                    Some(e) => {
                        e.state = "running";
                        e.run = Some(run.clone());
                        e.started_ms = now_ms();
                        e.run_id = run_id;
                        e.launching = false;
                        true
                    }
                    None => false,
                }
            };
            if !placed {
                // Stopped for good while it was starting.
                run.child.kill("it was turned off");
                close_life_run(s, run_id, &run, None).await;
                return;
            }
            plog!(Info, "scheduler", "", "Schedule {id} ({name}) started: pid {}", run.child.pid);
            changed(s);
            let s = s.clone();
            tokio::spawn(async move {
                let exit = run.child.exited().await;
                on_exit(&s, id, run, exit).await;
            });
        }
    }
}

async fn on_exit(s: &Server, id: i64, run: Arc<Launched>, exit: ScriptExit) {
    let (stopping, run_id, started_ms) = {
        let mut entries = s.schedules.always().entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&id) else { return };
        if !entry.run.as_ref().is_some_and(|r| Arc::ptr_eq(r, &run)) {
            return;
        }
        entry.run = None;
        (entry.state == "stopping", entry.run_id.take(), entry.started_ms)
    };
    let error = if stopping { None } else { exit.error.as_ref().map(|e| run.mask.mask(e, false)) };
    close_life_run(s, run_id, &run, error.as_deref()).await;
    if stopping {
        let again = {
            let mut entries = s.schedules.always().entries.lock().unwrap();
            let Some(entry) = entries.get_mut(&id) else { return };
            if let Some(tx) = entry.stopped.take() {
                let _ = tx.send(true);
            }
            let again = entry.then_restart && !s.schedules.always().shut_down.load(Ordering::SeqCst);
            if !again {
                entries.remove(&id);
            }
            again
        };
        if again {
            begin_start(s, id);
        }
        changed(s);
        return;
    }
    let delay = {
        let mut entries = s.schedules.always().entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&id) else { return };
        if now_ms() - started_ms >= STABLE_MS {
            entry.crashes = 0;
        }
        let delay = BACKOFF_MS[entry.crashes.min(BACKOFF_MS.len() - 1)];
        entry.crashes += 1;
        entry.state = "restarting";
        entry.last_error = error.clone();
        entry.restart_at = Some(now_ms() + delay);
        let (task, id2) = (s.clone(), id);
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay as u64)).await;
            if let Some(e) = task.schedules.always().entries.lock().unwrap().get_mut(&id2) {
                e.cancel = None;
            }
            begin_start(&task, id2);
        });
        entry.cancel = Some(handle.abort_handle());
        (delay, entry.crashes)
    };
    plog!(Warn, "scheduler", "", "Schedule {id} exited ({}); starting it again in {} s", error.as_deref().and_then(|e| e.lines().next()).unwrap_or("the script returned"), delay.0 / 1000);
    changed(s);
    let crashes = delay.1 as i64;
    let _ = api::db(s.clone(), move |db| {
        db.execute("UPDATE schedule_runtime SET restarts=?, last_error=? WHERE schedule_id=?", rusqlite::params![crashes, error, id])?;
        Ok(())
    })
    .await;
}

/// Ends the run row of a process's life with the log it printed.
async fn close_life_run(s: &Server, run_id: Option<i64>, run: &Launched, error: Option<&str>) {
    let Some(run_id) = run_id else { return };
    let (output, cost, error) = (run.log.text(), run.cost_usd(), error.map(str::to_owned));
    let result = api::db(s.clone(), move |db| {
        db.execute(
            "UPDATE schedule_runs SET status=?, output_truncated=?, error=?, cost_usd=?, ended_at=? WHERE id=?",
            rusqlite::params![if error.is_some() { "error" } else { "done" }, (!output.is_empty()).then_some(output), error, (cost > 0.0).then_some(cost), store::iso_now(), run_id],
        )?;
        Ok(())
    })
    .await;
    if let Err(e) = result {
        plog!(Warn, "scheduler", "", "could not record the end of run {run_id}: {}", e.1);
    }
}

/// Stops the process; the receiver answers when it is gone. With no process there is nothing to wait for.
fn stop_entry(s: &Server, id: i64, reason: &str, restart: bool) -> Option<watch::Receiver<bool>> {
    let run = {
        let mut entries = s.schedules.always().entries.lock().unwrap();
        let entry = entries.get_mut(&id)?;
        if entry.state == "stopping" {
            entry.then_restart = restart;
            return entry.stopped.as_ref().map(|tx| tx.subscribe());
        }
        if let Some(run) = entry.run.clone() {
            entry.state = "stopping";
            entry.then_restart = restart;
            let (tx, rx) = watch::channel(false);
            entry.stopped = Some(tx);
            plog!(Info, "scheduler", "", "Schedule {id}: stopping its process because {reason}");
            Ok((run, rx))
        } else {
            // Waiting to restart, or failed to start: there is no process to wait for.
            if let Some(h) = entry.cancel.take() {
                h.abort();
            }
            if !restart {
                entries.remove(&id);
            }
            Err(())
        }
    };
    changed(s);
    match run {
        Ok((run, rx)) => {
            let reason = reason.to_owned();
            tokio::spawn(async move { run.child.stop(&reason, STOP_GRACE).await });
            Some(rx)
        }
        Err(()) => {
            if restart {
                begin_start(s, id);
            }
            None
        }
    }
}
