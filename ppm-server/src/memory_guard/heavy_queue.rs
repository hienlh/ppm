//! One queue for the heavy jobs of every chat on this machine (every project, Claude and Codex), holding memory for
//! each job by its estimate instead of trusting a single reading of free memory.
//!
//! Why: on 24/12/2026 two projects' type checks, a vitest run and a Whisper transcription started within minutes of
//! each other and left 1.2 GB of commit free. Each start had read free memory once, before the others had grown.
//!
//! How it decides (`Ledger::decide`), for the job at the head of the queue:
//! - free memory under the floor (`ai.memory_block_free_gb`): refused at once, pointing to `memory_wait`, as before;
//! - fewer jobs running than `ai.heavy_max_parallel` (1 unless the user changed it, 0 = no limit), counting the leases
//!   this queue gave and heavy processes it did not start (a terminal, another PPM, a hook it could not see);
//! - and room for it: free − what the jobs still starting have not taken yet − its estimate ≥ the floor. A job is
//!   "still starting" for its kind's ramp (3 or 5 minutes); after that its memory is in the reading and is not held
//!   again. A job that does not fit while nothing else runs is refused at once, pointing to `memory_wait`.
//!
//! Otherwise it waits, first come first served, woken when a lease is let go and every 15 s, for at most
//! `HEAVY_QUEUE_WAIT_MS` (inside the CLI's 600 s hook timeout), then is refused with `memory_wait` named.
//!
//! `ai.heavy_queue_enabled` false (the user's switch) turns the queue off: nothing waits for another job, no
//! estimate is asked for and no lease is kept, while a command under the floor is still refused, git hooks included. A
//! job already waiting goes at its next look. Jobs that started meanwhile have no lease; once the queue is on again
//! they count as processes it did not start.
//!
//! A lease is let go when its call's result comes back (Claude's `tool_result`, Codex's `item/completed`), when a
//! background command's task ends, when its chat's loop ends (`SessionLeases`), or after `LEASE_MAX_MS`. Every release
//! is logged with the estimate and the lowest free memory seen while it was held, so the estimates can follow real
//! numbers.

use super::config::{below_free_gb, fmt_gb_number, memory_guard_settings};
use super::heavy_gate::{heavy_job_for, heavy_process_kind, list_command_lines, HEAVY_QUEUE_POLL_MS, HEAVY_QUEUE_WAIT_MS};
use super::heavy_kind::{HeavyJob, HeavyKind};
use crate::{api, metrics::read_system_commit, Server};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{watch, Notify};

/// A lease nobody let go is dropped after this long (the CLI kills a background command after 2 hours).
pub const LEASE_MAX_MS: i64 = 2 * 60 * 60_000;
pub const DEFAULT_HEAVY_MAX_PARALLEL: u64 = 1;
pub const MAX_HEAVY_MAX_PARALLEL: u64 = 8;
const MB_PER_GB: f64 = 1024.0;

/// `ai.heavy_max_parallel`: a whole number from 0 (no limit) to 8.
pub fn valid_heavy_max_parallel(v: &Value) -> Option<u64> {
    v.as_f64()
        .filter(|n| n.fract() == 0.0 && (0.0..=MAX_HEAVY_MAX_PARALLEL as f64).contains(n))
        .map(|n| n as u64)
}

/// The limit in force: `ai.heavy_max_parallel` only, 1 when it is missing or invalid. Keys an older build wrote for
/// the same idea (`heavy_jobs_max`, and `heavy_gate_enabled` for the switch) are never read: any chat could write them
/// then, so a value they hold cannot loosen the queue.
pub fn heavy_max_parallel_from_ai(ai: &Value) -> u64 {
    ai.get("heavy_max_parallel").and_then(valid_heavy_max_parallel).unwrap_or(DEFAULT_HEAVY_MAX_PARALLEL)
}

/// `ai.heavy_queue_enabled`: whether heavy jobs queue behind each other. On unless switched off.
pub fn heavy_queue_enabled_from_ai(ai: &Value) -> bool {
    ai.get("heavy_queue_enabled").and_then(Value::as_bool).unwrap_or(true)
}

/// The settings one check reads, again at every look while it waits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct QueueSettings {
    pub enabled: bool,
    pub block_gb: f64,
    /// 0 = no limit.
    pub max_parallel: u64,
}

impl QueueSettings {
    pub(crate) async fn read(server: &Server) -> Result<QueueSettings, api::Failure> {
        api::db(server.clone(), |db| {
            let raw: Option<String> =
                db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional()?;
            let ai: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}")).unwrap_or(Value::Null);
            Ok(QueueSettings {
                enabled: heavy_queue_enabled_from_ai(&ai),
                block_gb: memory_guard_settings(&ai).block_free_gb,
                max_parallel: heavy_max_parallel_from_ai(&ai),
            })
        })
        .await
    }

    /// For a gate that has to answer: the defaults when the settings cannot be read.
    async fn read_or_default(server: &Server) -> QueueSettings {
        QueueSettings::read(server).await.unwrap_or(QueueSettings {
            enabled: true,
            block_gb: super::config::DEFAULT_MEMORY_BLOCK_FREE_GB,
            max_parallel: DEFAULT_HEAVY_MAX_PARALLEL,
        })
    }
}

/// A shell call a chat wants to run.
#[derive(Debug, Clone, Default)]
pub struct HeavyRequest {
    pub command: String,
    pub cwd: Option<PathBuf>,
    pub session_id: String,
    pub project: String,
    pub provider: String,
    /// Claude's `tool_use_id` or Codex's item id: the result that lets the lease go names it.
    pub call_id: Option<String>,
    /// `run_in_background`: the result comes at once, and the lease waits for the task's end.
    pub background: bool,
}

/// The request for a shell tool call whose command may start a heavy job: the folder is the hook's `cwd` when it
/// names one, else the chat's. None for any other call.
pub fn shell_request(
    tool_input: &Value,
    call_id: Option<&str>,
    chat_cwd: &std::path::Path,
    hook_cwd: Option<&str>,
    session_id: &str,
    project: &str,
    provider: &str,
) -> Option<HeavyRequest> {
    let command = super::heavy_gate::shell_command_from_input(tool_input)?;
    if !super::heavy_gate::may_be_heavy(command) {
        return None;
    }
    let cwd = hook_cwd.filter(|c| !c.is_empty()).map(PathBuf::from).unwrap_or_else(|| chat_cwd.to_path_buf());
    Some(HeavyRequest {
        command: command.to_owned(),
        cwd: Some(cwd),
        session_id: session_id.to_owned(),
        project: project.to_owned(),
        provider: provider.to_owned(),
        call_id: call_id.filter(|c| !c.is_empty()).map(str::to_owned),
        background: tool_input["run_in_background"] == true,
    })
}

#[derive(Debug, Clone)]
pub struct Lease {
    pub id: u64,
    pub session_id: String,
    pub project: String,
    pub provider: String,
    pub call_id: Option<String>,
    pub kind: HeavyKind,
    pub label: String,
    pub estimate_gb: f64,
    /// Scrubbed and shortened.
    pub command: String,
    pub admitted_at: i64,
    pub free_at_start_mb: Option<i64>,
    pub lowest_free_mb: Option<i64>,
    pub background: bool,
    /// A background command's result came back: it runs on until its task ends.
    pub detached: bool,
}

#[derive(Debug, Clone)]
pub struct Waiter {
    pub id: u64,
    pub call_id: Option<String>,
    pub session_id: String,
    pub project: String,
    pub kind: HeavyKind,
    pub label: String,
    pub estimate_gb: f64,
    pub command: String,
    pub since: i64,
}

/// A running heavy process: its pid, kind and (shortened) command line.
#[derive(Debug, Clone, PartialEq)]
pub struct HeavyProc {
    pub pid: u32,
    pub kind: HeavyKind,
    pub cmdline: String,
}

