//! The Assistant's live state (ppm/404 P2): what PPM reads about this machine and the machines the user watches, shown
//! on every Assistant turn with the time it was read, and through the `machines_status` tool.
//!
//! Why: volatile state kept in the conversation goes out of date ("the Mac is out of battery" hours after it was back),
//! so it is read, not remembered (Anthropic, "Components of agent memory", Nov 2026). And a number alone was misread:
//! the Assistant quoted "10.8 GB free" and still said the machine was short of memory, so each number carries its
//! reading, computed here from the memory guard's own floors ("the warn floor is 6 GB, so the machine is NOT short").
//!
//! A background task refreshes one snapshot every minute; a turn only reads it, so it never waits on a slow reader. A
//! reader that failed is shown as "unknown", never as a guess, and a reading older than five minutes says so.
use super::age_text::{age, user_zone};
use crate::network::tailscale_peers::{self, Peer};
use crate::Server;
use jiff::{tz::TimeZone, Timestamp};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::Duration;

pub(crate) const REFRESH_EVERY: Duration = Duration::from_secs(60);
/// A reading older than this is marked as old in the block.
const OLD_AFTER_MS: i64 = 5 * 60_000;
/// A machine offline longer than this, then online again, is news (`machine_back_news.rs`).
pub(crate) const BACK_AFTER_MS: i64 = 10 * 60_000;
const LOW_DISK_GB: f64 = 5.0;
const MAX_GATES_SHOWN: usize = 3;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Memory {
    /// The figure the memory guard and the chats' gates measure (`metrics::read_system_commit`): free commit on
    /// Windows, free RAM plus free swap on Linux; `None` where the platform has none (macOS).
    pub free_commit_mb: Option<f64>,
    pub commit_limit_mb: Option<f64>,
    pub available_mb: Option<f64>,
    pub total_mb: Option<f64>,
}

/// What the guard's figure is called on this platform.
pub(crate) fn gate_figure_name() -> &'static str {
    if cfg!(windows) { "free commit" } else { "free memory (RAM + swap)" }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Disk {
    pub name: String,
    /// `None` when the drive could not be read in time.
    pub free_mb: Option<f64>,
    pub total_mb: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Machine {
    /// As the user listed it.
    pub name: String,
    /// Tailscale's host name for it, when found.
    pub host: Option<String>,
    /// `None`: not found among the Tailscale peers.
    pub online: Option<bool>,
    /// Since when it is in that state, when known.
    pub since: Option<i64>,
    /// When it came back online after being offline: how long it had been offline.
    pub back_after_ms: Option<i64>,
}

/// One reading and when it was taken; `Err` says why it could not be read.
#[derive(Clone, Debug)]
pub(crate) struct Reading<T> {
    pub at: i64,
    pub value: Result<T, String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot {
    /// This machine's name ("HIEN-PC").
    pub host: String,
    pub memory: Option<Reading<Memory>>,
    pub disks: Option<Reading<Vec<Disk>>>,
    /// `None`: no machine is watched.
    pub machines: Option<Reading<Vec<Machine>>>,
    /// The memory guard's floors in GB (the user's own when set).
    pub warn_gb: f64,
    pub block_gb: f64,
}

/// A chat waiting on its own memory gate (`memory_wait`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Gate {
    pub chat: String,
    pub needs_gb: f64,
    pub since: i64,
}

fn gb(mb: f64) -> String {
    format!("{:.1}", mb / 1024.0)
}

fn floor_text(g: f64) -> String {
    if g.fract() == 0.0 { format!("{g:.0}") } else { format!("{g}") }
}

/// The reading of a memory figure against the memory guard's floors: the one sentence the Assistant must not get wrong.
/// The block floor is checked first, so a warn floor that is off (0) or set below it never reads as "NOT short" while
/// heavy jobs are held.
pub(crate) fn memory_hint(free_gb: f64, warn_gb: f64, block_gb: f64) -> String {
    if block_gb > 0.0 && free_gb < block_gb {
        format!("under the block floor of {} GB: the machine IS short of memory, and heavy jobs are held", floor_text(block_gb))
    } else if warn_gb > 0.0 && free_gb < warn_gb {
        // The warn band is a fact, not a shortage: this machine usually sits in it, and "memory is low" here is what made
        // the Assistant tell the user the machine was out of RAM with 12 GB free.
        let above_block = if block_gb > 0.0 { format!(", above the block floor of {} GB", floor_text(block_gb)) } else { String::new() };
        format!("below the warn floor of {} GB{above_block}: heavy jobs still run, so the machine is NOT short of memory", floor_text(warn_gb))
    } else if warn_gb <= 0.0 && block_gb <= 0.0 {
        "no memory floor is set, so PPM does not judge it".to_owned()
    } else if warn_gb > 0.0 {
        format!("the warn floor is {} GB, so the machine is NOT short of memory", floor_text(warn_gb))
    } else {
        format!("the block floor is {} GB, so the machine is NOT short of memory", floor_text(block_gb))
    }
}

/// "LOW" when a drive has under 5 GB free. A percentage alone would flag a large drive with 24 GB free on every turn.
pub(crate) fn disk_low(free_mb: f64) -> bool {
    free_mb / 1024.0 < LOW_DISK_GB
}

/// The free figure the hint judges: the guard's own figure. Where the platform has none (macOS), nothing is judged.
fn judged_free_mb(m: &Memory) -> Option<(f64, &'static str)> {
    m.free_commit_mb.map(|f| (f, gate_figure_name()))
}

/// Said instead of a verdict where the memory guard measures nothing (macOS).
const NOT_JUDGED: &str = "PPM's memory guard does not measure memory on this platform, so it holds no job for memory";

/// The guard's figure (`metrics::read_system_commit`, what the memory guard and the chats' gates compare against their
/// floors) plus free and total RAM from `system_resources`' memory JSON.
pub(crate) fn memory_from(gate: Option<&crate::metrics::SystemCommit>, ram: Option<&Value>) -> Memory {
    let n = |k: &str| ram.and_then(|v| v.get(k)).and_then(Value::as_f64);
    Memory {
        free_commit_mb: gate.map(|c| c.free_mb as f64),
        commit_limit_mb: gate.map(|c| c.limit_mb as f64),
        available_mb: n("availableMB"),
        total_mb: n("totalMB"),
    }
}

/// Only fixed drives: a network, removable or unknown drive can hang a read, and is not this machine's own space.
pub(crate) fn fixed_drives(list: &[Value]) -> Vec<(String, String)> {
    list.iter()
        .filter(|d| d["kind"].as_str() == Some("fixed"))
        .filter_map(|d| {
            let path = d["path"].as_str().filter(|s| !s.is_empty())?.to_owned();
            let name = d["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(&path).to_owned();
            Some((name, path))
        })
        .collect()
}

fn clock(ms: i64, tz: &TimeZone) -> String {
    Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH).to_zoned(tz.clone()).strftime("%H:%M").to_string()
}

/// "31 min", "8 h 25 min", "14 h", "3 days".
pub(crate) fn duration_text(ms: i64) -> String {
    let m = ms.max(0) / 60_000;
    match (m / 60, m % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) if h < 48 => format!("{h} h"),
        (h, m) if h < 10 => format!("{h} h {m} min"),
        (h, _) if h < 48 => format!("{h} h"),
        (h, _) => format!("{} days", h / 24),
    }
}

