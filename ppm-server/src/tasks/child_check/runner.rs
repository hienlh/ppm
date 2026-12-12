//! The handed-off work checker (TS `child-check-runner.ts`). One timer for every project ticks each minute; a task is
//! looked at when its project's interval has passed since its last check, or sooner when a decision falls due. A look is
//! one live-state read, one positioned read of what the child's transcript gained, and a listing of its subagents'
//! transcripts — the child is never sent anything: no turn, no answer to a card.
//!
//! Findings worth telling (stalled, finished without a result; see the classifier's backoff) are gathered per project
//! and told in one unattended wake of its manager chat. When the manager cannot be woken — none, or its wake budget is
//! spent — one Assistant card says the same instead. A busy manager is asked again each tick, and after 15 tries the
//! card goes out instead.
//!
//! The same tick tells what `chat_alerts.rs` found about the manager's chats themselves — a turn that failed, a memory
//! wait that lasts, a wake nobody answered — through the same wake and fallback, and keeps a chat's memory wait from
//! reading as "went idle" (`waiting_memory`).
//!
//! What it stores is the reference's `task_child_checks` row, column for column, so a database the reference wrote
//! reads back as it wrote it (its times may carry a fraction: a file's mtime).
use super::chat_alerts::{ChatAlerts, ChatTarget, MemoryWaitNews};
use super::classifier::{check_due, classify, should_alert, AlertMemory, CheckMemory, Observation, State, WENT_IDLE};
use super::findings::{finding_key, quotable_lines, Finding, FindingState, FindingTask};
use super::reader::{judge_progress, parse_recent_forms, read_appended, recent_forms_json};
use super::wake_debts::{TurnEnded, Woken};
use crate::assistant::telegram::ports::{Lifecycle, Live, Outcome};
use crate::memory_guard::waits::MemoryWait;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub(crate) const CHECK_TICK_MS: u64 = 60_000;
#[cfg(test)]
pub(crate) use super::teller::MAX_BUSY_TRIES;

/// Where a chat's transcript is.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Location {
    pub path: PathBuf,
    /// Where a Claude chat's subagents write their own transcripts (none for Codex).
    pub subagents_dir: Option<PathBuf>,
}

/// What PPM knows of a chat; `None` from `Env::session` when it has no record of it (deleted).
#[derive(Clone, Debug)]
pub(crate) struct SessionFacts {
    pub provider_id: String,
    pub title: Option<String>,
    pub project_path: String,
}

/// How a wake of the manager went, as far as the checker cares.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WakeAnswer {
    Sent,
    /// The wake budget is spent: a card says it instead.
    Budget,
    /// The project has no manager chat.
    NoSession,
    /// Busy, nothing to send, or the send failed: asked again at the next tick.
    Again,
}

/// What the checker reads and does, behind one interface so tests replay it on a fake clock. The live version only
/// looks at the child (its live state and its files) and only ever talks to the manager, posts an Assistant card, or
/// hands the Assistant a line of news.
/// A future the checker awaits: owned, so a tick's future stays `Send` whatever it borrows.
pub(crate) type Fut<T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'static>>;