/// A heavy process no lease accounts for, with when this queue first saw it.
#[derive(Debug, Clone, PartialEq)]
pub struct OutsideJob {
    pub pid: u32,
    pub kind: HeavyKind,
    pub cmdline: String,
    pub first_seen: i64,
}

/// What the machine looks like for one decision.
#[derive(Debug, Clone, Copy)]
pub struct Reading {
    pub free_mb: Option<i64>,
    pub block_gb: f64,
    /// 0 = no limit.
    pub max_parallel: u64,
    pub now: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Admit,
    /// Waits; what it waits behind.
    Hold(String),
    Refuse(String),
}

#[derive(Debug, Default)]
pub struct Ledger {
    pub leases: Vec<Lease>,
    pub waiting: Vec<Waiter>,
    /// When each heavy pid was first seen.
    seen: HashMap<u32, i64>,
    /// Calls whose result came back with no lease (the CLI gave up on them while their check waited, or they ran
    /// before it answered): a check still waiting for one of them leaves the queue instead of taking a lease nothing
    /// would let go. The newest `FINISHED_KEPT`.
    finished: std::collections::VecDeque<(String, String)>,
    next_id: u64,
}

const FINISHED_KEPT: usize = 256;
/// A heavy process first seen this long before a lease was given still counts as that lease's own (its start-up).
const CLAIM_MARGIN_MS: i64 = 5_000;

/// Jobs whose processes stand for one another: a package script runs jest or tsc, a shell or a `.cmd` shim wraps
/// the tool, so a lease claims every process of its family that started with it.
fn family(kind: HeavyKind) -> u8 {
    match kind {
        HeavyKind::TypeCheck
        | HeavyKind::TestRunner
        | HeavyKind::BunTest
        | HeavyKind::BrowserTests
        | HeavyKind::Bundler
        | HeavyKind::ScriptGoal => 0,
        HeavyKind::Pytest | HeavyKind::PythonMl => 1,
        HeavyKind::Cargo => 2,
        HeavyKind::JvmDotnet => 3,
        HeavyKind::Docker => 4,
    }
}

fn gb1(mb: i64) -> String {
    format!("{:.1}", mb as f64 / MB_PER_GB)
}

fn mins(ms: i64) -> i64 {
    (ms as f64 / 60_000.0).round() as i64
}

fn short(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() > max {
        format!("{}…", chars[..max.saturating_sub(1)].iter().collect::<String>())
    } else {
        s.to_owned()
    }
}

/// The free memory (GB) a job needs before it may start: the floor plus its estimate.
pub fn needs_gb(block_gb: f64, estimate_gb: f64) -> f64 {
    ((block_gb.max(0.0) + estimate_gb) * 2.0).ceil() / 2.0
}

const DO_NOT_POLL: &str = "Do not wait for it with a loop, a sleep or a background watcher: that keeps this chat's process, \
     about 1.2 GB.";

fn low_memory_message(free_mb: i64, block_gb: f64, job: &HeavyJob) -> String {
    format!(
        "PPM held this command: the machine has only {} GB of memory free (under {} GB), and heavy jobs \
         (tests, type checks, builds, e2e, model runs) are not started until memory comes back. {DO_NOT_POLL} Call memory_wait \
         with free_gb: {} (the {} GB floor plus about {} GB for this {}) and end your turn, and PPM wakes you once that \
         much is free (without that tool, end your turn and say what is waiting). Or run less at once (for jest: \
         --maxWorkers=1, and no --max-old-space-size above 4096).",
        gb1(free_mb),
        fmt_gb_number(block_gb),
        fmt_gb_number(needs_gb(block_gb, job.estimate_gb)),
        fmt_gb_number(block_gb),
        fmt_gb_number(job.estimate_gb),
        job.label,
    )
}

fn no_room_message(free_mb: i64, block_gb: f64, job: &HeavyJob) -> String {
    format!(
        "PPM held this command: the machine has {} GB of memory free, and this {} is expected to take about {} GB, which \
         would leave less than the {} GB PPM keeps free. Nothing else heavy is running to wait for. {DO_NOT_POLL} Call \
         memory_wait with free_gb: {} and end your turn, and PPM wakes you once that much is free (without that tool, end \
         your turn and say what is waiting). Or run less at once (for jest: --maxWorkers=1, and no --max-old-space-size \
         above 4096).",
        gb1(free_mb),
        job.label,
        fmt_gb_number(job.estimate_gb),
        fmt_gb_number(block_gb),
        fmt_gb_number(needs_gb(block_gb, job.estimate_gb)),
    )
}

impl Ledger {
    /// Notes the heavy processes running now: new pids get the time they were first seen, gone ones are forgotten.
    pub fn observe_processes(&mut self, procs: &[HeavyProc], now: i64) {
        self.seen.retain(|pid, _| procs.iter().any(|p| p.pid == *pid));
        for p in procs {
            self.seen.entry(p.pid).or_insert(now);
        }
    }

    /// Notes a reading of free memory against every lease held now.
    pub fn observe_free(&mut self, free_mb: Option<i64>) {
        let Some(mb) = free_mb else { return };
        for l in &mut self.leases {
            l.lowest_free_mb = Some(l.lowest_free_mb.map_or(mb, |low| low.min(mb)));
        }
    }

    /// The heavy processes no lease accounts for. A lease claims every process of its family first seen since it was
    /// given (less `CLAIM_MARGIN_MS`): the tool, the shell or shim around it, the runner a package script starts. A
    /// process already running before any lease stays outside. The price: a terminal's job of the same family started
    /// while a lease is held is taken for that lease's.
    pub fn outside(&self, procs: &[HeavyProc]) -> Vec<OutsideJob> {
        let mut out = Vec::new();
        for p in procs {
            let first_seen = self.seen.get(&p.pid).copied().unwrap_or(0);
            let claimed = self
                .leases
                .iter()
                .any(|l| family(l.kind) == family(p.kind) && first_seen >= l.admitted_at - CLAIM_MARGIN_MS);
            if !claimed {
                out.push(OutsideJob { pid: p.pid, kind: p.kind, cmdline: short(&p.cmdline, 160), first_seen });
            }
        }
        out
    }

    fn has_lease(&self, session: &str, call_id: &str) -> bool {
        self.leases.iter().any(|l| l.session_id == session && l.call_id.as_deref() == Some(call_id))
    }

    /// Whether a call's result already came back with no lease to let go.
    pub fn is_finished(&self, session: &str, call_id: &str) -> bool {
        self.finished.iter().any(|(s, c)| s == session && c == call_id)
    }

    fn note_finished(&mut self, session: &str, call_id: &str) {
        if self.is_finished(session, call_id) {
            return;
        }
        if self.finished.len() >= FINISHED_KEPT {
            self.finished.pop_front();
        }
        self.finished.push_back((session.to_owned(), call_id.to_owned()));
    }

    /// Memory (MB) the jobs still starting have not taken yet.
    fn outstanding_mb(&self, outside: &[OutsideJob], now: i64) -> f64 {
        let leases: f64 = self
            .leases
            .iter()
            .filter(|l| now - l.admitted_at < l.kind.ramp_ms())
            .map(|l| l.estimate_gb * MB_PER_GB)
            .sum();
        let others: f64 = outside
            .iter()
            .filter(|o| now - o.first_seen < o.kind.ramp_ms())
            .map(|o| o.kind.estimate_gb() * MB_PER_GB)
            .sum();
        leases + others
    }

    /// What a waiter waits behind, for its refusal and the Assistant.
    fn running_text(&self, outside: &[OutsideJob], now: i64) -> String {
        let mut parts: Vec<String> = self
            .leases
            .iter()
            .take(3)
            .map(|l| format!("a {} in chat {} ({}, {} min)", l.label, short(&l.session_id, 8), l.project, mins(now - l.admitted_at)))
            .collect();
        parts.extend(outside.iter().take(3).map(|o| format!("pid {}: {}", o.pid, short(&o.cmdline, 117))));
        if parts.is_empty() {
            "the jobs ahead of it in the queue".into()
        } else {
            parts.join("; ")
        }
    }

