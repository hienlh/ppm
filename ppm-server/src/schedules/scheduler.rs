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
use tokio::sync::Notify;

const MAX_SLEEP_MS: i64 = 60_000;
const MIN_SLEEP_MS: i64 = 20;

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
    scripts: Mutex<HashMap<i64, u32>>,
    always_on: Mutex<HashMap<i64, Value>>,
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
}

impl State {
    pub fn live(&self) -> Live {
        Live {
            prompt: self.0.active.lock().unwrap().keys().copied().collect(),
            scripts: self.0.scripts.lock().unwrap().clone(),
            always_on: self.0.always_on.lock().unwrap().clone(),
            blocked: self.0.blocked.lock().unwrap().clone(),
        }
    }
    /// The schedule's log ring, made on first use (`logRing`).
    pub fn ring(&self, id: i64) -> super::script::log::SharedRing {
        self.0.rings.lock().unwrap().entry(id).or_default().clone()
    }
    pub fn drop_ring(&self, id: i64) {
        self.0.rings.lock().unwrap().remove(&id);
    }
    /// Look again at the schedules as saved, after anything that may have changed them.
    pub fn rearm(&self) {
        self.0.wake.notify_one();
    }
    fn running(&self, id: i64) -> bool {
        self.0.active.lock().unwrap().get(&id).is_some_and(|n| *n > 0)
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

fn announce(s: &Server) {
    let _ = s.events.send(json!({"type":"schedules:changed"}).to_string());
}

/// Boot hygiene and the timer. Runs for the life of the server.
pub async fn serve(s: Server) {
    if let Err(e) = start(&s).await {
        eprintln!("Scheduler start failed: {}", e.1);
    }
    loop {
        let delay = next_delay(&s).await;
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(delay as u64)) => tick(&s).await,
            _ = s.schedules.0.wake.notified() => {}
        }
    }
}

async fn start(s: &Server) -> Result<(), api::Failure> {
    api::db(s.clone(), |db| {
        // A run still "running" two hours on belongs to a server that is gone; runs older than 30 days go.
        db.execute_batch(
            "UPDATE schedule_runs SET status='error', error='orphaned: server restart', ended_at=datetime('now')
               WHERE status='running' AND started_at < datetime('now','-2 hours') AND schedule_id NOT IN (SELECT id FROM schedules WHERE kind='script');
             DELETE FROM schedule_runs WHERE started_at < datetime('now','-30 days');",
        )?;
        for row in store::query(db, "SELECT * FROM schedules WHERE enabled=1 ORDER BY id", [])? {
            if row["kind"] == "session" || row["mode"] != "tick" {
                continue;
            }
            let id = row["id"].as_i64().unwrap_or(0);
            match cron::next_fire_at(row["cron_expr"].as_str().unwrap_or(""), row["timezone"].as_str(), chrono::Utc::now()) {
                Ok(next) => store::update(db, id, &[("next_fire_at", next.map_or(Sql::Null, Sql::Text))])?,
                Err(e) => eprintln!("invalid cron for schedule {id} ({}): {e}", row["name"].as_str().unwrap_or("")),
            }
        }
        Ok(())
    })
    .await
}

/// How long the timer sleeps: until the earliest due schedule, within the bounds above.
async fn next_delay(s: &Server) -> i64 {
    let earliest = api::db(s.clone(), |db| {
        Ok(db.query_row(
            "SELECT MIN(next_fire_at) FROM schedules WHERE enabled=1 AND paused_reason IS NULL AND next_fire_at IS NOT NULL",
            [],
            |r| r.get::<_, Option<String>>(0),
        )?)
    })
    .await;
    match earliest {
        Ok(Some(at)) => {
            let at = chrono::DateTime::parse_from_rfc3339(&at).map_or(i64::MAX, |d| d.timestamp_millis());
            (at - chrono::Utc::now().timestamp_millis()).clamp(MIN_SLEEP_MS, MAX_SLEEP_MS)
        }
        Ok(None) => MAX_SLEEP_MS,
        Err(e) => {
            eprintln!("could not read when the next schedule is due: {}", e.1);
            MAX_SLEEP_MS
        }
    }
}

/// One pass: move each due schedule on to its next fire, then start it or note that it was skipped.
async fn tick(s: &Server) {
    let due = api::db(s.clone(), |db| {
        Ok(store::query(
            db,
            "SELECT * FROM schedules WHERE enabled=1 AND paused_reason IS NULL AND next_fire_at IS NOT NULL AND next_fire_at <= ? ORDER BY id",
            [store::iso_now()],
        )?)
    })
    .await;
    let due = match due {
        Ok(d) => d,
        Err(e) => return eprintln!("tick query failed: {}", e.1),
    };
    for schedule in due {
        if schedule["kind"] != "prompt" {
            continue;
        }
        advance(s, &schedule).await;
        let id = schedule["id"].as_i64().unwrap_or(0);
        if s.schedules.running(id) {
            eprintln!("skipped {id} ({}): previous run still active", schedule["name"].as_str().unwrap_or(""));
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
    let next = match cron::next_fire_at(schedule["cron_expr"].as_str().unwrap_or(""), schedule["timezone"].as_str(), chrono::Utc::now()) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("invalid cron for schedule {id}: {e}");
            None
        }
    };
    if let Err(e) = api::db(s.clone(), move |db| Ok(store::update(db, id, &[("next_fire_at", next.map_or(Sql::Null, Sql::Text))])?)).await {
        eprintln!("failed to advance schedule {id}: {}", e.1);
    }
}

/// Start one run, fire-and-forget; answers its run id.
async fn fire(s: &Server, schedule: Value, trigger: &str) -> Option<i64> {
    let id = schedule["id"].as_i64().unwrap_or(0);
    let session = schedule["session_id"].as_str().map(str::to_owned);
    let run_id = match api::db(s.clone(), move |db| Ok(store::insert_run(db, id, session.as_deref(), "running")?)).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Schedule {id} could not start a run: {}", e.1);
            return None;
        }
    };
    s.schedules.begin(id);
    eprintln!("Schedule {id} ({}) fired: run {run_id} ({trigger})", schedule["name"].as_str().unwrap_or(""));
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
    let result = api::db(s.clone(), move |db| {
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
        eprintln!("failed to advance schedule {id}: {}", e.1);
    }
    s.schedules.rearm();
    announce(s);
}

/// Manual trigger: a prompt runs even over its previous run, by explicit user action.
pub async fn run_now(s: &Server, id: i64) -> Result<Value, String> {
    let schedule = api::db(s.clone(), move |db| Ok(store::get(db, id)?)).await.map_err(|e| e.1)?.ok_or_else(|| format!("Schedule {id} not found"))?;
    if schedule["kind"] != "prompt" {
        return Err(format!("A {} schedule is unavailable in this build", schedule["kind"].as_str().unwrap_or("")));
    }
    let was_running = s.schedules.running(id);
    let run_id = fire(s, schedule, if was_running { "manual, previous run still active" } else { "manual" }).await;
    Ok(json!({"runId":run_id,"wasRunning":was_running}))
}
