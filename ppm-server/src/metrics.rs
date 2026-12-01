use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{sse::Event, Sse},
    routing::{delete, get, post},
    Router,
};
use futures_util::stream::{self, Stream};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    convert::Infallible,
    fs,
    io::{self, Read},
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub type Leases = Arc<Mutex<HashMap<String, Instant>>>;
pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/system/resources/stream", get(open))
        .route("/api/system/resources/stream/{sid}/ping", post(ping))
        .route("/api/system/resources/stream/{sid}", delete(close))
}
struct Subscription {
    leases: Leases,
    sid: String,
}
impl Drop for Subscription {
    fn drop(&mut self) {
        self.leases.lock().unwrap().remove(&self.sid);
    }
}
async fn ping(State(s): State<Server>, Path(sid): Path<String>) -> Reply {
    let mut leases = s.leases.lock().unwrap();
    if let Some(at) = leases
        .get_mut(&sid)
        .filter(|at| at.elapsed() < Duration::from_secs(30))
    {
        *at = Instant::now();
        return Ok(api::ok(json!({"alive":true})));
    }
    Err(Failure(
        StatusCode::NOT_FOUND,
        "Unknown or expired stream session".into(),
    ))
}
async fn close(State(s): State<Server>, Path(sid): Path<String>) -> Reply {
    Ok(api::ok(
        json!({"stopped":s.leases.lock().unwrap().remove(&sid).is_some()}),
    ))
}
pub(crate) fn cpus() -> io::Result<Vec<(u64, u64)>> {
    Ok(fs::read_to_string("/proc/stat")?
        .lines()
        .take_while(|l| l.starts_with("cpu"))
        .map(|line| {
            let values: Vec<u64> = line
                .split_whitespace()
                .skip(1)
                .take(8)
                .filter_map(|v| v.parse().ok())
                .collect();
            (
                values.iter().sum(),
                values.get(3).unwrap_or(&0) + values.get(4).unwrap_or(&0),
            )
        })
        .collect())
}
pub(crate) fn sample(previous: &[(u64, u64)], model: &str) -> io::Result<(Value, Vec<(u64, u64)>)> {
    let now = cpus()?;
    let busy: Vec<f64> = now
        .iter()
        .enumerate()
        .map(|(i, (total, idle))| {
            let (last, last_idle) = previous.get(i).copied().unwrap_or((*total, *idle));
            let ticks = total.saturating_sub(last);
            if ticks == 0 {
                0.0
            } else {
                (1000.0 * ticks.saturating_sub(idle.saturating_sub(last_idle)) as f64
                    / ticks as f64)
                    .round()
                    / 10.0
            }
        })
        .collect();
    let raw = fs::read_to_string("/proc/meminfo")?;
    let kb = |key: &str| {
        raw.lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|s| s.split_whitespace().next())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let total = kb("MemTotal:");
    let available = kb("MemAvailable:");
    let used = total.saturating_sub(available);
    let mb = |v: u64| (v as f64 / 1024.0).round();
    let cpu = busy.first().copied().unwrap_or_default();
    let rate = json!({"inBps":0,"outBps":0,"available":false});
    Ok((
        json!({"ts":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
        "platform":"linux","tier":"light","intervalMs":5000,
        "system":{"cpu":{"total":cpu,"cores":busy.get(1..).unwrap_or_default(),"model":model},
          "mem":{"totalMB":mb(total),"usedMB":mb(used),"availableMB":mb(available),"percent":100.0*used as f64/total.max(1) as f64},
          "disk":rate,"net":rate,"gpus":[],"processCount":0},"groups":[],"processes":[],
        "processColumns":{"disk":false,"gpu":false,"net":false,"swap":false},
        "total":{"cpu":cpu,"ramMB":mb(used),"processCount":0},"warnings":[]}),
        now,
    ))
}
type Events = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

/// The full tier as the reference serves it: the `session` frame, one snapshot at once (the first tick runs as the
/// subscriber arrives, so its rates are all zero), then one every two seconds while the lease holds. Each stream keeps
/// its own baselines; the reference shares one set between its subscribers, which only matters to what two windows
/// show a second apart.
fn full_stream(sub: Subscription, model: String) -> Events {
    let baseline = cpus().unwrap_or_default();
    Box::pin(stream::unfold(
        (sub, 0u8, baseline, model, crate::metrics_full::State::default()),
        |(sub, phase, prev, model, mut state)| async move {
            if phase == 0 {
                let event = Event::default().retry(Duration::from_secs(5)).event("session").data(
                    json!({"sid": sub.sid, "tier": "full", "intervalMs": crate::metrics_full::INTERVAL_MS}).to_string(),
                );
                return Some((Ok(event), (sub, 1, prev, model, state)));
            }
            if phase > 1 {
                tokio::time::sleep(Duration::from_millis(crate::metrics_full::INTERVAL_MS)).await;
                let live = sub.leases.lock().unwrap().get(&sub.sid).is_some_and(|at| at.elapsed() < Duration::from_secs(30));
                if !live {
                    return None;
                }
            }
            let (light, cpus) = sample(&prev, &model).ok()?;
            let cores = cpus.len().saturating_sub(1);
            // The collection reads a few hundred small files: off the async threads.
            let (snapshot, state) = tokio::task::spawn_blocking(move || {
                let snapshot = crate::metrics_full::tick(light, cores, &mut state);
                (snapshot, state)
            })
            .await
            .ok()?;
            let event = Event::default().event("snapshot").data(snapshot.to_string());
            Some((Ok(event), (sub, 2, cpus, model, state)))
        },
    ))
}

async fn open(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Sse<Events>, Failure> {
    let full = matches!(q.get("processes").map(String::as_str), Some("1" | "true"));
    let mut id = [0; 4];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut id))
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let sid = format!("{:08x}", u32::from_ne_bytes(id));
    {
        let mut leases = s.leases.lock().unwrap();
        leases.retain(|_, at| at.elapsed() < Duration::from_secs(30));
        if leases.len() >= 8 {
            return Err(Failure(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many metrics subscribers".into(),
            ));
        }
        leases.insert(sid.clone(), Instant::now());
    }
    let sub = Subscription {
        leases: s.leases,
        sid,
    };
    let model = fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|r| {
            r.lines()
                .find(|l| l.starts_with("model name"))
                .and_then(|l| l.split_once(':'))
                .map(|(_, v)| v.trim().to_owned())
        })
        .unwrap_or_default();
    if full {
        return Ok(Sse::new(full_stream(sub, model)));
    }
    let baseline = cpus().unwrap_or_default();
    Ok(Sse::new(Box::pin(stream::unfold(
        (sub, true, baseline, model),
        |(sub, first, prev, model)| async move {
            let (event, next) = if first {
                (
                    Event::default()
                        .retry(Duration::from_secs(5))
                        .event("session")
                        .data(json!({"sid":sub.sid,"tier":"light","intervalMs":5000}).to_string()),
                    prev,
                )
            } else {
                tokio::time::sleep(Duration::from_secs(5)).await;
                if !sub
                    .leases
                    .lock()
                    .unwrap()
                    .get(&sub.sid)
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
                {
                    return None;
                }
                let (snapshot, cpus) = sample(&prev, &model).ok()?;
                (
                    Event::default()
                        .event("snapshot")
                        .data(snapshot.to_string()),
                    cpus,
                )
            };
            Some((Ok(event), (sub, false, next, model)))
        },
    ))))
}