    pub fn enqueue(&mut self, req: &HeavyRequest, job: &HeavyJob, command: String, now: i64) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.waiting.push(Waiter {
            id,
            call_id: req.call_id.clone().filter(|c| !c.is_empty()),
            session_id: req.session_id.clone(),
            project: req.project.clone(),
            kind: job.kind,
            label: job.label.clone(),
            estimate_gb: job.estimate_gb,
            command,
            since: now,
        });
        id
    }

    pub fn leave_queue(&mut self, waiter: u64) {
        self.waiting.retain(|w| w.id != waiter);
    }

    /// The decision for one waiter: admit, hold, or refuse (`waited_ms` since it asked).
    pub fn decide(&self, waiter: u64, job: &HeavyJob, procs: &[HeavyProc], r: &Reading, waited_ms: i64) -> Verdict {
        if let Some(mb) = r.free_mb {
            if below_free_gb(mb, r.block_gb) {
                return Verdict::Refuse(low_memory_message(mb, r.block_gb, job));
            }
        }
        let outside = self.outside(procs);
        let active = self.leases.len() + outside.len();
        let first = self.waiting.first().is_none_or(|w| w.id == waiter);
        let fits = match r.free_mb {
            Some(mb) if r.block_gb > 0.0 => {
                mb as f64 - self.outstanding_mb(&outside, r.now) - job.estimate_gb * MB_PER_GB >= r.block_gb * MB_PER_GB
            }
            _ => true,
        };
        if active == 0 && first && !fits {
            // Nothing running could give memory back: waiting in the queue would only time out.
            return Verdict::Refuse(no_room_message(r.free_mb.unwrap_or(0), r.block_gb, job));
        }
        if first && fits && (r.max_parallel == 0 || (active as u64) < r.max_parallel) {
            return Verdict::Admit;
        }
        let behind = if !first {
            let ahead = self.waiting.iter().take_while(|w| w.id != waiter).count();
            if active == 0 {
                format!("{ahead} job(s) ahead of it in the queue")
            } else {
                format!("{ahead} job(s) ahead of it in the queue, and {}", self.running_text(&outside, r.now))
            }
        } else {
            self.running_text(&outside, r.now)
        };
        if waited_ms < HEAVY_QUEUE_WAIT_MS {
            return Verdict::Hold(behind);
        }
        let at_a_time = match r.max_parallel {
            0 => "heavy jobs (tests, type checks, builds, e2e, model runs) on this machine run with memory held for each".to_owned(),
            1 => "only one heavy job (tests, type checks, builds, e2e, model runs) runs on this machine at a time".to_owned(),
            n => format!(
                "heavy jobs (tests, type checks, builds, e2e, model runs) on this machine run at most {n} at a time, with memory \
                 held for each"
            ),
        };
        let needs = fmt_gb_number(needs_gb(r.block_gb, job.estimate_gb));
        Verdict::Refuse(format!(
            "PPM held this command: {at_a_time}, and after {} min it is still behind {behind}. {DO_NOT_POLL} Try again once \
             that has finished, or call memory_wait with free_gb: {needs} and end your turn, and PPM wakes you once that \
             much is free (without that tool, end your turn and say what is waiting).",
            mins(waited_ms)
        ))
    }

    /// Admits a waiter: it leaves the queue and holds a lease.
    pub fn admit(&mut self, waiter: u64, req: &HeavyRequest, job: &HeavyJob, free_mb: Option<i64>, now: i64) -> u64 {
        let command = self.waiting.iter().find(|w| w.id == waiter).map(|w| w.command.clone()).unwrap_or_default();
        self.leave_queue(waiter);
        self.next_id += 1;
        let id = self.next_id;
        self.leases.push(Lease {
            id,
            session_id: req.session_id.clone(),
            project: req.project.clone(),
            provider: req.provider.clone(),
            call_id: req.call_id.clone().filter(|c| !c.is_empty()),
            kind: job.kind,
            label: job.label.clone(),
            estimate_gb: job.estimate_gb,
            command,
            admitted_at: now,
            free_at_start_mb: free_mb,
            lowest_free_mb: free_mb,
            background: req.background,
            detached: false,
        });
        id
    }

    /// A call's result came back: its lease goes, unless it is a background command that runs on. A result for a call
    /// with no lease is remembered, so a check still waiting for it gives up instead of taking one.
    pub fn call_finished(&mut self, session: &str, call_id: &str) -> Option<Lease> {
        let Some(i) = self.leases.iter().position(|l| l.session_id == session && l.call_id.as_deref() == Some(call_id)) else {
            self.note_finished(session, call_id);
            return None;
        };
        if self.leases[i].background && !self.leases[i].detached {
            self.leases[i].detached = true;
            return None;
        }
        Some(self.leases.remove(i))
    }

    /// A background command's task ended: its lease goes.
    pub fn task_ended(&mut self, session: &str, call_id: &str) -> Option<Lease> {
        let i = self.leases.iter().position(|l| l.session_id == session && l.call_id.as_deref() == Some(call_id))?;
        Some(self.leases.remove(i))
    }

    /// A chat's turn ended (finished or interrupted): every lease of its calls goes, except a background command's
    /// whose result came back (it runs on until its task ends). A call the CLI gave up on without a result is let go
    /// here at the latest. A check still waiting is left alone: it may be a background subagent's, which outlives the
    /// turn; if it was given up on, the next turn's end or the chat loop's lets its lease go.
    pub fn turn_ended(&mut self, session: &str) -> Vec<Lease> {
        let (gone, kept): (Vec<Lease>, Vec<Lease>) =
            std::mem::take(&mut self.leases).into_iter().partition(|l| l.session_id == session && !l.detached);
        self.leases = kept;
        gone
    }

    pub fn release_session(&mut self, session: &str) -> Vec<Lease> {
        let (gone, kept): (Vec<Lease>, Vec<Lease>) = std::mem::take(&mut self.leases).into_iter().partition(|l| l.session_id == session);
        self.leases = kept;
        gone
    }

    pub fn expire(&mut self, now: i64) -> Vec<Lease> {
        let (gone, kept): (Vec<Lease>, Vec<Lease>) =
            std::mem::take(&mut self.leases).into_iter().partition(|l| now - l.admitted_at >= LEASE_MAX_MS);
        self.leases = kept;
        gone
    }
}

/// The line a release writes to ppm.log: the estimate beside what was measured, for tuning the table.
pub fn release_line(l: &Lease, why: &str, now: i64) -> String {
    let free = |mb: Option<i64>| mb.map(|m| format!("{} GB", gb1(m))).unwrap_or_else(|| "unknown".into());
    let drop = match (l.free_at_start_mb, l.lowest_free_mb) {
        (Some(a), Some(b)) => format!("{} GB", gb1((a - b).max(0))),
        _ => "unknown".into(),
    };
    format!(
        "released session={} provider={} kind={:?} label=\"{}\" estimate={} GB held={}s why={why}: free {} at start, lowest {} \
         (drop {drop})",
        l.session_id,
        l.provider,
        l.kind,
        l.label,
        fmt_gb_number(l.estimate_gb),
        ((now - l.admitted_at) / 1000).max(0),
        free(l.free_at_start_mb),
        free(l.lowest_free_mb),
    )
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The heavy processes running now, other than this server.
pub fn heavy_processes() -> Vec<HeavyProc> {
    let own = std::process::id();
    list_command_lines()
        .into_iter()
        .filter(|p| p.pid != own)
        .filter_map(|p| heavy_process_kind(&p.cmdline).map(|kind| HeavyProc { pid: p.pid, kind, cmdline: p.cmdline }))
        .collect()
}

/// Process command lines can carry what anyone typed (a token in an argument): through the vault's scrubber and
/// PPM's command scrubber, whole, before they are shortened, as everything a chat or the Assistant is shown.
pub fn scrub_procs(server: &Server, procs: Vec<HeavyProc>) -> Vec<HeavyProc> {
    procs
        .into_iter()
        .map(|mut p| {
            let scrubbed = crate::assistant::restart_scan::scrub_command(&p.cmdline);
            p.cmdline = short(&server.vault.scrubber.scrub(&scrubbed, None), 300);
            p
        })
        .collect()
}

/// Reads free memory (MB) and the heavy processes running: the machine's own unless a test stands in.
type MachineReader = fn() -> (Option<i64>, Vec<HeavyProc>);

fn read_machine() -> (Option<i64>, Vec<HeavyProc>) {
    (read_system_commit().map(|c| c.free_mb), heavy_processes())
}

#[derive(Default)]
struct Inner {
    ledger: std::sync::Mutex<Ledger>,
    changed: Notify,
    machine: Option<MachineReader>,
}

/// The live, machine-wide heavy-job queue (one per server; every chat's shell calls go through it).
#[derive(Clone, Default)]
pub struct HeavyCommandGate(Arc<Inner>);

/// Takes a waiter out of the queue however its check ends (answered, cancelled, or its task dropped).
struct InQueue<'a> {
    gate: &'a HeavyCommandGate,
    id: u64,
}

