//! The daily memory job (ppm/336): reads the finished turns of the projects the person chose and keeps the few facts
//! worth remembering. Off until switched on; a model call is capped by money and new entries by count, per day. What it
//! may read and save is decided here in code; the model only proposes.

mod api;
mod clean;
mod collect;
mod review;
mod save;
mod state;
#[cfg(test)]
mod tests;

pub(crate) use api::routes;

use crate::learn::one_shot::{self, OneShotError, OneShotInput, Provider};
use crate::Server;
use chrono::Timelike;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

const SETTINGS_KEY: &str = "memory_job";
pub(crate) const USD_PER_DAY: f64 = 0.50;
pub(crate) const ENTRIES_PER_DAY: i64 = 10;
/// Days after switching on during which everything waits for the person.
const PROPOSE_ONLY_MS: i64 = 7 * 86_400_000;
/// Output tokens reserved for one call before it is made.
const OUTPUT_TOKENS: f64 = 2000.0;
/// Days a turn whose answer cannot be used is tried before it is skipped.
const TURN_TRIES: i64 = 3;
/// Excluded from the start: a chat known to hold an exported token.
const DEFAULT_EXCLUDED: &str = "68f5c150";
const EVERY: Duration = Duration::from_secs(600);
const CALL_TIMEOUT_MS: u64 = 120_000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Config {
    pub enabled: bool,
    /// Project names. Empty: nothing is read.
    pub included_projects: Vec<String>,
    /// Chat ids, or their first characters.
    pub excluded_sessions: Vec<String>,
    pub enabled_at: i64,
    /// Per project: turns that ended before this are never read.
    pub project_since: BTreeMap<String, i64>,
}

impl Default for Config {
    fn default() -> Self {
        Config { enabled: false, included_projects: Vec::new(), excluded_sessions: vec![DEFAULT_EXCLUDED.into()], enabled_at: 0, project_since: BTreeMap::new() }
    }
}

/// The settings after the person changes them: the dates a project is read from are set here, never taken from a request.
pub(crate) fn changed(old: &Config, enabled: bool, projects: Vec<String>, excluded: Vec<String>, now: i64) -> Config {
    let switched_on = enabled && !old.enabled;
    let project_since = projects
        .iter()
        .map(|p| (p.clone(), old.project_since.get(p).copied().filter(|_| !switched_on && old.included_projects.contains(p)).unwrap_or(now)))
        .collect();
    Config { enabled, included_projects: projects, excluded_sessions: excluded, enabled_at: if switched_on { now } else { old.enabled_at }, project_since }
}

pub(crate) fn config(db: &rusqlite::Connection) -> Config {
    crate::basic::settings_store::get(db, SETTINGS_KEY).ok().flatten().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

/// What one run needs from outside, so a test can stand in for the model, the scanner and the memory index.
pub(crate) struct Deps {
    pub provider: Arc<dyn Provider>,
    pub scanner: Arc<dyn clean::Scanner>,
    pub checker: Arc<dyn save::Checker>,
    pub now: i64,
    pub day: String,
}

#[derive(Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Report {
    /// Why the run did nothing, or stopped early.
    pub stopped: Option<String>,
    pub calls: u64,
    pub proposed: u64,
    pub saved: u64,
    /// Turns not sent because the secret scan found something or failed.
    pub dropped: u64,
    pub skipped: u64,
    /// Finished turns the run stopped before; the next one reads them.
    pub left: u64,
}

fn stopped(why: impl Into<String>) -> Report {
    Report { stopped: Some(why.into()), ..Report::default() }
}