/// " at 20:40", plus how old the reading is when it is older than five minutes.
fn measured(at: i64, now: i64, tz: &TimeZone) -> String {
    let old = if now - at > OLD_AFTER_MS { format!(" (old reading, {})", age(now, at)) } else { String::new() };
    format!(" at {}{old}", clock(at, tz))
}

fn memory_line(s: &Snapshot, r: &Reading<Memory>, gates: &[Gate], now: i64, tz: &TimeZone) -> String {
    let m = match &r.value {
        Err(e) => return format!("- {} memory: unknown (could not read: {e}).", s.host),
        Ok(m) => m,
    };
    let mut parts = Vec::new();
    if let (Some(f), Some(l)) = (m.free_commit_mb, m.commit_limit_mb) {
        parts.push(format!("{} GB {} of {} GB", gb(f), gate_figure_name(), gb(l)));
    }
    if let (Some(a), Some(t)) = (m.available_mb, m.total_mb) {
        parts.push(format!("{} GB free RAM of {} GB", gb(a), gb(t)));
    }
    let mut line = format!("- {} memory{}: {}", s.host, measured(r.at, now, tz), if parts.is_empty() { "no figures".to_owned() } else { parts.join(", ") });
    match judged_free_mb(m) {
        Some((free, _)) => line.push_str(&format!("; {}.", memory_hint(free / 1024.0, s.warn_gb, s.block_gb))),
        None => line.push_str(&format!("; {NOT_JUDGED}.")),
    }
    if !gates.is_empty() {
        let shown: Vec<String> = gates
            .iter()
            .take(MAX_GATES_SHOWN)
            .map(|g| format!("{} needs {} GB (waiting {})", g.chat, floor_text(g.needs_gb), duration_text(now - g.since)))
            .collect();
        let more = gates.len().saturating_sub(MAX_GATES_SHOWN);
        line.push_str(&format!(
            " Chats waiting on their own memory gate (their own threshold, not a machine shortage): {}{}.",
            shown.join("; "),
            if more > 0 { format!("; and {more} more") } else { String::new() }
        ));
    }
    line
}

fn disks_line(s: &Snapshot, r: &Reading<Vec<Disk>>, now: i64, tz: &TimeZone) -> Option<String> {
    let disks = match &r.value {
        Err(e) => return Some(format!("- {} disks: unknown (could not read: {e}).", s.host)),
        Ok(d) if d.is_empty() => return None,
        Ok(d) => d,
    };
    let each: Vec<String> = disks
        .iter()
        .map(|d| match d.free_mb {
            None => format!("{} unreadable", d.name),
            Some(f) => {
                let pct = d.total_mb.filter(|t| *t > 0.0).map(|t| format!(" ({:.0}%)", f * 100.0 / t)).unwrap_or_default();
                let of = d.total_mb.map(|t| format!(" of {} GB", gb(t))).unwrap_or_default();
                format!("{} {} GB free{of}{pct}{}", d.name, gb(f), if disk_low(f) { ", LOW" } else { "" })
            }
        })
        .collect();
    Some(format!("- {} disks{}: {}.", s.host, measured(r.at, now, tz), each.join("; ")))
}

/// At most this many lines for the watched machines, so the whole block stays within six lines.
const MAX_MACHINE_LINES: usize = 3;

fn machine_name(m: &Machine) -> String {
    match &m.host {
        Some(h) if !h.eq_ignore_ascii_case(&m.name) => format!("{} ({})", h, m.name),
        _ => m.name.clone(),
    }
}