impl Drop for InQueue<'_> {
    fn drop(&mut self) {
        // Even from a poisoned lock: a waiter left first in line would hold up everyone behind it.
        self.gate.lock().leave_queue(self.id);
        self.gate.0.changed.notify_waiters();
    }
}

impl HeavyCommandGate {
    /// A gate that reads the machine through `reader` (tests).
    #[cfg(test)]
    pub(crate) fn with_machine(reader: MachineReader) -> HeavyCommandGate {
        HeavyCommandGate(Arc::new(Inner { machine: Some(reader), ..Default::default() }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.0.ledger.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn released(&self, gone: Vec<Lease>, why: &str) {
        if gone.is_empty() {
            return;
        }
        let now = now_ms();
        for l in &gone {
            log_info!("heavy-gate", "{}", release_line(l, why, now));
        }
        self.0.changed.notify_waiters();
    }

    /// Returns `None` to let the command run (holding a lease when it is heavy), or `Some(reason)` to refuse it.
    /// Returns `None` at once if `cancel` fires while it waits. With the queue switched off nothing waits and no lease
    /// is held: only the floor refuses.
    pub async fn check(&self, server: &Server, req: HeavyRequest, mut cancel: watch::Receiver<bool>) -> Option<String> {
        let settings = QueueSettings::read_or_default(server).await;
        if !settings.enabled && settings.block_gb <= 0.0 {
            return None;
        }
        let (command, cwd) = (req.command.clone(), req.cwd.clone());
        let job = match tokio::task::spawn_blocking(move || heavy_job_for(&command, cwd.as_deref())).await {
            Ok(job) => job?,
            // The classifier failed (a panic): held as a package script rather than let through unseen.
            Err(e) => {
                log_warn!("heavy-gate", "session={} could not classify a command ({e}): held as heavy", req.session_id);
                HeavyJob::of(HeavyKind::ScriptGoal, &req.command, "command PPM could not classify")
            }
        };
        let call = req.call_id.clone().filter(|c| !c.is_empty());
        {
            // The same call checked twice (two hooks, or a card approved after a hook already let it in) holds one lease.
            let ledger = self.lock();
            if let Some(c) = call.as_deref() {
                if ledger.has_lease(&req.session_id, c) || ledger.is_finished(&req.session_id, c) {
                    return None;
                }
            }
        }
        if !settings.enabled {
            return self.floor_only(&settings, &req, &job).await;
        }
        let shown = {
            let scrubbed = crate::assistant::restart_scan::scrub_command(&req.command);
            short(&server.vault.scrubber.scrub(&scrubbed, Some(&req.session_id)), 160)
        };
        let started = now_ms();
        let id = self.lock().enqueue(&req, &job, shown, started);
        let _in_queue = InQueue { gate: self, id };
        loop {
            if *cancel.borrow() {
                return None;
            }
            // Listening before reading, so a lease let go while this one reads and decides still wakes it.
            let notified = self.0.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let settings = QueueSettings::read_or_default(server).await;
            if !settings.enabled {
                // Switched off while it waited: `_in_queue` takes it out of the line.
                return self.floor_only(&settings, &req, &job).await;
            }
            let QueueSettings { block_gb, max_parallel, .. } = settings;
            let reader = self.0.machine.unwrap_or(read_machine);
            let (free_mb, procs) = tokio::task::spawn_blocking(reader).await.unwrap_or((None, Vec::new()));
            let procs = scrub_procs(server, procs);
            if *cancel.borrow() {
                return None;
            }
            let verdict = {
                let mut ledger = self.lock();
                // Its result came back while it waited (the CLI gave up on the call): nothing to run, nothing to hold.
                if call.as_deref().is_some_and(|c| ledger.is_finished(&req.session_id, c)) {
                    return None;
                }
                let now = now_ms();
                ledger.observe_processes(&procs, now);
                ledger.observe_free(free_mb);
                let reading = Reading { free_mb, block_gb, max_parallel, now };
                let v = ledger.decide(id, &job, &procs, &reading, now - started);
                if v == Verdict::Admit {
                    ledger.admit(id, &req, &job, free_mb, now);
                }
                v
            };
            match verdict {
                Verdict::Admit => {
                    log_info!(
                        "heavy-gate",
                        "admitted session={} provider={} kind={:?} label=\"{}\" estimate={} GB free={} after {}s",
                        req.session_id,
                        req.provider,
                        job.kind,
                        job.label,
                        fmt_gb_number(job.estimate_gb),
                        free_mb.map(gb1).unwrap_or_else(|| "unknown".into()),
                        (now_ms() - started) / 1000
                    );
                    return None;
                }
                Verdict::Refuse(reason) => {
                    log_info!("heavy-gate", "refused session={} kind={:?} after {}s", req.session_id, job.kind, (now_ms() - started) / 1000);
                    return Some(reason);
                }
                Verdict::Hold(_) => {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(HEAVY_QUEUE_POLL_MS as u64)) => {}
                        _ = &mut notified => {}
                        changed = cancel.changed() => {
                            // A dropped sender is the chat's loop gone: nothing is left to answer.
                            if changed.is_err() || *cancel.borrow() {
                                return None;
                            }
                        }
                    }
                }
            }
        }
    }

    /// The queue switched off: the command runs, unless free memory is under the floor.
    async fn floor_only(&self, settings: &QueueSettings, req: &HeavyRequest, job: &HeavyJob) -> Option<String> {
        let reader = self.0.machine.unwrap_or(read_machine);
        let (free_mb, _) = tokio::task::spawn_blocking(reader).await.unwrap_or((None, Vec::new()));
        let mb = free_mb.filter(|mb| below_free_gb(*mb, settings.block_gb))?;
        log_info!("heavy-gate", "refused session={} kind={:?} under the floor, the queue is off", req.session_id, job.kind);
        Some(low_memory_message(mb, settings.block_gb, job))
    }

    /// A call's result came back (Claude's `tool_result`, Codex's `item/completed`).
    pub fn call_finished(&self, session: &str, call_id: &str) {
        if call_id.is_empty() {
            return;
        }
        let gone = self.lock().call_finished(session, call_id);
        self.released(gone.into_iter().collect(), "done");
        // A check still waiting for this call wakes and leaves the queue.
        self.0.changed.notify_waiters();
    }

    /// A background command's task ended.
    pub fn task_ended(&self, session: &str, call_id: &str) {
        if call_id.is_empty() {
            return;
        }
        let gone = self.lock().task_ended(session, call_id);
        self.released(gone.into_iter().collect(), "background task ended");
    }

    /// A chat's turn ended: its calls' leases go, but a background command's that runs on.
    pub fn turn_ended(&self, session: &str) {
        let gone = self.lock().turn_ended(session);
        self.released(gone, "turn ended");
    }

    /// Every lease of a chat whose loop ended goes.
    pub fn release_session(&self, session: &str, why: &str) {
        let gone = self.lock().release_session(session);
        self.released(gone, why);
    }

    /// The memory guard's beat: notes free memory against each lease, drops leases past `LEASE_MAX_MS`.
    pub fn pulse(&self, free_mb: Option<i64>) {
        let gone = {
            let mut l = self.lock();
            l.observe_free(free_mb);
            l.expire(now_ms())
        };
        self.released(gone, "held too long");
    }

    /// What the queue holds now, for the PPM Assistant's `heavy_queue`.
    pub(crate) fn snapshot(&self, procs: &[HeavyProc], free_mb: Option<i64>, settings: &QueueSettings) -> Value {
        let mut ledger = self.lock();
        let now = now_ms();
        ledger.observe_processes(procs, now);
        let outside = ledger.outside(procs);
        let iso = |ms: i64| jiff::Timestamp::from_millisecond(ms).map(|t| t.to_string()).unwrap_or_default();
        let running: Vec<Value> = ledger
            .leases
            .iter()
            .map(|l| {
                let ramp_left = (l.kind.ramp_ms() - (now - l.admitted_at)).max(0);
                json!({
                    "sessionId": l.session_id, "project": l.project, "provider": l.provider, "kind": l.kind.label(),
                    "label": l.label, "estimateGb": l.estimate_gb, "since": iso(l.admitted_at),
                    "startingForSeconds": ramp_left / 1000, "background": l.background, "command": l.command,
                })
            })
            .collect();
        let waiting: Vec<Value> = ledger
            .waiting
            .iter()
            .enumerate()
            .map(|(i, w)| {
                json!({
                    "position": i + 1, "sessionId": w.session_id, "project": w.project, "kind": w.kind.label(),
                    "label": w.label, "estimateGb": w.estimate_gb, "waitingSeconds": (now - w.since) / 1000,
                    "command": w.command,
                })
            })
            .collect();
        let others: Vec<Value> = outside
            .iter()
            .map(|o| json!({"pid": o.pid, "kind": o.kind.label(), "seenSince": iso(o.first_seen), "commandLine": o.cmdline}))
            .collect();
        json!({
            "enabled": settings.enabled,
            "freeGb": free_mb.map(|mb| (mb as f64 / MB_PER_GB * 10.0).round() / 10.0),
            "floorGb": settings.block_gb,
            "maxParallel": settings.max_parallel,
            "running": running,
            "waiting": waiting,
            "outsideProcesses": others,
        })
    }
}

/// Lets go of a chat's leases when the loop that ran its CLI ends, however it ends.
pub struct SessionLeases {
    pub gate: HeavyCommandGate,
    pub session_id: String,
}

impl Drop for SessionLeases {
    fn drop(&mut self) {
        self.gate.release_session(&self.session_id, "chat loop ended");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: i64 = 1024;

    fn job(kind: HeavyKind) -> HeavyJob {
        HeavyJob { kind, estimate_gb: kind.estimate_gb(), label: kind.label().to_owned() }
    }

    fn req(session: &str, call: &str) -> HeavyRequest {
        HeavyRequest {
            command: "npx tsc --noEmit".into(),
            session_id: session.into(),
            project: "pex".into(),
            provider: "claude".into(),
            call_id: Some(call.into()),
            ..Default::default()
        }
    }

    fn reading(free_gb: i64, now: i64) -> Reading {
        Reading { free_mb: Some(free_gb * GB), block_gb: 10.0, max_parallel: 1, now }
    }

    /// The 24/12 case: two chats ask at the same moment with 14 GB free; before, both read 14 GB and both started.
    #[test]
    fn two_jobs_asking_together_do_not_both_start() {
        let mut l = Ledger::default();
        let tsc = job(HeavyKind::TypeCheck);
        let a = l.enqueue(&req("pex", "a"), &tsc, "npx tsc".into(), 0);
        let b = l.enqueue(&req("nxsys", "b"), &tsc, "npx tsc".into(), 0);
        assert_eq!(l.decide(a, &tsc, &[], &reading(14, 0), 0), Verdict::Admit);
        l.admit(a, &req("pex", "a"), &tsc, Some(14 * GB), 0);
        // The reading has not moved yet: b still sees 14 GB, and is held.
        assert!(matches!(l.decide(b, &tsc, &[], &reading(14, 1_000), 1_000), Verdict::Hold(_)));
        // Even with two at a time allowed, 14 − 3 (still starting) − 3 < 10: held for room.
        let two = Reading { max_parallel: 2, ..reading(14, 1_000) };
        assert!(matches!(l.decide(b, &tsc, &[], &two, 1_000), Verdict::Hold(_)));
        // With 17 GB free and two allowed, it fits beside the first.
        let roomy = Reading { max_parallel: 2, ..reading(17, 1_000) };
        assert_eq!(l.decide(b, &tsc, &[], &roomy, 1_000), Verdict::Admit);
    }

    #[test]
    fn a_lease_let_go_lets_the_next_start_and_a_started_job_is_not_held_twice() {
        let mut l = Ledger::default();
        let tsc = job(HeavyKind::TypeCheck);
        let a = l.enqueue(&req("pex", "a"), &tsc, String::new(), 0);
        l.admit(a, &req("pex", "a"), &tsc, Some(20 * GB), 0);
        let b = l.enqueue(&req("nxsys", "b"), &tsc, String::new(), 0);
        let two = |free, now| Reading { max_parallel: 2, ..reading(free, now) };
        // While a starts, its 3 GB are held on top of the reading: 15 − 3 − 3 < 10.
        assert!(matches!(l.decide(b, &tsc, &[], &two(15, 60_000), 60_000), Verdict::Hold(_)));
        // After its ramp, a's memory is in the reading itself and is not held again.
        assert_eq!(l.decide(b, &tsc, &[], &two(15, 181_000), 181_000), Verdict::Admit);
        // With one at a time, b waits for a's result, then starts.
        assert!(matches!(l.decide(b, &tsc, &[], &reading(20, 181_000), 181_000), Verdict::Hold(_)));
        let gone = l.call_finished("pex", "a").expect("released");
        assert_eq!(gone.call_id.as_deref(), Some("a"));
        assert_eq!(l.decide(b, &tsc, &[], &reading(20, 182_000), 182_000), Verdict::Admit);
    }

    #[test]
    fn under_the_floor_it_refuses_at_once_with_memory_wait_as_before() {
        let mut l = Ledger::default();
        let jest = job(HeavyKind::TestRunner);
        let a = l.enqueue(&req("x", "a"), &jest, String::new(), 0);
        let Verdict::Refuse(r) = l.decide(a, &jest, &[], &reading(5, 0), 0) else { panic!() };
        assert!(r.contains("5.0 GB of memory free (under 10 GB)"), "{r}");
        assert!(r.contains("Call memory_wait"), "{r}");
        assert!(r.contains("Call memory_wait with free_gb: 14 (the 10 GB floor plus about 4 GB for this test runner)"), "{r}");
        assert!(r.contains("--maxWorkers=1"), "{r}");
        // A floor of 0 holds nothing for memory.
        let off = Reading { block_gb: 0.0, ..reading(1, 0) };
        assert_eq!(l.decide(a, &jest, &[], &off, 0), Verdict::Admit);
        // Free memory unknown: only the count decides.
        let unknown = Reading { free_mb: None, ..reading(0, 0) };
        assert_eq!(l.decide(a, &jest, &[], &unknown, 0), Verdict::Admit);
    }

    #[test]
    fn a_job_that_does_not_fit_with_nothing_running_is_refused_at_once() {
        let mut l = Ledger::default();
        let ml = job(HeavyKind::PythonMl);
        let a = l.enqueue(&req("video", "a"), &ml, String::new(), 0);
        let Verdict::Refuse(r) = l.decide(a, &ml, &[], &reading(15, 0), 0) else { panic!() };
        assert!(r.contains("this python model is expected to take about 8 GB"), "{r}");
        assert!(r.contains("Call memory_wait with free_gb: 18 and end your turn"), "{r}");
        assert_eq!(l.decide(a, &ml, &[], &reading(18, 0), 0), Verdict::Admit);
    }

    #[test]
    fn heavy_processes_it_did_not_start_count_and_are_held_while_they_start() {
        let mut l = Ledger::default();
        let tsc = job(HeavyKind::TypeCheck);
        let whisper = vec![HeavyProc { pid: 77, kind: HeavyKind::PythonMl, cmdline: "python -m whisper a.mp3".into() }];
        l.observe_processes(&whisper, 0);
        let a = l.enqueue(&req("pex", "a"), &tsc, String::new(), 0);
        // One at a time: the Whisper run holds the machine (the cost of a limit of 1).
        let Verdict::Hold(behind) = l.decide(a, &tsc, &whisper, &reading(30, 10_000), 10_000) else { panic!() };
        assert!(behind.contains("pid 77: python -m whisper a.mp3"), "{behind}");
        // Two at a time: while Whisper starts its 8 GB are held (30 − 8 − 3 ≥ 10 fits; 20 − 8 − 3 does not).
        let two = |free, now| Reading { max_parallel: 2, ..reading(free, now) };
        assert_eq!(l.decide(a, &tsc, &whisper, &two(30, 10_000), 10_000), Verdict::Admit);
        assert!(matches!(l.decide(a, &tsc, &whisper, &two(20, 10_000), 10_000), Verdict::Hold(_)));
        assert_eq!(l.decide(a, &tsc, &whisper, &two(20, 301_000), 301_000), Verdict::Admit, "past its ramp");
        // A process a lease of its kind accounts for is not counted again.
        l.admit(a, &req("pex", "a"), &tsc, Some(30 * GB), 400_000);
        let both = vec![whisper[0].clone(), HeavyProc { pid: 78, kind: HeavyKind::TypeCheck, cmdline: "node tsc".into() }];
        l.observe_processes(&both, 400_000);
        assert_eq!(l.outside(&both).iter().map(|o| o.pid).collect::<Vec<_>>(), vec![77]);
        // A pid gone from the list is forgotten.
        l.observe_processes(&[], 500_000);
        assert!(l.seen.is_empty());
    }

    /// One job is one job: `npm test` (a package script) runs jest, a shell or a `.cmd` shim wraps it; all of them
    /// started with the lease and are its own. A process running before the lease, or of another family, is not.
    #[test]
    fn a_lease_claims_the_processes_that_started_with_it() {
        let mut l = Ledger::default();
        let script = job(HeavyKind::ScriptGoal);
        let older = HeavyProc { pid: 5, kind: HeavyKind::TypeCheck, cmdline: "node tsc --noEmit".into() };
        l.observe_processes(std::slice::from_ref(&older), 0);
        let w = l.enqueue(&req("pex", "a"), &script, String::new(), 10_000);
        l.admit(w, &req("pex", "a"), &script, Some(30 * GB), 10_000);
        let procs = vec![
            older.clone(),
            HeavyProc { pid: 6, kind: HeavyKind::BunTest, cmdline: "bash -c bun test".into() },
            HeavyProc { pid: 7, kind: HeavyKind::TestRunner, cmdline: "node jest.js".into() },
            HeavyProc { pid: 8, kind: HeavyKind::PythonMl, cmdline: "python -m whisper a.mp3".into() },
        ];
        l.observe_processes(&procs, 12_000);
        assert_eq!(l.outside(&procs).iter().map(|o| o.pid).collect::<Vec<_>>(), vec![5, 8]);
        // A process first seen a moment before the lease was given is still its start-up.
        l.observe_processes(&[], 13_000);
        l.observe_processes(&procs[1..2], 6_000);
        assert!(l.outside(&procs[1..2]).is_empty());
    }

    /// A turn that ends (finished or interrupted) lets its calls' leases go even when the CLI sent no result for them;
    /// a background command that runs on keeps its lease, and another chat's leases are untouched.
    #[test]
    fn a_turn_that_ends_lets_its_calls_leases_go_without_their_results() {
        let mut l = Ledger::default();
        let tsc = job(HeavyKind::TypeCheck);
        let lease = |l: &mut Ledger, r: HeavyRequest| {
            let w = l.enqueue(&r, &tsc, String::new(), 0);
            l.admit(w, &r, &tsc, Some(30 * GB), 0);
        };
        lease(&mut l, req("s1", "no-result"));
        let mut bg = req("s1", "bg");
        bg.background = true;
        lease(&mut l, bg);
        assert!(l.call_finished("s1", "bg").is_none(), "the background command runs on");
        lease(&mut l, req("s2", "other"));
        let gone = l.turn_ended("s1");
        assert_eq!(gone.iter().map(|g| g.call_id.clone().unwrap()).collect::<Vec<_>>(), vec!["no-result".to_owned()]);
        let left: Vec<_> = l.leases.iter().map(|x| x.call_id.clone().unwrap()).collect();
        assert_eq!(left, vec!["bg".to_owned(), "other".to_owned()]);
        assert!(l.task_ended("s1", "bg").is_some());
    }

    #[test]
    fn a_result_for_a_call_with_no_lease_is_remembered_for_its_waiting_check() {
        let mut l = Ledger::default();
        assert!(l.call_finished("pex", "gone").is_none());
        assert!(l.is_finished("pex", "gone"));
        assert!(!l.is_finished("other", "gone"), "per chat");
        for i in 0..FINISHED_KEPT + 10 {
            l.call_finished("pex", &format!("c{i}"));
        }
        assert_eq!(l.finished.len(), FINISHED_KEPT, "bounded");
        assert!(!l.is_finished("pex", "gone"), "the oldest go first");
    }

    #[test]
    fn first_come_first_served_and_refused_after_the_wait() {
        let mut l = Ledger::default();
        let tsc = job(HeavyKind::TypeCheck);
        let first = l.enqueue(&req("a", "1"), &tsc, String::new(), 0);
        let second = l.enqueue(&req("b", "2"), &tsc, String::new(), 0);
        let Verdict::Hold(behind) = l.decide(second, &tsc, &[], &reading(30, 0), 0) else { panic!() };
        assert!(behind.starts_with("1 job(s) ahead of it in the queue"), "{behind}");
        l.admit(first, &req("a", "1"), &tsc, Some(30 * GB), 0);
        let Verdict::Refuse(r) = l.decide(second, &tsc, &[], &reading(30, HEAVY_QUEUE_WAIT_MS), HEAVY_QUEUE_WAIT_MS) else {
            panic!()
        };
        assert!(r.contains("only one heavy job"), "{r}");
        assert!(r.contains("after 5 min"), "{r}");
        assert!(r.contains("a type check in chat a (pex, 5 min)"), "{r}");
        assert!(r.contains("call memory_wait with free_gb: 13 and end your turn"), "{r}");
        l.leave_queue(second);
        assert!(l.waiting.is_empty());
    }

    #[test]
    fn background_commands_hold_their_lease_until_their_task_ends_and_chats_and_time_let_go() {
        let mut l = Ledger::default();
        let jest = job(HeavyKind::TestRunner);
        let mut bg = req("pex", "bg");
        bg.background = true;
        let w = l.enqueue(&bg, &jest, String::new(), 0);
        l.admit(w, &bg, &jest, Some(20 * GB), 0);
        assert!(l.call_finished("pex", "bg").is_none(), "the result of a background command comes at once");
        assert_eq!(l.leases.len(), 1);
        assert!(l.task_ended("pex", "bg").is_some());
        assert!(l.leases.is_empty());

        let w = l.enqueue(&req("pex", "x"), &jest, String::new(), 0);
        l.admit(w, &req("pex", "x"), &jest, Some(20 * GB), 0);
        let w = l.enqueue(&req("other", "y"), &jest, String::new(), 0);
        l.admit(w, &req("other", "y"), &jest, Some(20 * GB), 0);
        assert!(l.call_finished("other", "x").is_none(), "another chat's call of the same id is not this one");
        assert_eq!(l.release_session("pex").len(), 1);
        assert_eq!(l.expire(LEASE_MAX_MS - 1).len(), 0);
        assert_eq!(l.expire(LEASE_MAX_MS).len(), 1);
        assert!(l.leases.is_empty());
    }

    #[test]
    fn a_release_logs_the_estimate_beside_the_lowest_free_memory_seen() {
        let mut l = Ledger::default();
        let tsc = job(HeavyKind::TypeCheck);
        let w = l.enqueue(&req("pex", "a"), &tsc, String::new(), 0);
        l.admit(w, &req("pex", "a"), &tsc, Some(14 * GB), 0);
        l.observe_free(Some(11 * GB));
        l.observe_free(Some(12 * GB));
        let gone = l.call_finished("pex", "a").unwrap();
        let line = release_line(&gone, "done", 72_000);
        assert!(line.contains("kind=TypeCheck"), "{line}");
        assert!(line.contains("estimate=3 GB held=72s why=done"), "{line}");
        assert!(line.contains("free 14.0 GB at start, lowest 11.0 GB (drop 3.0 GB)"), "{line}");
    }

    fn roomy() -> (Option<i64>, Vec<HeavyProc>) {
        (Some(30 * GB), Vec::new())
    }

    fn ask(session: &str, call: &str, command: &str) -> HeavyRequest {
        HeavyRequest { command: command.into(), ..req(session, call) }
    }

    /// The live gate: of two chats asking together only one goes; its result lets the other start; a chat's end lets
    /// its leases go.
    #[tokio::test]
    async fn the_live_gate_lets_one_through_and_the_result_lets_the_next_go() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let gate = HeavyCommandGate::with_machine(roomy);
        let (_cancel, rx) = watch::channel(false);

        assert_eq!(gate.check(&server, ask("s1", "c1", "npx tsc --noEmit"), rx.clone()).await, None);
        let (g2, s2, rx2) = (gate.clone(), server.clone(), rx.clone());
        let second = tokio::spawn(async move { g2.check(&s2, ask("s2", "c2", "npx jest"), rx2).await });
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!second.is_finished(), "one heavy job at a time");
        let snap = gate.snapshot(&[], Some(30 * GB), &QueueSettings { enabled: true, block_gb: 10.0, max_parallel: 1 });
        assert_eq!(snap["running"][0]["sessionId"], "s1");
        assert_eq!(snap["waiting"][0]["sessionId"], "s2");
        assert_eq!(snap["running"][0]["command"], "npx tsc --noEmit");