/// One run. Only one goes at a time.
pub(crate) async fn run(s: &Server, deps: &Deps) -> Result<Report, String> {
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    let config = crate::api::db(s.clone(), |db| Ok(config(db))).await.map_err(|e| e.1)?;
    if !config.enabled || config.included_projects.is_empty() {
        return Ok(stopped("No project is chosen."));
    }
    if let Err(why) = deps.scanner.available().await {
        return Ok(stopped(why));
    }
    let state = state::open(&s.home)?;
    save::reconcile(s, &state).await?;
    state.forget_old(deps.now)?;
    // Written before anything is sent, so a run that dies is not repeated every ten minutes; not written when the job
    // could not start, so it runs the same day once the scanner is installed.
    state.set("last_day", &deps.day)?;
    let found = collect::turns(s, &config, &state).await?;
    for (turn, why) in &found.marked {
        state.mark(&turn.0, &turn.1, why, deps.now)?;
    }
    if let Some(ts) = found.lost_before {
        state.set("lost_before", &ts.to_string())?;
    }
    let model = crate::api::db(s.clone(), |db| Ok(crate::learn::settings::read(db).model)).await.map_err(|e| e.1)?;
    let mut report = Report::default();
    let mut new_ids = Vec::new();
    // Failed calls since the last one that answered.
    let mut failures = 0;
    let total = found.turns.len();
    for (at, turn) in found.turns.into_iter().enumerate() {
        let room = ENTRIES_PER_DAY - state.entries_on(&deps.day)?;
        if room <= 0 {
            report.stopped = Some("Today's limit of new entries is reached.".into());
            report.left = (total - at) as u64;
            break;
        }
        let Some(input) = review::input(s, &turn)? else {
            state.mark(&turn.session, &turn.turn, "machine", deps.now)?;
            continue;
        };
        match deps.scanner.has_secret(input.scanned()).await {
            Ok(false) => {}
            found => {
                if let Err(e) = found {
                    log_warn!("memory-job", "secret scan: {e}");
                }
                state.mark(&turn.session, &turn.turn, "dropped", deps.now)?;
                report.dropped += 1;
                continue;
            }
        }
        let prompt = input.prompt();
        // Three bytes to a token overstates English and about fits Vietnamese.
        let reserve = one_shot::estimate_usd(&model, (prompt.len() + review::SYSTEM.len()) as f64 / 3.0, OUTPUT_TOKENS);
        if state.spent_on(&deps.day)? + reserve > USD_PER_DAY {
            report.stopped = Some("Today's spending limit is reached.".into());
            report.left = (total - at) as u64;
            break;
        }
        state.spend(&deps.day, reserve)?;
        report.calls += 1;
        let answer = deps
            .provider
            .complete_once(OneShotInput { prompt, system_prompt: review::SYSTEM.into(), model: model.clone(), effort: "low", no_thinking: true, timeout_ms: CALL_TIMEOUT_MS })
            .await;
        let entries = match answer {
            Ok(done) => {
                failures = 0;
                // A CLI that gives no price answers zero.
                let cost = done.cost_usd.filter(|c| *c > 0.0).unwrap_or_else(|| one_shot::estimate_usd(&model, done.input_tokens as f64, done.output_tokens as f64));
                state.spend(&deps.day, cost - reserve)?;
                review::parse(&done.text)
            }
            Err(e) if never_sent(&e) => {
                state.spend(&deps.day, -reserve)?;
                report.stopped = Some(format!("The model could not be reached ({}).", e.code));
                report.left = (total - at) as u64;
                break;
            }
            // The model may have run, so the money held for the call stays spent.
            Err(e) => {
                log_warn!("memory-job", "model call: {}", e.code);
                failures += 1;
                None
            }
        };
        let Some(mut entries) = entries else {
            if state.failed(&turn.session, &turn.turn, &deps.day)? >= TURN_TRIES {
                state.mark(&turn.session, &turn.turn, "skipped", deps.now)?;
                report.skipped += 1;
            }
            // Two in a row is more likely a broken CLI or network than two bad turns.
            if failures >= 2 {
                report.stopped = Some("Two model calls in a row failed.".into());
                report.left = (total - at - 1) as u64;
                break;
            }
            continue;
        };
        entries.truncate(room as usize);
        let may_save = deps.now - config.enabled_at >= PROPOSE_ONLY_MS;
        let ids = save::propose(s, &state, deps, &turn, &input, entries).await?;
        report.proposed += ids.len() as u64;
        for id in ids {
            if may_save && state.auto_saveable(id)? && save::keep(s, &state, id, deps.now).await.is_ok() {
                report.saved += 1;
            }
            new_ids.push(id);
        }
    }
    save::card(s, &state, &deps.day, &new_ids, &report, deps.now).await?;
    state.set("status", &serde_json::to_string(&report).unwrap_or_default())?;
    Ok(report)
}

/// Refused before any model ran, whatever the turn was.
fn never_sent(e: &OneShotError) -> bool {
    matches!(e.code, "NO_ACCOUNT" | "RATE_LIMITED" | "PROVIDER_UNAVAILABLE")
}

/// Whether to run now: after nine, not yet today, and either nothing is running or it is past noon.
pub(crate) fn due(hour: u32, ran_today: bool, turn_running: bool) -> bool {
    hour >= 9 && !ran_today && (!turn_running || hour >= 12)
}

pub(crate) async fn schedule(s: Server) {
    loop {
        tokio::time::sleep(EVERY).await;
        if let Err(e) = tick(&s).await {
            log_warn!("memory-job", "{e}");
        }
    }
}

async fn tick(s: &Server) -> Result<(), String> {
    let config = crate::api::db(s.clone(), |db| Ok(config(db))).await.map_err(|e| e.1)?;
    if !config.enabled || config.included_projects.is_empty() {
        return Ok(());
    }
    let now = chrono::Local::now();
    let day = now.format("%Y-%m-%d").to_string();
    let state = state::open(&s.home)?;
    let running = s.chats.list_live().iter().any(|l| l.running);
    if !due(now.hour(), state.get("last_day")?.as_deref() == Some(day.as_str()), running) {
        return Ok(());
    }
    drop(state);
    let ai: Value = crate::api::db(s.clone(), |db| Ok(crate::chat::prepare::config(db)?)).await.map_err(|e| e.1).unwrap_or_else(|_| json!({}));
    let deps = Deps {
        provider: one_shot::claude_one_shot(s.clone()),
        scanner: Arc::new(clean::Gitleaks::default()),
        checker: Arc::new(save::Index { server: s.clone(), ai }),
        now: now.timestamp_millis(),
        day,
    };
    run(s, &deps).await.map(|_| ())
}