fn machine_line(m: &Machine, at: &str, now: i64, tz: &TimeZone) -> String {
    let name = machine_name(m);
    match m.online {
        None => format!("- {name}: not found among the Tailscale machines (check the watched_machines setting)."),
        Some(true) => match (m.since, m.back_after_ms) {
            (Some(since), Some(off)) => format!("- {name}{at}: online, back since {} after {} offline.", clock(since, tz), duration_text(off)),
            _ => format!("- {name}{at}: online."),
        },
        Some(false) => match m.since {
            Some(since) => format!("- {name}{at}: OFFLINE since {} ({}).", clock(since, tz), age(now, since)),
            None => format!("- {name}{at}: OFFLINE."),
        },
    }
}

/// A line per watched machine while there are at most three. With more, the online ones share one line
/// ("Online at 20:40: a, b, c"), and only machines offline or not found get a line of their own; past the three-line cap
/// the rest of those share a last line.
fn machine_lines(r: &Reading<Vec<Machine>>, now: i64, tz: &TimeZone) -> Vec<String> {
    let machines = match &r.value {
        Err(e) => return vec![format!("- Watched machines: unknown (could not read Tailscale: {e}).")],
        Ok(m) => m,
    };
    let at = measured(r.at, now, tz);
    if machines.len() <= MAX_MACHINE_LINES {
        return machines.iter().map(|m| machine_line(m, &at, now, tz)).collect();
    }
    let online: Vec<String> = machines.iter().filter(|m| m.online == Some(true)).map(machine_name).collect();
    let others: Vec<&Machine> = machines.iter().filter(|m| m.online != Some(true)).collect();
    let mut lines = Vec::new();
    if !online.is_empty() {
        lines.push(format!("- Online{at}: {}.", online.join(", ")));
    }
    let room = MAX_MACHINE_LINES - lines.len();
    if others.len() <= room {
        lines.extend(others.iter().map(|m| machine_line(m, &at, now, tz)));
    } else {
        lines.extend(others[..room - 1].iter().map(|m| machine_line(m, &at, now, tz)));
        let rest: Vec<String> = others[room - 1..]
            .iter()
            .map(|m| format!("{} ({})", machine_name(m), if m.online.is_none() { "not found" } else { "OFFLINE" }))
            .collect();
        lines.push(format!("- Also offline or not found{at}: {}.", rest.join(", ")));
    }
    lines
}

const LIVE_HEADER: &str = "Live state (read by PPM, not remembered; each line has the time it was read; trust it over anything older in this conversation):";

/// The live-state entry of an Assistant turn, or `None` before the first reading.
pub(crate) fn render(s: &Snapshot, gates: &[Gate], now: i64, zone: Option<&str>) -> Option<String> {
    if s.memory.is_none() && s.disks.is_none() && s.machines.is_none() {
        return None;
    }
    let (tz, _) = user_zone(zone);
    let mut lines = vec![LIVE_HEADER.to_owned()];
    if let Some(r) = &s.memory {
        lines.push(memory_line(s, r, gates, now, &tz));
    }
    if let Some(line) = s.disks.as_ref().and_then(|r| disks_line(s, r, now, &tz)) {
        lines.push(line);
    }
    if let Some(r) = &s.machines {
        lines.extend(machine_lines(r, now, &tz));
    }
    Some(lines.join("\n"))
}

fn iso(ms: i64) -> String {
    Timestamp::from_millisecond(ms).map(|t| t.to_string()).unwrap_or_default()
}

/// What `machines_status` answers: the same readings in full, with the same hints.
pub(crate) fn status_json(s: &Snapshot, gates: &[Gate], now: i64) -> Value {
    let err_or = |at: i64, e: &str| json!({ "measuredAt": iso(at), "error": e });
    let memory = s.memory.as_ref().map(|r| match &r.value {
        Err(e) => err_or(r.at, e),
        Ok(m) => {
            let judged = judged_free_mb(m);
            json!({
                "measuredAt": iso(r.at),
                "freeCommitMB": m.free_commit_mb, "commitLimitMB": m.commit_limit_mb,
                "freeRamMB": m.available_mb, "totalRamMB": m.total_mb,
                "warnFloorGB": s.warn_gb, "blockFloorGB": s.block_gb,
                "judged": judged.map(|(_, what)| what),
                "hint": judged.map_or_else(|| NOT_JUDGED.to_owned(), |(f, _)| memory_hint(f / 1024.0, s.warn_gb, s.block_gb)),
            })
        }
    });
    let disks = s.disks.as_ref().map(|r| match &r.value {
        Err(e) => err_or(r.at, e),
        Ok(list) => json!({
            "measuredAt": iso(r.at),
            "drives": list.iter().map(|d| json!({
                "name": d.name, "freeMB": d.free_mb, "totalMB": d.total_mb,
                "low": d.free_mb.is_some_and(disk_low),
            })).collect::<Vec<_>>(),
        }),
    });
    let machines = s.machines.as_ref().map(|r| match &r.value {
        Err(e) => err_or(r.at, e),
        Ok(list) => json!({
            "measuredAt": iso(r.at),
            "machines": list.iter().map(|m| json!({
                "name": m.name, "tailscaleHost": m.host,
                "state": match m.online { Some(true) => "online", Some(false) => "offline", None => "not found" },
                "since": m.since.map(iso),
                "backAfterMinutes": m.back_after_ms.map(|ms| ms / 60_000),
            })).collect::<Vec<_>>(),
        }),
    });
    json!({
        "host": s.host,
        "memory": memory.unwrap_or_else(|| json!({ "error": "not read yet" })),
        "disks": disks.unwrap_or_else(|| json!({ "error": "not read yet" })),
        "watchedMachines": machines.unwrap_or_else(|| json!({ "note": "No machine is watched: the watched_machines setting (you can set it) lists Tailscale machine names." })),
        "memoryWaits": gates.iter().map(|g| json!({
            "chat": g.chat, "needsGB": g.needs_gb, "since": iso(g.since), "waitingMinutes": (now - g.since).max(0) / 60_000,
            "note": "the chat's own threshold, not a machine shortage",
        })).collect::<Vec<_>>(),
        "note": "Read by PPM; each part has its own measuredAt. Never repeat an older figure from the conversation as current.",
    })
}