        gate.call_finished("s1", "c1");
        let answer = tokio::time::timeout(Duration::from_secs(5), second).await.expect("woken by the release").unwrap();
        assert_eq!(answer, None);
        assert_eq!(gate.lock().leases.len(), 1);
        assert!(gate.lock().waiting.is_empty());

        gate.release_session("s2", "test");
        assert!(gate.lock().leases.is_empty());
        // A light command takes nothing.
        assert_eq!(gate.check(&server, ask("s3", "c3", "git status"), rx.clone()).await, None);
        assert!(gate.lock().leases.is_empty());
    }

    #[tokio::test]
    async fn a_cancelled_waiter_or_a_dropped_chat_leaves_the_queue() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let gate = HeavyCommandGate::with_machine(roomy);
        let (_keep, rx) = watch::channel(false);
        assert_eq!(gate.check(&server, ask("s1", "c1", "npx tsc"), rx).await, None);

        let (cancel, rx) = watch::channel(false);
        let (g2, s2) = (gate.clone(), server.clone());
        let waiting = tokio::spawn(async move { g2.check(&s2, ask("s2", "c2", "npx tsc"), rx).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(gate.lock().waiting.len(), 1);
        cancel.send(true).unwrap();
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), waiting).await.unwrap().unwrap(), None);
        assert!(gate.lock().waiting.is_empty());

        // The chat's loop drops its sender without a word: the waiter leaves too, it does not spin.
        let (sender, rx) = watch::channel(false);
        let (g3, s3) = (gate.clone(), server.clone());
        let waiting = tokio::spawn(async move { g3.check(&s3, ask("s3", "c3", "npx tsc"), rx).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(sender);
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), waiting).await.unwrap().unwrap(), None);
        assert!(gate.lock().waiting.is_empty());

        // `SessionLeases` lets a chat's leases go when its loop ends.
        drop(SessionLeases { gate: gate.clone(), session_id: "s1".into() });
        assert!(gate.lock().leases.is_empty());
    }

    /// A call checked twice (Bypass's heavy-gate hook, then the check after a card) holds one lease, not a second wait
    /// behind its own; a call whose result came back while it waited leaves the queue with no lease.
    #[tokio::test]
    async fn the_same_call_holds_one_lease_and_a_call_given_up_on_takes_none() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let gate = HeavyCommandGate::with_machine(roomy);
        let (_keep, rx) = watch::channel(false);
        assert_eq!(gate.check(&server, ask("s1", "c1", "npx tsc"), rx.clone()).await, None);
        let again = tokio::time::timeout(Duration::from_secs(2), gate.check(&server, ask("s1", "c1", "npx tsc"), rx.clone()))
            .await
            .expect("answered at once");
        assert_eq!(again, None);
        assert_eq!(gate.lock().leases.len(), 1);

        let (g2, s2, rx2) = (gate.clone(), server.clone(), rx.clone());
        let waiting = tokio::spawn(async move { g2.check(&s2, ask("s2", "c2", "npx jest"), rx2).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(gate.lock().waiting.len(), 1);
        gate.call_finished("s2", "c2");
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), waiting).await.unwrap().unwrap(), None);
        assert!(gate.lock().waiting.is_empty());
        assert_eq!(gate.lock().leases.len(), 1, "only s1's");
        // Asked again later, a finished call is not held.
        assert_eq!(gate.check(&server, ask("s2", "c2", "npx jest"), rx).await, None);
        assert_eq!(gate.lock().leases.len(), 1);
        // The turn of s1 ends with no result for c1 (an interrupt): its lease goes, and the machine is free again.
        gate.turn_ended("s1");
        assert!(gate.lock().leases.is_empty());
    }

    #[tokio::test]
    async fn under_the_floor_the_live_gate_refuses_with_memory_wait() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let gate = HeavyCommandGate::with_machine(|| (Some(4 * GB), Vec::new()));
        let (_keep, rx) = watch::channel(false);
        let reason = gate.check(&server, ask("s1", "c1", "npx vitest run"), rx).await.expect("refused");
        assert!(reason.contains("only 4.0 GB of memory free (under 10 GB)"), "{reason}");
        assert!(reason.contains("Call memory_wait with free_gb: 14 (the 10 GB floor plus about 4 GB"), "the exact GB to ask for: {reason}");
        assert!(gate.lock().leases.is_empty());
        assert!(gate.lock().waiting.is_empty());
    }

    /// A limit of 0 is no limit: any number run side by side, while each still needs room above the floor.
    #[test]
    fn a_limit_of_0_lets_any_number_run_but_still_keeps_the_floor() {
        let mut l = Ledger::default();
        let tsc = job(HeavyKind::TypeCheck);
        for i in 0..9 {
            let call = format!("c{i}");
            let w = l.enqueue(&req("many", &call), &tsc, String::new(), 0);
            l.admit(w, &req("many", &call), &tsc, Some(60 * GB), 0);
        }
        let w = l.enqueue(&req("more", "x"), &tsc, String::new(), 0);
        // Past every ramp, their memory is in the reading.
        let none = |free| Reading { max_parallel: 0, ..reading(free, 400_000) };
        assert_eq!(l.decide(w, &tsc, &[], &none(30), 0), Verdict::Admit);
        assert!(matches!(l.decide(w, &tsc, &[], &none(12), 0), Verdict::Hold(_)), "12 - 3 is under the floor of 10");
        let Verdict::Refuse(r) = l.decide(w, &tsc, &[], &none(12), HEAVY_QUEUE_WAIT_MS) else { panic!() };
        assert!(!r.contains("only one heavy job") && !r.contains("at most 0"), "{r}");
        assert!(r.contains("memory held for each"), "{r}");
        assert!(matches!(l.decide(w, &tsc, &[], &none(5), 0), Verdict::Refuse(_)), "under the floor");
    }

    async fn store_ai(server: &Server, ai: Value) {
        api::db(server.clone(), move |db| {
            db.execute(
                "INSERT INTO settings(key,value) VALUES('ai',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [ai.to_string()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    }

    /// The queue switched off, with room: a heavy command goes at once beside another, and takes no place in the ledger.
    #[tokio::test]
    async fn switched_off_with_enough_memory_runs_at_once_and_keeps_no_lease() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let gate = HeavyCommandGate::with_machine(roomy);
        let (_keep, rx) = watch::channel(false);
        assert_eq!(gate.check(&server, ask("s1", "c1", "npx tsc --noEmit"), rx.clone()).await, None);
        store_ai(&server, json!({"heavy_queue_enabled": false})).await;
        let second = tokio::time::timeout(Duration::from_secs(5), gate.check(&server, ask("s2", "c2", "npx jest"), rx.clone()))
            .await
            .expect("not held behind the first");
        assert_eq!(second, None);
        assert_eq!(gate.lock().leases.len(), 1, "only the one the queue gave while it was on");
        assert!(gate.lock().waiting.is_empty());

        // On again, a job that started without a lease counts as a process the queue did not start.
        store_ai(&server, json!({"heavy_queue_enabled": true})).await;
        gate.release_session("s1", "test");
        let jest = vec![HeavyProc { pid: 9, kind: HeavyKind::TestRunner, cmdline: "node jest.js".into() }];
        let mut l = gate.lock();
        l.observe_processes(&jest, 0);
        let w = l.enqueue(&req("s3", "c3"), &job(HeavyKind::TypeCheck), String::new(), 0);
        assert!(matches!(l.decide(w, &job(HeavyKind::TypeCheck), &jest, &reading(30, 1_000), 1_000), Verdict::Hold(_)));
    }

    /// The switch leaves the memory hold alone, for a git command whose hook runs a heavy job as for any other; only a
    /// floor of 0 lets everything through.
    #[tokio::test]
    async fn switched_off_under_the_floor_still_refuses_git_hooks_included() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join(".git/hooks")).unwrap();
        std::fs::write(repo.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(repo.path().join(".git/hooks/pre-commit"), "#!/bin/sh\nnpx tsc --noEmit\n").unwrap();
        let commit = || HeavyRequest { cwd: Some(repo.path().to_path_buf()), ..ask("s1", "g1", "git commit -m x") };
        let (_keep, rx) = watch::channel(false);
        let low = HeavyCommandGate::with_machine(|| (Some(4 * GB), Vec::new()));

        store_ai(&server, json!({"heavy_queue_enabled": false})).await;
        for asked in [ask("s1", "c1", "npx jest"), commit()] {
            let reason = low.check(&server, asked, rx.clone()).await.expect("refused under the floor");
            assert!(reason.contains("only 4.0 GB of memory free (under 10 GB)"), "{reason}");
        }
        assert_eq!(low.check(&server, ask("s1", "c2", "git status"), rx.clone()).await, None, "a light command");
        assert!(low.lock().leases.is_empty() && low.lock().waiting.is_empty());

        // With room, the same commit runs at once although another heavy job is running.
        let busy = HeavyCommandGate::with_machine(|| {
            (Some(30 * GB), vec![HeavyProc { pid: 7, kind: HeavyKind::TestRunner, cmdline: "node jest.js".into() }])
        });
        let answer = tokio::time::timeout(Duration::from_secs(5), busy.check(&server, commit(), rx.clone())).await.expect("not held");
        assert_eq!(answer, None);

        store_ai(&server, json!({"heavy_queue_enabled": false, "memory_block_free_gb": 0})).await;
        assert_eq!(low.check(&server, ask("s1", "c3", "npx jest"), rx).await, None, "no floor, no queue");
    }

    /// Switched off while a job waits: at its next look it goes and leaves the line.
    #[tokio::test]
    async fn switching_off_lets_a_waiting_job_go() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let gate = HeavyCommandGate::with_machine(roomy);
        let (_keep, rx) = watch::channel(false);
        assert_eq!(gate.check(&server, ask("s1", "c1", "npx tsc"), rx.clone()).await, None);
        let (g2, s2) = (gate.clone(), server.clone());
        let waiting = tokio::spawn(async move { g2.check(&s2, ask("s2", "c2", "npx jest"), rx).await });
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(gate.lock().waiting.len(), 1);
        store_ai(&server, json!({"heavy_queue_enabled": false})).await;
        // Stands for the 15 s poll: the waiter looks again.
        gate.0.changed.notify_waiters();
        let answer = tokio::time::timeout(Duration::from_secs(5), waiting).await.expect("let go").unwrap();
        assert_eq!(answer, None);
        assert!(gate.lock().waiting.is_empty());
        assert_eq!(gate.lock().leases.len(), 1, "s1's alone");
    }

    #[test]
    fn a_shell_request_names_its_folder_call_and_background() {
        let chat = std::path::Path::new("/w/chat");
        let r = shell_request(&json!({"command": "npx jest", "run_in_background": true}), Some("toolu_1"), chat, Some("/w/sub"), "s", "p", "claude")
            .unwrap();
        assert_eq!(r.cwd.as_deref(), Some(std::path::Path::new("/w/sub")));
        assert_eq!(r.call_id.as_deref(), Some("toolu_1"));
        assert!(r.background);
        let r = shell_request(&json!({"command": "git commit -m x"}), None, chat, Some(""), "s", "p", "codex").unwrap();
        assert_eq!(r.cwd.as_deref(), Some(chat));
        assert!(!r.background && r.call_id.is_none());
        assert!(shell_request(&json!({"command": "ls"}), None, chat, None, "s", "p", "claude").is_none());
        assert!(shell_request(&json!({"file_path": "x"}), None, chat, None, "s", "p", "claude").is_none());
    }

    #[test]
    fn the_parallel_setting_is_a_whole_number_from_0_to_8() {
        assert_eq!(heavy_max_parallel_from_ai(&json!({})), 1);
        assert_eq!(heavy_max_parallel_from_ai(&json!({"heavy_max_parallel": 2})), 2);
        assert_eq!(heavy_max_parallel_from_ai(&json!({"heavy_max_parallel": 0})), 0, "no limit");
        assert_eq!(heavy_max_parallel_from_ai(&json!({"heavy_max_parallel": 9})), 1);
        assert_eq!(heavy_max_parallel_from_ai(&json!({"heavy_max_parallel": 1.5})), 1);
        assert!(heavy_queue_enabled_from_ai(&json!({})), "on when never set");
        assert!(heavy_queue_enabled_from_ai(&json!({"heavy_queue_enabled": "no"})));
        assert!(!heavy_queue_enabled_from_ai(&json!({"heavy_queue_enabled": false})));
        // A machine that still holds what an older build wrote (any chat could write those keys then) queues one at a time.
        let legacy = json!({"heavy_gate_enabled": false, "heavy_jobs_max": 0});
        assert!(heavy_queue_enabled_from_ai(&legacy), "the old switch key is not read");
        assert_eq!(heavy_max_parallel_from_ai(&legacy), 1, "the old limit key is not read");
        assert_eq!(heavy_max_parallel_from_ai(&json!({"heavy_jobs_max": 3, "heavy_max_parallel": 9})), 1);
        assert_eq!(needs_gb(10.0, 3.0), 13.0);
        assert_eq!(needs_gb(0.0, 4.5), 4.5);
    }
}