pub(crate) trait Env: Send + Sync {
    fn now(&self) -> i64;
    fn db<T: Send + 'static>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static) -> Fut<Result<T, String>>;
    fn live(&self, session_id: &str) -> Option<Live>;
    fn session(&self, session_id: &str) -> Fut<Option<SessionFacts>>;
    /// The chat's transcript, or `None` when it has none yet (looked for again after `retry_ms`).
    fn locate(&self, session_id: &str, facts: &SessionFacts, retry_ms: i64) -> Fut<Option<Location>>;
    /// The latest write of any of the chat's subagent transcripts: work its main transcript does not show.
    fn subagent_activity(&self, dir: PathBuf) -> Fut<Option<i64>>;
    fn wake(&self, project_key: &str, lines: Vec<String>) -> Fut<WakeAnswer>;
    /// `tasks`: which tasks the card is about and the chat on each, for an "Open chat" per task.
    fn post_card(&self, project_key: &str, project_name: &str, manager: Option<String>, title: String, body: String, tasks: Vec<Value>) -> Fut<()>;
    fn emit(&self, project_keys: Vec<String>);
    /// The id a session goes by now (a provider may migrate it).
    fn resolve(&self, session_id: &str) -> String;
    /// Whose a chat is (`chat_target.rs`); `None` for an Assistant session or an unknown chat.
    fn chat_target(&self, session_id: &str) -> Fut<Option<ChatTarget>>;
    /// The chats waiting for free memory now.
    fn memory_waits(&self) -> Vec<MemoryWait>;
    /// Woken from a memory wait moments ago: its wake message may not have started its turn yet.
    fn recently_woken(&self, session_id: &str) -> bool;
    /// Free commit in MB now; `None` when it cannot be read.
    fn free_mb(&self) -> Option<i64>;
    /// Lines of news for the PPM Assistant's main session.
    fn tell_assistant(&self, news: Vec<MemoryWaitNews>);
}

/// A task the checker looks at (`listTasksNeedingCheck`).
#[derive(Clone, Debug)]
struct Needing {
    task: FindingTask,
    working_session_id: String,
    handed_off_at: i64,
    interval_ms: i64,
}

/// A `task_child_checks` row.
#[derive(Clone, Debug)]
struct Row {
    session_id: String,
    state: String,
    checked_at: i64,
    last_progress_at: Option<i64>,
    transcript_offset: Option<i64>,
    recent_forms_json: Option<String>,
    alerts: i64,
    last_alert_at: Option<i64>,
    last_alert_state: Option<String>,
}

impl Row {
    fn alert(&self) -> AlertMemory {
        AlertMemory { alerts: self.alerts, last_alert_at: self.last_alert_at, last_alert_state: self.last_alert_state.as_deref().map(State::parse) }
    }
    fn memory(&self) -> CheckMemory {
        CheckMemory { state: State::parse(&self.state), checked_at: self.checked_at, last_progress_at: self.last_progress_at, alert: self.alert() }
    }
}

/// Every column read as the reference may have written it: an integer column can hold a REAL (an mtime with a
/// fraction), which reads as whole milliseconds.
const ROW_COLUMNS: &str = "task_id, session_id, state, CAST(checked_at AS INTEGER), CAST(last_progress_at AS INTEGER), \
CAST(transcript_offset AS INTEGER), recent_forms_json, CAST(alerts AS INTEGER), CAST(last_alert_at AS INTEGER), last_alert_state";

fn read_rows(db: &Connection) -> rusqlite::Result<HashMap<String, Row>> {
    let mut stmt = db.prepare(&format!("SELECT {ROW_COLUMNS} FROM task_child_checks"))?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            Row {
                session_id: r.get(1)?,
                state: r.get(2)?,
                checked_at: r.get(3)?,
                last_progress_at: r.get(4)?,
                transcript_offset: r.get(5)?,
                recent_forms_json: r.get(6)?,
                alerts: r.get(7)?,
                last_alert_at: r.get(8)?,
                last_alert_state: r.get(9)?,
            },
        ))
    })?;
    rows.collect()
}