// ---- machine state over time (for "since" and the "machine is back" notice) ----

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Track {
    pub online: Option<bool>,
    pub since: Option<i64>,
    pub back_after_ms: Option<i64>,
}

/// The next state of a watched machine from a new peer reading. Returns it and, when the machine came back online after
/// being offline for more than [`BACK_AFTER_MS`], how long it was offline.
pub(crate) fn track(prev: Option<&Track>, peer: Option<&Peer>, now: i64) -> (Track, Option<i64>) {
    let Some(peer) = peer else {
        return (Track::default(), None);
    };
    match prev.and_then(|p| p.online.map(|o| (o, p))) {
        // First reading: an offline machine has been offline since Tailscale last saw it; an online one since unknown.
        None => (
            Track { online: Some(peer.online), since: (!peer.online).then(|| peer.last_seen_ms.unwrap_or(now).min(now)), back_after_ms: None },
            None,
        ),
        Some((was, p)) if was == peer.online => (p.clone(), None),
        Some((false, p)) => {
            let off = p.since.map(|s| now - s);
            (Track { online: Some(true), since: Some(now), back_after_ms: off }, off.filter(|ms| *ms > BACK_AFTER_MS))
        }
        // A drop PPM saw happen is timed from PPM's own first offline reading: Tailscale's LastSeen can be stale (this
        // machine's tailscaled re-syncing after a wake), which would turn a one-minute blip into "back after hours".
        Some((true, _)) => (Track { online: Some(false), since: Some(now), back_after_ms: None }, None),
    }
}

// ---- the process-wide snapshot and its refresher ----

static SNAPSHOT: LazyLock<RwLock<Snapshot>> = LazyLock::new(Default::default);
static TRACKS: LazyLock<Mutex<HashMap<String, Track>>> = LazyLock::new(Default::default);

pub(crate) fn snapshot() -> Snapshot {
    // Tests read their own snapshot, so a test that starts the Assistant services (and so the refresher) cannot put
    // readings into another test's context.
    #[cfg(test)]
    {
        TEST_SNAPSHOT.with(|s| s.borrow().clone().unwrap_or_default())
    }
    #[cfg(not(test))]
    {
        SNAPSHOT.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[cfg(test)]
thread_local! {
    static TEST_SNAPSHOT: std::cell::RefCell<Option<Snapshot>> = const { std::cell::RefCell::new(None) };
}

/// What this test thread's turns read as the live state.
#[cfg(test)]
pub(crate) fn set_test_snapshot(s: Option<Snapshot>) {
    TEST_SNAPSHOT.with(|cell| *cell.borrow_mut() = s);
}

fn host_name() -> String {
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "This machine".to_owned())
}

/// The chats waiting on their own memory gate now.
pub(crate) fn gates(server: &Server) -> Vec<Gate> {
    server
        .memory_waits
        .list()
        .into_iter()
        .map(|w| Gate {
            chat: format!("a {} chat ({})", if w.project_name.is_empty() { "PPM" } else { &w.project_name }, w.session_id.chars().take(8).collect::<String>()),
            needs_gb: w.free_gb,
            since: w.since,
        })
        .collect()
}

/// The entry for an Assistant turn: the current snapshot plus the live memory waits.
pub(crate) fn entry(server: &Server, now: i64, zone: Option<&str>) -> Option<String> {
    render(&snapshot(), &gates(server), now, zone)
}

fn watched_and_ai(db: &rusqlite::Connection) -> (Vec<String>, Value) {
    use rusqlite::OptionalExtension;
    let read = |key: &str| -> Value {
        db.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get::<_, String>(0))
            .optional()
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| json!({}))
    };
    let assistant = read("assistant");
    let watched = assistant["watched_machines"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    (watched, read("ai"))
}

/// The last drive listing (the fixed drives, or why they could not be listed) and when it was taken. Listing drives
/// starts PowerShell on Windows, which a once-a-minute refresh must not do (reading a listed drive's free space is a
/// cheap system call): a good listing is kept ten minutes, a failed one three.
type DriveList = Option<(std::time::Instant, Result<Vec<(String, String)>, String>)>;
static DRIVES: LazyLock<Mutex<DriveList>> = LazyLock::new(Default::default);
const RELIST_DRIVES_EVERY: Duration = Duration::from_secs(600);
/// A failed listing is said as unknown until then, and tried again after it, not on every refresh.
const RETRY_DRIVE_LISTING_AFTER: Duration = Duration::from_secs(180);

/// The fixed drives of a listing, or an error when it has none: on Windows a failed or timed-out drive query gives every
/// drive the kind "unknown", and an empty answer is no answer, so both are said as unknown rather than as no disks.
fn drive_listing(list: &[Value]) -> Result<Vec<(String, String)>, String> {
    let fixed = fixed_drives(list);
    if fixed.is_empty() { Err("could not list the drives".to_owned()) } else { Ok(fixed) }
}

/// The kept listing while it is still fresh at `now`: a good one for ten minutes, a failed one for three.
fn fresh_listing(kept: &DriveList, now: std::time::Instant) -> Option<Result<Vec<(String, String)>, String>> {
    let (at, listing) = kept.as_ref()?;
    let keep = if listing.is_ok() { RELIST_DRIVES_EVERY } else { RETRY_DRIVE_LISTING_AFTER };
    (now.saturating_duration_since(*at) < keep).then(|| listing.clone())
}

async fn fixed_drive_list() -> Result<Vec<(String, String)>, String> {
    let kept = fresh_listing(&DRIVES.lock().unwrap_or_else(|e| e.into_inner()), std::time::Instant::now());
    if let Some(listing) = kept {
        return listing;
    }
    let listing = drive_listing(&crate::basic::system_info::host_drives().await);
    *DRIVES.lock().unwrap_or_else(|e| e.into_inner()) = Some((std::time::Instant::now(), listing.clone()));
    listing
}

async fn read_disks() -> Result<Vec<Disk>, String> {
    let reads = fixed_drive_list().await?.into_iter().map(|(name, path)| async move {
        let space = super::system_tools::disk_space(path).await;
        Disk { name, free_mb: space.map(|(_, f)| f as f64), total_mb: space.map(|(t, _)| t as f64) }
    });
    Ok(futures_util::future::join_all(reads).await)
}

/// Takes one reading of everything and stores it. Machines that came back are handed to `on_back(name, host, offline_ms)`.
pub(crate) async fn refresh(server: &Server, on_back: &(dyn Fn(&str, Option<&str>, i64) + Send + Sync)) {
    let platform = super::system_tools::platform_os();
    let (mem, disks) = tokio::join!(super::system_tools::host_memory_and_uptime(platform), read_disks());
    let gate = tokio::task::spawn_blocking(crate::metrics::read_system_commit).await.ok().flatten();
    let read_at = super::startup::now_ms();
    let (watched, ai) = crate::api::db(server.clone(), |db| Ok(watched_and_ai(db))).await.unwrap_or_else(|_| (Vec::new(), json!({})));
    let floors = crate::memory_guard::config::memory_guard_settings(&ai);
    let memory = Reading {
        at: read_at,
        value: match (mem, gate) {
            (Ok((None, _)), None) => Err("this platform gives no memory figures".to_owned()),
            (Err(e), None) => Err(e),
            (mem, gate) => Ok(memory_from(gate.as_ref(), mem.ok().and_then(|(v, _)| v).as_ref())),
        },
    };
    let disks = Reading { at: read_at, value: disks };
    let machines = if watched.is_empty() {
        None
    } else {
        let peers = tailscale_peers::peers().await;
        let at = super::startup::now_ms();
        Some(Reading {
            at,
            value: peers.map(|peers| {
                let mut tracks = TRACKS.lock().unwrap_or_else(|e| e.into_inner());
                watched
                    .iter()
                    .map(|name| {
                        let peer = tailscale_peers::find(&peers, name);
                        let key = name.to_ascii_lowercase();
                        let (next, back) = track(tracks.get(&key), peer, at);
                        if let Some(off) = back {
                            on_back(name, peer.map(|p| p.host.as_str()), off);
                        }
                        let m = Machine { name: name.clone(), host: peer.map(|p| p.host.clone()), online: next.online, since: next.since, back_after_ms: next.back_after_ms };
                        tracks.insert(key, next);
                        m
                    })
                    .collect()
            }),
        })
    };
    *SNAPSHOT.write().unwrap_or_else(|e| e.into_inner()) =
        Snapshot { host: host_name(), memory: Some(memory), disks: Some(disks), machines, warn_gb: floors.warn_free_gb, block_gb: floors.block_free_gb };
}

/// Told of a watched machine back online: its listed name, Tailscale's host name for it, how long it was offline (ms).
pub(crate) type OnBack = std::sync::Arc<dyn Fn(&str, Option<&str>, i64) + Send + Sync>;