/// Handed-off tasks still waiting for their work (`listTasksNeedingCheck`): not deleted, no result, not closed, in a
/// project with tasks on, not snoozed (the user put it out of mind; the check resumes once it is back), and the chat is
/// not the project's manager (asked again: it may have become the manager since it was handed the task).
fn needing_check(db: &Connection, today: &str) -> rusqlite::Result<Vec<Needing>> {
    let mut stmt = db.prepare(
        "SELECT t.id, t.project_key, t.number, t.title, t.working_session_id, CAST(t.handed_off_at AS INTEGER), p.check_interval_min,
            (t.snoozed_until IS NOT NULL OR t.snooze_until_change) AND NOT coalesce((t.snoozed_until <= ?1 OR (t.snooze_until_change AND EXISTS (
                SELECT 1 FROM task_links l JOIN task_link_state s ON s.kind=l.kind AND s.ref=l.ref
                WHERE l.task_id=t.id AND l.kind IN ('pr','jira') AND s.project_key=t.project_key
                  AND s.snooze_changed_at > coalesce(t.snoozed_at,0)))),0)
         FROM tasks t JOIN task_projects p ON p.project_key=t.project_key AND p.enabled=1
         LEFT JOIN task_statuses s ON s.id=t.status_id
         WHERE t.deleted_at IS NULL AND t.handed_off_at IS NOT NULL AND t.working_session_id IS NOT NULL
           AND t.result_text IS NULL AND (s.base_group IS NULL OR s.base_group <> 'closed')
         ORDER BY t.handed_off_at",
    )?;
    let rows = stmt
        .query_map([today], |r| {
            Ok((
                Needing {
                    task: FindingTask { id: r.get(0)?, project_key: r.get(1)?, number: r.get(2)?, title: r.get(3)? },
                    working_session_id: r.get(4)?,
                    handed_off_at: r.get(5)?,
                    interval_ms: r.get::<_, i64>(6)? * 60_000,
                },
                r.get::<_, bool>(7)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut managers: HashMap<String, Option<String>> = HashMap::new();
    Ok(rows
        .into_iter()
        .filter(|(n, snoozed)| {
            if *snoozed {
                return false;
            }
            let manager = managers.entry(n.task.project_key.clone()).or_insert_with(|| manager_session_for(db, &n.task.project_key));
            manager.as_deref().is_none_or(|m| crate::basic::sessions::live_id(db, &n.working_session_id) != m)
        })
        .map(|(n, _)| n)
        .collect())
}

/// `managerSessionFor`: the project's manager chat by the id it goes by now.
pub(crate) fn manager_session_for(db: &Connection, project_key: &str) -> Option<String> {
    let id: String = db.query_row("SELECT session_id FROM manager_chats WHERE project_key=?", [project_key], |r| r.get(0)).optional().ok()??;
    Some(crate::basic::sessions::live_id(db, &id))
}

fn max_opt(values: &[Option<i64>]) -> Option<i64> {
    values.iter().flatten().copied().max()
}

/// The user's date for the snooze check.
fn today_of(now: i64) -> String {
    jiff::Timestamp::from_millisecond(now).unwrap_or(jiff::Timestamp::UNIX_EPOCH).to_zoned(jiff::tz::TimeZone::system()).date().to_string()
}

#[derive(Clone, Debug, Default)]
pub(super) struct Retry {
    pub(super) tries: u32,
    pub(super) quoted: Vec<String>,
}

pub(crate) struct Runner<E: Env> {
    pub(super) env: E,
    /// Findings not told yet because the manager was busy, by `finding_key`: tries so far and the lines to quote.
    pub(super) retry: Mutex<HashMap<String, Retry>>,
    pub(super) alerts: Mutex<ChatAlerts>,
    ticking: AtomicBool,
}

/// Lets the next tick run however this one ended, a panic included.
struct Ticking<'a>(&'a AtomicBool);

impl Drop for Ticking<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl<E: Env> Runner<E> {
    pub(crate) fn new(env: E) -> Self {
        Self { env, retry: Mutex::default(), alerts: Mutex::default(), ticking: AtomicBool::new(false) }
    }

    /// What a chat says on the lifecycle bus, for the chat alerts (`start` subscribes): failed turns, messages, wakes,
    /// cards, renames. Only recorded; the tick does the work.
    pub(crate) fn on_lifecycle(&self, event: &Lifecycle) {
        let now = self.env.now();
        match event {
            Lifecycle::TurnEnded { session_id, outcome, error, cancelled_by, turn_still_running, stop, .. } => {
                let id = self.env.resolve(session_id);
                let p = TurnEnded {
                    session_id: id.clone(),
                    turn_still_running: *turn_still_running,
                    cancelled_by: cancelled_by.clone(),
                    outcome: match outcome {
                        Outcome::Done => "done",
                        Outcome::Stopped => "stopped",
                        Outcome::Failed => "failed",
                    },
                    error: error.clone(),
                    stop: stop.clone(),
                };
                self.alerts.lock().unwrap().turn_ended(&id, &p, now);
            }
            Lifecycle::UserMessage { session_id, .. } => {
                let id = self.env.resolve(session_id);
                self.alerts.lock().unwrap().user_message(&id);
            }
            Lifecycle::Woken { session_id, kind, detail, queued, sent_at, .. } => {
                let id = self.env.resolve(session_id);
                let p = Woken { session_id: id.clone(), kind: *kind, detail: detail.clone(), queued: *queued, sent_at: *sent_at };
                self.alerts.lock().unwrap().woken(&id, &p, now);
            }
            Lifecycle::ApprovalShown { session_id, .. } => {
                let id = self.env.resolve(session_id);
                self.alerts.lock().unwrap().card_shown(&id);
            }
            Lifecycle::Migrated { old_session_id, new_session_id } => {
                self.alerts.lock().unwrap().migrated(old_session_id, new_session_id);
            }
            _ => {}
        }
    }

    /// The lifecycle listener missed events: wakes whose answer may have been among them are not told. Returns how many
    /// were dropped.
    pub(crate) fn on_lagged(&self) -> usize {
        let running = |id: &str| self.env.live(id).is_some_and(|l| l.running);
        self.alerts.lock().unwrap().lagged(&running)
    }

    fn busy(&self, session_id: &str) -> bool {
        self.env.live(session_id).is_some_and(|l| l.running || l.card)
    }

    /// Looks at one task's child; stores what it saw and returns a finding when one is due, and whether its state moved.
    async fn check_one(&self, n: &Needing, row: Option<&Row>, now: i64, memory_wait: bool) -> Result<(Option<Finding>, bool), String> {
        let id = n.working_session_id.clone();
        let facts = self.env.session(&id).await;
        let live = if facts.is_some() { self.env.live(&id) } else { None };
        let provider = facts.as_ref().map(|f| f.provider_id.clone()).unwrap_or_else(|| "claude".into());
        let place = match &facts {
            Some(f) => self.env.locate(&id, f, n.interval_ms).await,
            None => None,
        };
        let offset = row.and_then(|r| r.transcript_offset).unwrap_or(0).max(0) as u64;
        let read = place.as_ref().and_then(|p| read_appended(&p.path, offset, &provider, n.handed_off_at));
        let subagents = match place.and_then(|p| p.subagents_dir) {
            Some(dir) => self.env.subagent_activity(dir).await,
            None => None,
        };
        let recent = parse_recent_forms(row.and_then(|r| r.recent_forms_json.as_deref()));
        let empty = vec![];
        let lines = read.as_ref().map(|r| &r.lines).unwrap_or(&empty);
        let (judged, recent) = judge_progress(lines, &recent, now, 3 * n.interval_ms);
        // Work the main transcript does not show: a subagent writing since the last look (it counts as progress
        // whatever it wrote), or a record of a kind the reader does not know.
        let subagent_progress = subagents.filter(|at| *at > row.map(|r| r.checked_at).unwrap_or(n.handed_off_at));
        let unknown = read.as_ref().is_some_and(|r| r.unknown).then_some(now);
        let progress_at = max_opt(&[judged, unknown, subagent_progress]);
        let last_progress_at = max_opt(&[row.and_then(|r| r.last_progress_at), progress_at]);
        let verdict = classify(&Observation {
            exists: facts.is_some(),
            card: live.as_ref().is_some_and(|l| l.card),
            running: live.as_ref().is_some_and(|l| l.running),
            memory_wait,
            last_progress_at,
            last_activity_at: max_opt(&[read.as_ref().map(|r| r.mtime_ms), subagents]),
            handed_off_at: n.handed_off_at,
            now,
            interval_ms: n.interval_ms,
        });
        let transcript_offset = read.as_ref().map(|r| r.offset as i64).or(row.and_then(|r| r.transcript_offset));
        let alert = row.map(Row::alert).unwrap_or_default();
        let stored = verdict.state.stored();
        let (task_id, state, forms) = (n.task.id.clone(), stored.as_str(), recent_forms_json(&recent));
        let (sid, row_alerts, row_alert_at, row_alert_state) =
            (id.clone(), alert.alerts, alert.last_alert_at, row.and_then(|r| r.last_alert_state.clone()));
        self.env
            .db(move |db| {
                db.execute(
                    "INSERT INTO task_child_checks (task_id, session_id, state, checked_at, last_progress_at, transcript_offset, recent_forms_json, alerts, last_alert_at, last_alert_state)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                     ON CONFLICT (task_id) DO UPDATE SET session_id = excluded.session_id, state = excluded.state, checked_at = excluded.checked_at,
                       last_progress_at = excluded.last_progress_at, transcript_offset = excluded.transcript_offset, recent_forms_json = excluded.recent_forms_json",
                    params![task_id, sid, state, now, last_progress_at, transcript_offset, forms, row_alerts, row_alert_at, row_alert_state],
                )
                .map(|_| ())
            })
            .await?;
        let mut finding = None;
        if should_alert(&verdict, &alert, now, n.interval_ms) {
            let fresh = quotable_lines(lines);
            // A retry's read starts after the lines the first try saw: quote those again.
            let quoted = if fresh.is_empty() { self.retry.lock().unwrap().get(&n.task.id).map(|r| r.quoted.clone()).unwrap_or_default() } else { fresh };
            finding = Some(Finding {
                task: Some(n.task.clone()),
                project_key: n.task.project_key.clone(),
                session_id: id,
                chat_title: facts.and_then(|f| f.title),
                state: FindingState::Task(stored),
                reason: verdict.reason.to_owned(),
                since: verdict.since,
                quoted,
            });
        } else {
            self.retry.lock().unwrap().remove(&n.task.id); // nothing to tell any more (progress resumed, or a card came up)
        }
        Ok((finding, row.is_none_or(|r| r.state != stored.as_str())))
    }

    pub(crate) async fn tick(&self) {
        if self.ticking.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ticking = Ticking(&self.ticking);
        if let Err(e) = self.tick_once().await {
            log_warn!("ppm-tasks", "task checks failed: {e}");
        }
    }

    async fn tick_once(&self) -> Result<(), String> {
        let now = self.env.now();
        let today = today_of(now);
        let (needing, mut rows) = self.env.db(move |db| Ok((needing_check(db, &today)?, read_rows(db)?))).await?;
        let wanted: HashSet<String> = needing.iter().map(|n| n.task.id.clone()).collect();
        // A result, a close, a delete or a return to the manager ends the checks: the row goes.
        let gone: Vec<String> = rows.keys().filter(|id| !wanted.contains(*id)).cloned().collect();
        // Handed to another chat: a new hand-off, its own alert count.
        let rehanded: Vec<(String, String, String)> = needing
            .iter()
            .filter_map(|n| rows.get(&n.task.id).map(|r| (n.task.id.clone(), r.session_id.clone(), n.working_session_id.clone())))
            .collect();
        let stale: Vec<String> = self
            .env
            .db(move |db| {
                let mut stale = vec![];
                for (task, stored, working) in rehanded {
                    if crate::basic::sessions::live_id(db, &stored) != working {
                        stale.push(task);
                    }
                }
                for task in gone.iter().chain(stale.iter()) {
                    db.execute("DELETE FROM task_child_checks WHERE task_id = ?", [task])?;
                }
                Ok(stale)
            })
            .await?;
        {
            let mut retry = self.retry.lock().unwrap();
            retry.retain(|key, _| key.starts_with("chat:") || wanted.contains(key));
            for task in &stale {
                retry.remove(task);
                rows.remove(task);
            }
        }
        rows.retain(|id, _| wanted.contains(id));
        let waits: Vec<MemoryWait> =
            self.env.memory_waits().into_iter().map(|w| MemoryWait { session_id: self.env.resolve(&w.session_id), ..w }).collect();
        let waiting: HashSet<String> = waits.iter().map(|w| w.session_id.clone()).collect();
        let mut findings: Vec<(String, Vec<Finding>)> = vec![];
        let mut moved = BTreeSet::new();
        for n in &needing {
            let row = rows.get(&n.task.id);
            let retrying = self.retry.lock().unwrap().contains_key(&n.task.id);
            if !retrying && !check_due(row.map(Row::memory).as_ref(), n.handed_off_at, now, n.interval_ms) {
                continue;
            }
            let child = self.env.resolve(&n.working_session_id);
            let memory_wait = waiting.contains(&child) || self.env.recently_woken(&child);
            match self.check_one(n, row, now, memory_wait).await {
                Ok((finding, m)) => {
                    if m {
                        moved.insert(n.task.project_key.clone());
                    }
                    if let Some(f) = finding {
                        match findings.iter_mut().find(|(k, _)| *k == n.task.project_key) {
                            Some((_, list)) => list.push(f),
                            None => findings.push((n.task.project_key.clone(), vec![f])),
                        }
                    }
                }
                Err(e) => log_warn!("ppm-tasks", "check of task {} failed: {e}", n.task.id),
            }
        }
        self.add_chat_findings(&mut findings, &waits, now).await;
        for (key, list) in &findings {
            if let Err(e) = self.tell(key, list, now).await {
                log_warn!("ppm-tasks", "telling the manager of {key} failed: {e}");
            }
        }
        if !moved.is_empty() {
            self.env.emit(moved.into_iter().collect());
        }
        Ok(())
    }

    /// The chat alerts' findings join their project's. A task's "went idle" about a chat they speak for (a failure told
    /// now, or told before with nobody writing to the chat since) is dropped, so the manager hears of one stopped chat
    /// once; a stall or a deleted chat is still told.
    async fn add_chat_findings(&self, findings: &mut Vec<(String, Vec<Finding>)>, waits: &[MemoryWait], now: i64) {
        let busy = |id: &str| self.busy(id);
        let candidates = self.alerts.lock().unwrap().candidates(waits, now, &busy);
        let mut targets = HashMap::new();
        for id in candidates {
            let t = self.env.chat_target(&id).await;
            targets.insert(id, t);
        }
        let chat = {
            let mut free = || self.env.free_mb();
            self.alerts.lock().unwrap().collect(waits, &targets, &mut free, now, &busy)
        };
        if !chat.news.is_empty() {
            self.env.tell_assistant(chat.news);
        }
        let spoken: HashSet<String> = chat.findings.iter().map(|f| f.session_id.clone()).collect();
        let repeats = |f: &Finding| {
            if f.state != FindingState::Task(State::FinishedNoReport) || f.reason != WENT_IDLE {
                return false;
            }
            let id = self.env.resolve(&f.session_id);
            spoken.contains(&id) || self.alerts.lock().unwrap().covers(&id)
        };
        for (_, list) in findings.iter_mut() {
            list.retain(|f| !repeats(f));
        }
        findings.retain(|(_, list)| !list.is_empty());
        let keys: HashSet<String> = chat.findings.iter().map(finding_key).collect();
        self.retry.lock().unwrap().retain(|key, _| !key.starts_with("chat:") || keys.contains(key));
        for f in chat.findings {
            match findings.iter_mut().find(|(k, _)| *k == f.project_key) {
                Some((_, list)) => list.push(f),
                None => findings.push((f.project_key.clone(), vec![f])),
            }
        }
    }
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "chat_alerts_tests.rs"]
mod chat_alerts_tests;