/// Refreshes the snapshot now and then every minute, until the returned task is aborted.
pub(crate) fn start(server: Server, on_back: OnBack) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            refresh(&server, on_back.as_ref()).await;
            tokio::time::sleep(REFRESH_EVERY).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_797_712_800_000; // 2026-12-19T20:40:00Z

    fn snap() -> Snapshot {
        Snapshot {
            host: "HIEN-PC".into(),
            memory: Some(Reading {
                at: NOW - 30_000,
                value: Ok(Memory { free_commit_mb: Some(11_059.0), commit_limit_mb: Some(65_536.0), available_mb: Some(9_728.0), total_mb: Some(32_686.0) }),
            }),
            disks: Some(Reading {
                at: NOW - 30_000,
                value: Ok(vec![
                    Disk { name: "C:".into(), free_mb: Some(17_203.0), total_mb: Some(243_000.0) },
                    Disk { name: "D:".into(), free_mb: Some(3_072.0), total_mb: Some(953_000.0) },
                ]),
            }),
            machines: None,
            warn_gb: 6.0,
            block_gb: 3.0,
        }
    }

    #[test]
    fn the_memory_number_carries_its_reading_against_the_guard_floors() {
        assert_eq!(memory_hint(10.8, 6.0, 3.0), "the warn floor is 6 GB, so the machine is NOT short of memory");
        assert_eq!(memory_hint(4.5, 6.0, 3.0), "below the warn floor of 6 GB, above the block floor of 3 GB: heavy jobs still run, so the machine is NOT short of memory");
        assert_eq!(memory_hint(2.0, 6.0, 3.0), "under the block floor of 3 GB: the machine IS short of memory, and heavy jobs are held");
        assert_eq!(memory_hint(6.0, 6.0, 3.0), "the warn floor is 6 GB, so the machine is NOT short of memory", "at the floor is not under it");
        assert_eq!(memory_hint(1.0, 0.0, 0.0), "no memory floor is set, so PPM does not judge it");
        assert_eq!(memory_hint(5.0, 5.5, 0.0), "below the warn floor of 5.5 GB: heavy jobs still run, so the machine is NOT short of memory");
        // The block floor first: a warn floor that is off, or set below the block floor, never reads as "NOT short"
        // while heavy jobs are held.
        assert_eq!(memory_hint(2.0, 0.0, 3.0), "under the block floor of 3 GB: the machine IS short of memory, and heavy jobs are held");
        assert_eq!(memory_hint(2.5, 2.0, 3.0), "under the block floor of 3 GB: the machine IS short of memory, and heavy jobs are held");
        assert_eq!(memory_hint(4.0, 0.0, 3.0), "the block floor is 3 GB, so the machine is NOT short of memory");
    }

    /// HIEN-PC's own floors (warn 15 GB, block 10 GB from a 43.8 GB commit limit) and the figures it usually shows: the
    /// warn band is not a shortage. The false "máy đang thiếu RAM" was said with about 12 GB free.
    #[test]
    fn hien_pcs_usual_figures_are_not_a_shortage() {
        for free in [13.1, 12.0, 10.0] {
            let hint = memory_hint(free, 15.0, 10.0);
            assert_eq!(hint, "below the warn floor of 15 GB, above the block floor of 10 GB: heavy jobs still run, so the machine is NOT short of memory", "{free}");
            assert!(!hint.contains("IS short") && !hint.contains("memory is low"), "{hint}");
        }
        assert_eq!(memory_hint(15.0, 15.0, 10.0), "the warn floor is 15 GB, so the machine is NOT short of memory");
        assert_eq!(memory_hint(9.0, 15.0, 10.0), "under the block floor of 10 GB: the machine IS short of memory, and heavy jobs are held");
    }

    #[test]
    fn the_block_shows_memory_disks_and_gates_with_their_time_in_the_users_zone() {
        let gates = vec![Gate { chat: "a ppm chat (c1d2e3f4)".into(), needs_gb: 16.0, since: NOW - 31 * 60_000 }];
        let text = render(&snap(), &gates, NOW, Some("Asia/Saigon")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], LIVE_HEADER);
        assert!(!LIVE_HEADER.contains("just now"), "an old reading is marked on its own line, not denied by the header");
        assert_eq!(
            lines[1],
            format!(
                "- HIEN-PC memory at 03:39: 10.8 GB {} of 64.0 GB, 9.5 GB free RAM of 31.9 GB; the warn floor is 6 GB, so the machine is NOT short of memory. Chats waiting on their own memory gate (their own threshold, not a machine shortage): a ppm chat (c1d2e3f4) needs 16 GB (waiting 31 min).",
                gate_figure_name()
            )
        );
        assert_eq!(lines[2], "- HIEN-PC disks at 03:39: C: 16.8 GB free of 237.3 GB (7%); D: 3.0 GB free of 930.7 GB (0%), LOW.");
        assert_eq!(lines.len(), 3, "no watched machine, no machine line");
    }

    #[test]
    fn a_failed_reader_says_unknown_and_an_old_reading_says_how_old() {
        let mut s = snap();
        s.memory = Some(Reading { at: NOW - 30_000, value: Err("the commit counter could not be read".into()) });
        s.disks = Some(Reading { at: NOW - 12 * 60_000, value: Ok(vec![Disk { name: "C:".into(), free_mb: None, total_mb: None }]) });
        s.machines = Some(Reading { at: NOW, value: Err("tailscale is not installed".into()) });
        let text = render(&s, &[], NOW, Some("UTC")).unwrap();
        assert!(text.contains("- HIEN-PC memory: unknown (could not read: the commit counter could not be read)."), "{text}");
        assert!(text.contains("- HIEN-PC disks at 20:28 (old reading, 12 min ago): C: unreadable."), "{text}");
        assert!(text.contains("- Watched machines: unknown (could not read Tailscale: tailscale is not installed)."), "{text}");
        assert!(!text.contains("NOT short"), "no reading, no verdict");
        // A failed drive listing is a line that says so, never a missing line Miu would fill from memory.
        let mut listing_failed = snap();
        listing_failed.disks = Some(Reading { at: NOW, value: Err("could not list the drives".into()) });
        let listed = render(&listing_failed, &[], NOW, Some("UTC")).unwrap();
        assert!(listed.contains("- HIEN-PC disks: unknown (could not read: could not list the drives)."), "{listed}");
    }

    #[test]
    fn nothing_is_shown_before_the_first_reading() {
        assert_eq!(render(&Snapshot::default(), &[], NOW, None), None);
    }

    #[test]
    fn watched_machines_show_online_offline_back_and_not_found() {
        let mut s = snap();
        s.machines = Some(Reading {
            at: NOW,
            value: Ok(vec![
                Machine { name: "hienlh-mbp".into(), host: Some("Hieren's MacBook Pro".into()), online: Some(true), since: Some(NOW - 8 * 3_600_000), back_after_ms: Some(30_300_000) },
                Machine { name: "contabo".into(), host: Some("contabo".into()), online: Some(false), since: Some(NOW - 3 * 3_600_000), back_after_ms: None },
                Machine { name: "nas".into(), host: None, online: None, since: None, back_after_ms: None },
            ]),
        });
        let text = render(&s, &[], NOW, Some("UTC")).unwrap();
        assert!(text.contains("- Hieren's MacBook Pro (hienlh-mbp) at 20:40: online, back since 12:40 after 8 h 25 min offline."), "{text}");
        assert!(text.contains("- contabo at 20:40: OFFLINE since 17:40 (3 h ago)."), "{text}");
        assert!(text.contains("- nas: not found among the Tailscale machines (check the watched_machines setting)."), "{text}");
    }

    #[test]
    fn more_than_three_machines_share_lines_so_the_block_stays_within_six() {
        let m = |name: &str, online: Option<bool>| Machine { name: name.into(), host: None, online, since: None, back_after_ms: None };
        let mut s = snap();
        s.machines = Some(Reading { at: NOW, value: Ok(vec![m("a", Some(true)), m("b", Some(false)), m("c", Some(true)), m("d", None), m("e", Some(true))]) });
        let text = render(&s, &[], NOW, Some("UTC")).unwrap();
        let machine_lines: Vec<&str> = text.lines().skip(3).collect();
        assert_eq!(machine_lines, vec!["- Online at 20:40: a, c, e.", "- b at 20:40: OFFLINE.", "- d: not found among the Tailscale machines (check the watched_machines setting)."]);
        assert!(text.lines().count() <= 6, "{text}");
        // More problems than room: the rest share the last line.
        s.machines = Some(Reading { at: NOW, value: Ok(vec![m("a", Some(true)), m("b", Some(false)), m("c", None), m("d", Some(false)), m("e", Some(true))]) });
        let text = render(&s, &[], NOW, Some("UTC")).unwrap();
        let machine_lines: Vec<&str> = text.lines().skip(3).collect();
        assert_eq!(machine_lines, vec!["- Online at 20:40: a, e.", "- b at 20:40: OFFLINE.", "- Also offline or not found at 20:40: c (not found), d (OFFLINE)."]);
        // None online: three problem lines at most.
        s.machines = Some(Reading { at: NOW, value: Ok((0..5).map(|i| m(&format!("m{i}"), Some(false))).collect()) });
        let text = render(&s, &[], NOW, Some("UTC")).unwrap();
        assert_eq!(text.lines().count(), 6, "{text}");
        assert!(text.ends_with("- Also offline or not found at 20:40: m2 (OFFLINE), m3 (OFFLINE), m4 (OFFLINE)."), "{text}");
    }

    #[test]
    fn low_disk_is_under_5_gb_or_under_5_percent() {
        assert!(disk_low(4_000.0));
        assert!(!disk_low(25_600.0), "25 GB free is not LOW, whatever the drive's size");
        assert!(!disk_low(6_000.0));
    }

    #[test]
    fn memory_is_the_guards_own_figure_plus_ram_and_only_fixed_drives_are_read() {
        // The guard's figure (read_system_commit), not system_resources' commit fields, so the reading matches the
        // guard's verdict on every platform.
        let gate = crate::metrics::SystemCommit { free_mb: 11_059, limit_mb: 65_536 };
        let ram = json!({"totalMB": 32686.0, "availableMB": 9728.0, "commitUsedMB": 1, "commitLimitMB": 2});
        let m = memory_from(Some(&gate), Some(&ram));
        assert_eq!((m.free_commit_mb, m.commit_limit_mb, m.available_mb, m.total_mb), (Some(11_059.0), Some(65_536.0), Some(9_728.0), Some(32_686.0)));
        let mac = memory_from(None, Some(&json!({"totalMB": 8192.0, "availableMB": 2048.0})));
        assert_eq!(mac.free_commit_mb, None, "no guard figure on this platform");
        assert_eq!(judged_free_mb(&mac), None, "nothing is judged where the guard measures nothing");
        let mut s = snap();
        s.memory = Some(Reading { at: NOW, value: Ok(mac) });
        let text = render(&s, &[], NOW, Some("UTC")).unwrap();
        assert!(text.contains("2.0 GB free RAM of 8.0 GB; PPM's memory guard does not measure memory on this platform, so it holds no job for memory."), "{text}");
        assert!(!text.contains("short"), "{text}");
        // The kinds PPM's drive readers give (basic/system_info.rs): only fixed drives are read.
        let d = fixed_drives(&[
            json!({"name": "C:", "path": "C:\\", "kind": "fixed", "label": "OS"}),
            json!({"name": "D:", "path": "D:\\", "kind": "removable"}),
            json!({"name": "Z:", "path": "Z:\\", "kind": "network"}),
            json!({"name": "E:", "path": "E:\\", "kind": "unknown"}),
            json!({"name": "", "path": "/", "kind": "fixed"}),
        ]);
        assert_eq!(d, vec![("C:".to_owned(), "C:\\".to_owned()), ("/".to_owned(), "/".to_owned())]);
    }

    #[test]
    fn a_listing_with_no_fixed_drive_is_a_failed_one() {
        let failed = Err("could not list the drives".to_owned());
        assert_eq!(drive_listing(&[]), failed, "an empty answer is no answer, not a machine with no disks");
        // What a failed or timed-out query on Windows gives: every drive with the kind "unknown".
        let all_unknown = [json!({"name": "C:", "path": "C:\\", "kind": "unknown"}), json!({"name": "D:", "path": "D:\\", "kind": "unknown"})];
        assert_eq!(drive_listing(&all_unknown), failed);
        let one_fixed = [json!({"name": "C:", "path": "C:\\", "kind": "fixed"}), json!({"name": "Z:", "path": "Z:\\", "kind": "network"})];
        assert_eq!(drive_listing(&one_fixed), Ok(vec![("C:".to_owned(), "C:\\".to_owned())]));
    }

    #[test]
    fn a_failed_listing_is_kept_three_minutes_and_a_good_one_ten() {
        let t0 = std::time::Instant::now();
        let min = |m: u64| Duration::from_secs(m * 60);
        let good: DriveList = Some((t0, Ok(vec![("C:".to_owned(), "C:\\".to_owned())])));
        let failed: DriveList = Some((t0, Err("could not list the drives".to_owned())));
        assert_eq!(fresh_listing(&None, t0), None, "nothing kept, so list now");
        assert!(matches!(fresh_listing(&good, t0 + min(9)), Some(Ok(_))));
        assert_eq!(fresh_listing(&good, t0 + min(10)), None, "listed again after ten minutes");
        assert_eq!(
            fresh_listing(&failed, t0 + min(2)),
            Some(Err("could not list the drives".to_owned())),
            "still unknown, without starting PowerShell again"
        );
        assert_eq!(fresh_listing(&failed, t0 + min(3)), None, "tried again after three minutes, not every refresh");
    }

    fn peer(online: bool, last_seen: Option<i64>) -> Peer {
        Peer { host: "Mac".into(), dns: "mac".into(), online, last_seen_ms: last_seen }
    }

    #[test]
    fn a_machine_back_after_more_than_10_minutes_offline_is_news_once() {
        let (t0, n0) = track(None, Some(&peer(false, Some(NOW - 3_600_000))), NOW);
        assert_eq!((t0.online, t0.since, n0), (Some(false), Some(NOW - 3_600_000), None), "offline since Tailscale last saw it");
        let (t1, n1) = track(Some(&t0), Some(&peer(false, Some(NOW - 3_600_000))), NOW + 60_000);
        assert_eq!((t1.clone(), n1), (t0.clone(), None));
        let (t2, n2) = track(Some(&t1), Some(&peer(true, None)), NOW + 120_000);
        assert_eq!(n2, Some(3_720_000), "back after 62 min");
        assert_eq!((t2.online, t2.since, t2.back_after_ms), (Some(true), Some(NOW + 120_000), Some(3_720_000)));
        let (_, n3) = track(Some(&t2), Some(&peer(true, None)), NOW + 180_000);
        assert_eq!(n3, None, "told once");
    }

    #[test]
    fn a_short_drop_or_a_first_online_reading_is_not_news() {
        let (t0, n0) = track(None, Some(&peer(true, None)), NOW);
        assert_eq!((t0.online, t0.since, n0), (Some(true), None, None));
        let (t1, _) = track(Some(&t0), Some(&peer(false, Some(NOW + 60_000))), NOW + 60_000);
        assert_eq!(t1.since, Some(NOW + 60_000));
        let (_, n2) = track(Some(&t1), Some(&peer(true, None)), NOW + 5 * 60_000);
        assert_eq!(n2, None, "4 min offline is under the 10 min threshold");
        assert_eq!(track(Some(&t1), None, NOW).0, Track::default(), "a machine Tailscale no longer lists has no state");
        // A drop PPM saw happen is timed from PPM's own reading, not from a stale LastSeen: a one-minute blip whose
        // LastSeen says three hours ago is not "back after 3 h".
        let (t3, _) = track(Some(&t0), Some(&peer(false, Some(NOW - 3 * 3_600_000))), NOW + 60_000);
        assert_eq!(t3.since, Some(NOW + 60_000));
        let (_, n4) = track(Some(&t3), Some(&peer(true, None)), NOW + 2 * 60_000);
        assert_eq!(n4, None, "back after 1 min, not after hours");
    }

    #[test]
    fn the_tool_answers_the_same_readings_with_the_same_hint() {
        let gates = vec![Gate { chat: "a ppm chat (c1d2e3f4)".into(), needs_gb: 16.0, since: NOW - 31 * 60_000 }];
        let v = status_json(&snap(), &gates, NOW);
        assert_eq!(v["memory"]["hint"], "the warn floor is 6 GB, so the machine is NOT short of memory");
        assert_eq!(v["memory"]["judged"], gate_figure_name());
        assert_eq!(v["disks"]["drives"][1]["low"], true);
        assert_eq!(v["memoryWaits"][0]["waitingMinutes"], 31);
        assert!(v["watchedMachines"]["note"].as_str().unwrap().contains("No machine is watched"));
        assert_eq!(status_json(&Snapshot::default(), &[], NOW)["memory"]["error"], "not read yet");
    }
}
