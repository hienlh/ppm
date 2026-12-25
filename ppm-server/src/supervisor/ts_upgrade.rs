//! Taking over from PPM 0.27, the TS build, on the first start of this build's supervisor (ppm/95 T3 + T4).
//!
//! An upgrade from 0.27 leaves 0.27's processes running: under systemd and launchd its supervisor exits for the
//! restart and keeps its edge forwarder, share host and their cloudflared alive for the next supervisor to adopt,
//! which this build cannot do (their code is gone from disk, and they forward to 0.27's server). So the first start
//! of a data home stops each process 0.27's `~/.ppm/status.json` names as one of those — by that PID, and only once
//! the PID is shown to be such a process; nothing is stopped by name or pattern — and records that it ran in
//! `<home>/ts-handover.json`, so it does not run again for that home while this build's database is there. Going back
//! to 0.27 (docs/upgrade-from-0.27.md moves that database aside) and upgrading again runs it again, as does a 0.27
//! supervisor waiting on this process for its handoff (ppm/415). Where the data lives, and reading 0.27's database, is
//! not this module's (ppm/100).
//!
//! The handoff. A 0.27 supervisor that runs without systemd or launchd (always the case on Windows) upgrades by
//! starting its entry again and waiting 30 s for its `status.json` to name another supervisor; when none does, it kills
//! what it started and carries on, on code already replaced on disk. Its entry is the launcher of this binary
//! (`scripts/npm-packages.ts`) for an npm or bun install, and the compiled binary itself, now this one, for an install
//! made by `install.sh`/`install.ps1`. So when this process, or the launcher that started it, is that supervisor's
//! child, it writes its own PID as `supervisorPid` there — the one signal 0.27 waits for — and changes no other key.
//! Nothing else here writes into 0.27's folder.
//!
//! Windows adds an order: a file another process holds open cannot be renamed, and 0.27's supervisor and edge keep
//! `ppm.db` open, so both are gone before the supervisor goes on to the import.
//!
//! A live 0.27 server or supervisor (not one handing over) stops the start: two PPMs would fight over the port and the
//! data. Nothing happens unless this build's data home is 0.27's own folder (`is_ts_home`: `PPM_HOME`, else
//! `~/.ppm`), as it is for the released build (ppm/100): a build on `~/.ppm-rs` or any other `PPM_RS_HOME` (the live
//! side-by-side instance, a test, the paired suites beside the reference's `PPM_HOME`) never stops anything.

use super::{sd_notify, self_replace};
use serde_json::{Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

/// Written into the data home once the takeover has run.
pub const DONE_MARKER: &str = "ts-handover.json";
/// How long the 0.27 supervisor that was handed over to may take to exit (it polls once a second, then waits 300 ms).
const HANDOFF_EXIT_WAIT: Duration = Duration::from_secs(10);
/// Ends the log line of a leftover that did not exit, which leaves the takeover unrecorded.
const NOT_EXITED: &str = " — it did not exit";
/// SIGTERM, then this long, then SIGKILL.
const LEFTOVER_STOP_WAIT: Duration = Duration::from_secs(5);

/// The processes 0.27 runs beside its supervisor, by `status.json` key, and how each is recognised.
const LEFTOVERS: [(&str, Identity); 4] = [
    ("edgePid", Identity::Arg("__edge__")),
    ("shareHostPid", Identity::Arg("__share_host__")),
    ("tunnelPid", Identity::Cloudflared),
    ("shareHostTunnelPid", Identity::Cloudflared),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Identity {
    /// A PPM mode of 0.27 (`bun … __edge__ <port> <host>`), not one of this build's binary.
    Arg(&'static str),
    /// A `cloudflared` executable.
    Cloudflared,
}

/// Where the takeover looks and what it may do.
pub struct Handover {
    /// 0.27's data folder.
    pub ts_home: PathBuf,
    /// This build's data home, which holds the marker.
    pub rs_home: PathBuf,
    /// The TS entry launcher's PID when it is this process's parent (`sd_notify::launched_by_shim`).
    pub shim: Option<u32>,
    /// Under systemd or launchd, where 0.27 exits for the upgrade and nothing waits for a handoff.
    pub managed: bool,
    pub own_pid: u32,
    /// This binary, never stopped as a leftover.
    pub own_exe: Option<PathBuf>,
    /// No database of this build exists in the home yet (`no_rs_database`).
    pub fresh: bool,
    /// When 0.27's `status.json` was last written (ms since the epoch): a process 0.27 names there and that started
    /// after it is not 0.27's but whatever took its PID since.
    pub status_written_ms: Option<u64>,
}

/// Runs the takeover for the supervisor of `rs_home` when it has not run there yet. Returns the log lines of what it
/// did; `Err` when 0.27 is still running, and the supervisor must not start.
pub fn take_over(rs_home: &Path) -> Result<Vec<String>, String> {
    if !is_ts_home(rs_home) {
        return Ok(Vec::new());
    }
    if let Some(line) = refused_under_test(rs_home) {
        return Ok(vec![line]);
    }
    take_over_once(&here(rs_home))
}

/// Forgets that the takeover ran in `rs_home`, so the next start runs it again. For a start that took over and then
/// found the data too old to import (`too_old`): the user is told to run PPM 0.27 again, and 0.27's next supervisor,
/// edge and tunnel have to be handed over from and stopped like the first ones.
pub(crate) fn forget(rs_home: &Path) -> std::io::Result<()> {
    match fs::remove_file(rs_home.join(DONE_MARKER)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// A test run (ppm/100's guard: `cargo test`, a contract suite, a binary still in cargo's target folder) never stops
/// 0.27's edge and tunnels or rewrites its unit in the user's real `~/.ppm`: the takeover is skipped with this log
/// line, and the start goes on as if 0.27 had never been there.
fn refused_under_test(home: &Path) -> Option<String> {
    crate::import::adopt::refuse_real_folder_under_test(home).err().map(|e| format!("Not taking over PPM 0.27: {e}"))
}

/// True when `home` is 0.27's data folder: `PPM_HOME` when set, else `~/.ppm` (compared by their real paths). Never
/// while `PPM_RS_HOME` is set, which names a home of this build's own (ppm/100's `HomeKind::RsHome`): this build's
/// Assistant shell on such a home sets `PPM_HOME` to it too, and a `ppm start` typed there must not take its own edge
/// and tunnel for 0.27's. `PPM_LIVE_HOME` is not a reason: 0.27's own Assistant shell sets it, and 0.28 started from
/// there must still refuse while 0.27 runs.
pub(crate) fn is_ts_home(home: &Path) -> bool {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let user_home = super::autostart::user_home_dir().ok();
    is_ts_home_in(home, var("PPM_HOME"), var("PPM_RS_HOME"), user_home.as_deref())
}

/// `is_ts_home` on given values: `own_home` is `PPM_RS_HOME` when set.
fn is_ts_home_in(
    home: &Path,
    ppm_home: Option<std::ffi::OsString>,
    own_home: Option<std::ffi::OsString>,
    user_home: Option<&Path>,
) -> bool {
    if own_home.is_some() {
        return false;
    }
    let ts_home = match (ppm_home, user_home) {
        (Some(v), _) => PathBuf::from(v),
        (None, Some(user_home)) => user_home.join(".ppm"),
        (None, None) => return false,
    };
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    real(home) == real(&ts_home)
}

/// Why nothing may use 0.27's data in `ts_home` yet: its server or supervisor is still running (read from its
/// `status.json`, which is not written). `None` when neither is. ppm/100's import (`storage::ts_adopt`) and every `ppm`
/// command (`CliContext`) ask it before taking 0.27's data: on Windows the import would otherwise rename a `ppm.db`
/// 0.27 still holds open, which Windows refuses after the commit point.
///
/// A process table that cannot be read on Windows counts every live PID the status names as 0.27's: refusing is safe,
/// importing under a live 0.27 is not.
pub(crate) fn ts_still_running(ts_home: &Path) -> Option<String> {
    let status = read_status(&ts_home.join("status.json"));
    let h = here(ts_home);
    if !proc_info::readable() {
        for (key, what) in [("pid", "server"), ("supervisorPid", "supervisor")] {
            if let Some(pid) = pid_at(&status, key).filter(|&p| p != h.own_pid && super::is_pid_running(p)) {
                return Some(format!("PPM 0.27's {what} may still be running (PID {pid}): the process table cannot be read"));
            }
        }
        return None;
    }
    still_running(&status, &h)
}

fn here(home: &Path) -> Handover {
    Handover {
        ts_home: home.to_path_buf(),
        rs_home: home.to_path_buf(),
        shim: sd_notify::launched_by_shim(),
        managed: self_replace::service_manager_kind().is_some(),
        own_pid: std::process::id(),
        own_exe: std::env::current_exe().ok(),
        fresh: no_rs_database(home),
        status_written_ms: written_ms(&home.join("status.json")),
    }
}

fn written_ms(path: &Path) -> Option<u64> {
    let t = fs::metadata(path).ok()?.modified().ok()?;
    Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64)
}

/// True while no database of this build exists in `home` (`ppm-rs.db`, `ppm-rs.<profile>.db`): nothing of this build has
/// run there, so an old PPM process the status names can only be 0.27's.
fn no_rs_database(home: &Path) -> bool {
    !crate::storage::has_rs_database(home)
}

fn take_over_once(h: &Handover) -> Result<Vec<String>, String> {
    let marker = h.rs_home.join(DONE_MARKER);
    if marker.exists() && !takeover_due_again(h) {
        return Ok(Vec::new());
    }
    let lines = run(h)?;
    // A leftover that outlived SIGKILL (stuck in the kernel) is tried again at the next start.
    if lines.iter().any(|l| l.ends_with(NOT_EXITED)) {
        return Ok(lines);
    }
    let record = serde_json::json!({
        "at": super::start_reason::now_ms(),
        "from": h.ts_home.to_string_lossy(),
        "did": lines,
    });
    fs::write(&marker, format!("{record:#}\n")).map_err(|e| format!("cannot write {}: {e}", marker.display()))?;
    Ok(lines)
}

/// The marker says the takeover ran, but 0.27 has run here since: this build's database is gone (the way back moves it
/// aside, and a takeover that ran before an import that never finished counts the same), or a 0.27 supervisor is waiting
/// on this process as its handoff, which only a 0.27 that started it does (ppm/415: with the marker trusted, the second
/// upgrade after a way back never answered that handoff, and 0.27 went on running on files npm had replaced).
fn takeover_due_again(h: &Handover) -> bool {
    h.fresh || handoff_target(&read_status(&h.ts_home.join("status.json")), h).is_some()
}

/// The takeover itself. The order matters on Windows, where a file another process holds open cannot be renamed: the
/// 0.27 supervisor (which keeps `ppm.db` open) is told and has exited, and its edge and share host (which open it too)
/// are stopped, all before the supervisor goes on to the import.
fn run(h: &Handover) -> Result<Vec<String>, String> {
    let status_path = h.ts_home.join("status.json");
    let status = read_status(&status_path);
    let mut lines = Vec::new();
    if status.is_empty() {
        return Ok(lines);
    }
    if let Some(ts_supervisor) = handoff_target(&status, h) {
        hand_off(&status_path, ts_supervisor, h.own_pid)?;
        lines.push(format!("Told PPM 0.27's supervisor (PID {ts_supervisor}) that this one takes over"));
    }
    if let Some(why) = still_running(&status, h) {
        return Err(format!("{why}; stop it first"));
    }
    lines.extend(stop_leftovers(&status, h));
    Ok(lines)
}

/// Writes this process's PID as `supervisorPid` and waits for 0.27's supervisor to exit, writing it again whenever the
/// file stops saying it: 0.27 keeps writing its own `status.json` (its heartbeat) until it reads the change, and a write
/// of ours that its next write overwrote would leave it waiting out its 30 s and killing this process. A write that
/// fails (Windows refuses a rename over a file another process has open) is tried again within the same wait.
fn hand_off(status_path: &Path, ts_supervisor: u32, own_pid: u32) -> Result<(), String> {
    let deadline = Instant::now() + HANDOFF_EXIT_WAIT;
    let mut last_error = None;
    loop {
        if !super::is_pid_running(ts_supervisor) {
            return Ok(());
        }
        if pid_at(&read_status(status_path), "supervisorPid") != Some(own_pid) {
            last_error = write_supervisor_pid(status_path, own_pid).err();
        }
        if Instant::now() >= deadline {
            let why = last_error.map(|e| format!(" (last write: {e})")).unwrap_or_default();
            return Err(format!("PPM 0.27's supervisor (PID {ts_supervisor}) did not exit after the handoff{why}"));
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// The 0.27 supervisor waiting for this process to take over, when there is one (see the module comment). It started
/// this process either through the npm package's launcher (`h.shim`, an npm or bun install) or directly: a 0.27 install
/// made from its compiled binary runs its own path again, which the release archive has just replaced with this
/// binary.
fn handoff_target(status: &Map<String, Value>, h: &Handover) -> Option<u32> {
    if h.managed || status.get("state").and_then(Value::as_str) != Some("upgrading") {
        return None;
    }
    let started_by = h.shim.unwrap_or(h.own_pid);
    let ts_supervisor = pid_at(status, "supervisorPid")?;
    let ok = ts_supervisor != h.own_pid
        && proc_info::parent(started_by) == Some(ts_supervisor)
        && proc_info::args(ts_supervisor).is_some_and(|a| a.iter().any(|t| t == "__supervise__"));
    ok.then_some(ts_supervisor)
}

/// Why this supervisor cannot start yet: 0.27's server or supervisor is still alive. Refusing needs no proof that it is
/// 0.27 (stopping does, `ts_mode_from`): any live process the status names with that mode word blocks the start,
/// unless it is provably this build's own (`own_build`). Importing under a live 0.27 would split the data: on Linux and
/// macOS 0.27 goes on writing into the database renamed to its backup.
fn still_running(status: &Map<String, Value>, h: &Handover) -> Option<String> {
    for (key, mode, what) in [("pid", "__serve__", "server"), ("supervisorPid", "__supervise__", "supervisor")] {
        let Some(pid) = pid_at(status, key) else { continue };
        if pid == h.own_pid || Some(pid) == h.shim || !super::is_pid_running(pid) {
            continue;
        }
        let Some(args) = proc_info::args(pid) else { continue };
        if args.iter().any(|a| a == mode) && !own_build(proc_info::exe(pid).as_deref(), h, proc_info::started_before(pid, h.own_pid)) {
            return Some(format!("PPM 0.27's {what} is still running (PID {pid})"));
        }
    }
    None
}

/// Stops each process 0.27's status names as its edge, share host or their tunnel, once it is shown to be one.
/// Returns a log line per process it found.
fn stop_leftovers(status: &Map<String, Value>, h: &Handover) -> Vec<String> {
    let mut lines = Vec::new();
    for (key, identity) in LEFTOVERS {
        let Some(pid) = pid_at(status, key) else { continue };
        if pid == h.own_pid || Some(pid) == h.shim || !super::is_pid_running(pid) {
            continue;
        }
        // Pinned before it is looked at, and stopped through that same pin: the process checked is the one stopped,
        // never another that took its PID in between.
        let Some(pinned) = crate::platform::ProcessId::from_raw(pid as i32).and_then(crate::platform::PinnedProcess::open) else {
            continue;
        };
        let matches = match identity {
            Identity::Arg(mode) => is_ts_mode(pid, mode, h),
            Identity::Cloudflared => proc_info::is_cloudflared(pid),
        };
        if !matches {
            lines.push(format!("PPM 0.27's {key} {pid} is now another process; left alone"));
            continue;
        }
        let stopped = stop(&pinned);
        lines.push(format!(
            "Stopped PPM 0.27's {} (PID {pid}){}",
            leftover_name(key),
            if stopped { "" } else { NOT_EXITED }
        ));
    }
    lines
}

fn leftover_name(key: &str) -> &'static str {
    match key {
        "edgePid" => "edge forwarder",
        "shareHostPid" => "share host",
        "tunnelPid" => "tunnel",
        _ => "share host tunnel",
    }
}

/// The executable a Windows process runs, for a table row already read (`folder_users`).
#[cfg(windows)]
pub(crate) fn process_exe_created(pid: u32, created: u64) -> Option<PathBuf> {
    proc_info::exe_created(pid, created)
}

/// When a Linux process started, in ms since the epoch (`proc_info::started_at_ms`), for the watchdog's recorded pids.
#[cfg(target_os = "linux")]
pub(crate) fn process_started_at_ms(pid: u32) -> Option<i64> {
    proc_info::started_at_ms(pid).and_then(|ms| i64::try_from(ms).ok())
}

/// True when a process running `exe` is provably this build's own: this very binary, and not an older process in a
/// folder this build has never run in (which, from the same path, is 0.27's compiled binary).
fn own_build(exe: Option<&Path>, h: &Handover, started_before_self: bool) -> bool {
    match (exe, h.own_exe.as_deref()) {
        (Some(exe), Some(own)) => same_path(exe, own) && !(h.fresh && started_before_self),
        _ => false,
    }
}

/// True when `pid` provably runs PPM 0.27's `mode` (`__edge__`, `__serve__`…): see [`ts_mode_from`].
fn is_ts_mode(pid: u32, mode: &str, h: &Handover) -> bool {
    let seen = proc_info::args(pid).map(|args| Seen {
        args,
        exe: proc_info::exe(pid),
        started_before_self: proc_info::started_before(pid, h.own_pid),
        started_before_status: match (proc_info::started_at_ms(pid), h.status_written_ms) {
            (Some(started), Some(written)) => started <= written + 1_000,
            _ => false,
        },
    });
    ts_mode_from(seen.as_ref(), mode, h.own_exe.as_deref(), h.fresh, &in_ppm_package)
}

/// What the takeover learns about one PID that 0.27's status names.
#[derive(Clone, Debug, Default)]
struct Seen {
    args: Vec<String>,
    /// The executable's path as the process table gives it (Linux marks a replaced file ` (deleted)`; Windows gives the
    /// renamed path, `ppm.exe.old` after 0.27's own updater swapped it).
    exe: Option<PathBuf>,
    started_before_self: bool,
    /// It started before 0.27 last wrote its `status.json`: the PID 0.27 recorded was still this process's then.
    started_before_status: bool,
}

/// Whether a process is PPM 0.27 running `mode`. The mode word must be one of its arguments, and one of two proofs must
/// hold; neither a process's age nor the folder alone ever counts:
/// - **its code is 0.27's TypeScript**: an argument is a `.ts` file under `src/` of an installed `@hienlh/ppm` package
///   (`bun run <pkg>/src/services/edge-forwarder.ts __edge__ …`, `<pkg>/src/server/index.ts __serve__ …`), checked
///   against that package's own `package.json` (`is_ppm_entry`);
/// - **its executable is this binary's path**, which 0.27 installed from its compiled binary (`install.sh`,
///   `install.ps1`) ran from until its updater put this binary there: the same path once ` (deleted)` (Linux) or `.old`
///   (Windows) is taken off. This build's own processes run from that path too, so this proof also needs the process to
///   have started before this one, in a folder where this build has no database yet (`Handover::fresh`): the takeover
///   runs before this supervisor starts anything. And it must have started before 0.27 last wrote its status, or the
///   PID 0.27 recorded may since belong to another PPM run from the same binary.
fn ts_mode_from(
    seen: Option<&Seen>,
    mode: &str,
    own_exe: Option<&Path>,
    fresh: bool,
    is_ppm_entry: &dyn Fn(&Path) -> bool,
) -> bool {
    let Some(s) = seen else { return false };
    if !s.args.iter().any(|a| a == mode) {
        return false;
    }
    let ts_code = s.args.iter().any(|a| is_ts_entry(a) && is_ppm_entry(Path::new(a)));
    let same_binary = || match (s.exe.as_deref(), own_exe) {
        (Some(exe), Some(own)) => same_path(&strip_replaced_marks(exe), own),
        _ => false,
    };
    ts_code || (fresh && s.started_before_self && s.started_before_status && same_binary())
}

/// A TypeScript entry file of a source tree (`…/src/…/*.ts`).
fn is_ts_entry(arg: &str) -> bool {
    let a = arg.replace('\\', "/");
    a.ends_with(".ts") && a.contains("/src/")
}

/// True when `entry` lies in an installed `@hienlh/ppm` package: the folder holding its `src/` has a `package.json`
/// naming that package.
fn in_ppm_package(entry: &Path) -> bool {
    entry.ancestors().skip(1).take(8).any(|dir| {
        dir.join("src").is_dir()
            && fs::read(dir.join("package.json"))
                .ok()
                .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
                .is_some_and(|pkg| pkg["name"] == crate::ops::upgrade::NPM_PACKAGE)
    })
}

/// A replaced executable's path as the process table shows it, with the mark of the replacement taken off.
fn strip_replaced_marks(exe: &Path) -> PathBuf {
    let s = exe.to_string_lossy();
    let s = s.strip_suffix(" (deleted)").unwrap_or(&s);
    let s = s.strip_suffix(".old").unwrap_or(s);
    PathBuf::from(s)
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.strip_prefix("//?/").unwrap_or(&s).to_owned();
        if cfg!(any(windows, target_os = "macos")) { s.to_lowercase() } else { s }
    };
    norm(a) == norm(b)
}

pub(crate) fn stop(p: &crate::platform::PinnedProcess) -> bool {
    let gone = |limit: Duration| {
        let deadline = Instant::now() + limit;
        loop {
            if !p.is_alive() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(100));
        }
    };
    let _ = p.terminate();
    if gone(LEFTOVER_STOP_WAIT) {
        return true;
    }
    let _ = p.kill();
    gone(Duration::from_secs(2))
}

/// True when `pid` is PPM 0.27's supervisor (`bun run <pkg>/src/services/supervisor.ts __supervise__ …`), still
/// running after `npm i -g` put this build in its package. `ppm restart` then asks it to self-replace rather than to
/// restart its server, whose entry is gone (ppm/95 T11).
#[cfg(unix)]
pub(crate) fn is_ts_supervisor(pid: u32) -> bool {
    proc_info::args(pid).is_some_and(|args| runs_ts_supervisor(&args))
}

fn runs_ts_supervisor(args: &[String]) -> bool {
    args.iter().any(|a| a == "__supervise__")
        && args.iter().any(|a| a.ends_with("/src/services/supervisor.ts") || a.ends_with("\\src\\services\\supervisor.ts"))
}

/// Sets `supervisorPid` in 0.27's `status.json` and nothing else, by an atomic rename like 0.27's own writes.
pub fn write_supervisor_pid(status_path: &Path, pid: u32) -> Result<(), String> {
    let raw = fs::read_to_string(status_path).map_err(|e| format!("cannot read {}: {e}", status_path.display()))?;
    let mut status: Map<String, Value> =
        serde_json::from_str(&raw).map_err(|e| format!("cannot parse {}: {e}", status_path.display()))?;
    status.insert("supervisorPid".into(), Value::from(pid));
    let mut tmp_name = status_path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(format!(".{}.tmp", std::process::id()));
    let tmp = status_path.with_file_name(tmp_name);
    let body = serde_json::to_string_pretty(&Value::Object(status)).map_err(|e| e.to_string())?;
    let written = fs::write(&tmp, body).and_then(|_| {
        if let Ok(meta) = fs::metadata(status_path) {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        fs::rename(&tmp, status_path)
    });
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", status_path.display()));
    }
    Ok(())
}

fn read_status(path: &Path) -> Map<String, Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default()
}

fn pid_at(status: &Map<String, Value>, key: &str) -> Option<u32> {
    status.get(key)?.as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&p| p > 1)
}

/// What the process table says about one PID.
#[cfg(unix)]
mod proc_info {
    use std::path::PathBuf;

    /// Unix always has a process table to read (`/proc`, or `ps`).
    pub fn readable() -> bool {
        true
    }

    #[cfg(target_os = "linux")]
    pub fn args(pid: u32) -> Option<Vec<String>> {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        Some(raw.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect())
    }

    #[cfg(target_os = "linux")]
    pub fn exe(pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    }

    /// The fields of `/proc/<pid>/stat` after the command name (which may hold spaces and parentheses).
    #[cfg(target_os = "linux")]
    fn stat_fields(pid: u32) -> Option<Vec<String>> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        Some(stat[stat.rfind(')')? + 1..].split_whitespace().map(str::to_owned).collect())
    }

    #[cfg(target_os = "linux")]
    pub fn parent(pid: u32) -> Option<u32> {
        stat_fields(pid)?.get(1)?.parse().ok()
    }

    /// Clock ticks since boot when the process started (`starttime`, field 22 of `stat`).
    #[cfg(target_os = "linux")]
    fn started(pid: u32) -> Option<u64> {
        stat_fields(pid)?.get(19)?.parse().ok()
    }

    #[cfg(target_os = "linux")]
    pub fn started_before(pid: u32, other: u32) -> bool {
        matches!((started(pid), started(other)), (Some(a), Some(b)) if a < b)
    }

    /// When the process started, in ms since the epoch: the boot time (`btime`) plus its start in clock ticks (100 a
    /// second, `USER_HZ` on every Linux PPM runs on).
    #[cfg(target_os = "linux")]
    pub fn started_at_ms(pid: u32) -> Option<u64> {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let btime: u64 = stat.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
        Some(btime * 1_000 + started(pid)? * 10)
    }

    #[cfg(target_os = "linux")]
    pub fn is_cloudflared(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "cloudflared")
    }

    #[cfg(not(target_os = "linux"))]
    fn ps(pid: u32, field: &str) -> Option<String> {
        let out = crate::hidden_spawn::command("ps").args(["-p", &pid.to_string(), "-o", field]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (out.status.success() && !text.is_empty()).then_some(text)
    }

    /// macOS has no `/proc`: `ps` gives the command line as one string, split on spaces (an argument with a space
    /// in it splits too, which a mode word such as `__edge__` never has).
    #[cfg(not(target_os = "linux"))]
    pub fn args(pid: u32) -> Option<Vec<String>> {
        Some(ps(pid, "command=")?.split_whitespace().map(str::to_owned).collect())
    }

    #[cfg(not(target_os = "linux"))]
    pub fn exe(pid: u32) -> Option<PathBuf> {
        ps(pid, "comm=").map(PathBuf::from)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn parent(pid: u32) -> Option<u32> {
        ps(pid, "ppid=")?.parse().ok()
    }

    /// Seconds since the process started, from `ps`'s `etime` (`[[dd-]hh:]mm:ss`; macOS `ps` has no `etimes`).
    #[cfg(not(target_os = "linux"))]
    fn age_secs(pid: u32) -> Option<u64> {
        super::parse_etime(&ps(pid, "etime=")?)
    }

    /// Whole seconds only: a process started within the same second as this one is not counted as older.
    #[cfg(not(target_os = "linux"))]
    pub fn started_before(pid: u32, other: u32) -> bool {
        matches!((age_secs(pid), age_secs(other)), (Some(a), Some(b)) if a > b)
    }

    /// When the process started, in ms since the epoch, to the second (`ps` gives its age in seconds).
    #[cfg(not(target_os = "linux"))]
    pub fn started_at_ms(pid: u32) -> Option<u64> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
        Some(now.saturating_sub(age_secs(pid)? * 1_000))
    }

    #[cfg(not(target_os = "linux"))]
    pub fn is_cloudflared(pid: u32) -> bool {
        exe(pid).is_some_and(|p| p.file_name().is_some_and(|n| n == "cloudflared"))
    }

}

/// Windows: one read of the process table (`NtQuerySystemInformation`) per question, and a process's command line read
/// on a handle whose creation time is checked, so a PID reused since the table was read is never described.
#[cfg(windows)]
mod proc_info {
    use crate::win_proc_tree::reaper::{read_windows_process_list, ProcessEntry};
    use std::path::PathBuf;

    fn entry(pid: u32) -> Option<ProcessEntry> {
        read_windows_process_list()?.into_iter().find(|e| e.pid == pid)
    }

    pub fn readable() -> bool {
        read_windows_process_list().is_some()
    }

    pub fn args(pid: u32) -> Option<Vec<String>> {
        let e = entry(pid)?;
        let line = crate::metrics_full::win_collect::read_process_command_line(pid, e.create_time_100ns)?;
        Some(super::split_windows_args(&line))
    }

    pub fn parent(pid: u32) -> Option<u32> {
        entry(pid).map(|e| e.ppid)
    }

    pub fn started_before(pid: u32, other: u32) -> bool {
        let Some(list) = read_windows_process_list() else { return false };
        let created = |p: u32| list.iter().find(|e| e.pid == p).map(|e| e.create_time_100ns).filter(|&t| t > 0);
        matches!((created(pid), created(other)), (Some(a), Some(b)) if a < b)
    }

    pub fn is_cloudflared(pid: u32) -> bool {
        entry(pid).is_some_and(|e| e.name == "cloudflared")
    }

    /// When the process started, in ms since the epoch (its creation `FILETIME`, 100 ns since 1601).
    pub fn started_at_ms(pid: u32) -> Option<u64> {
        let t = entry(pid)?.create_time_100ns;
        (t / 10_000).checked_sub(11_644_473_600_000)
    }

    /// The executable's full path (`QueryFullProcessImageNameW`, which follows a rename: 0.27's updater leaves its
    /// running `ppm.exe` as `ppm.exe.old`), read on a handle whose creation time matches the table's, so a PID reused
    /// since the table was read is never described.
    pub fn exe(pid: u32) -> Option<PathBuf> {
        exe_created(pid, entry(pid)?.create_time_100ns)
    }

    /// [`exe`] for a process whose creation time the caller already read from the table.
    pub fn exe_created(pid: u32, created: u64) -> Option<PathBuf> {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStringExt;
        #[repr(C)]
        #[derive(Default)]
        struct FileTime(u32, u32);
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
            fn CloseHandle(h: *mut c_void) -> i32;
            fn QueryFullProcessImageNameW(h: *mut c_void, flags: u32, name: *mut u16, size: *mut u32) -> i32;
            fn GetProcessTimes(h: *mut c_void, c: *mut FileTime, e: *mut FileTime, k: *mut FileTime, u: *mut FileTime) -> i32;
        }
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        // SAFETY: plain Win32 calls on a handle opened and closed here; the buffer outlives the call that fills it.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let (mut c, mut e, mut k, mut u) = (FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default());
            let same = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0
                && created != 0
                && ((c.1 as u64) << 32 | c.0 as u64) == created;
            let mut buf = vec![0u16; 32_768];
            let mut len = buf.len() as u32;
            let ok = same && QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0;
            CloseHandle(h);
            ok.then(|| PathBuf::from(std::ffi::OsString::from_wide(&buf[..len as usize])))
        }
    }
}

/// `ps`'s `etime` (`[[dd-]hh:]mm:ss`) in seconds.
#[cfg_attr(not(test), allow(dead_code))]
fn parse_etime(etime: &str) -> Option<u64> {
    let (days, rest) = match etime.trim().split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, etime.trim()),
    };
    let parts: Vec<u64> = rest.split(':').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let (h, m, s) = match parts[..] {
        [m, s] => (0, m, s),
        [h, m, s] => (h, m, s),
        _ => return None,
    };
    Some(days * 86_400 + h * 3_600 + m * 60 + s)
}

/// A Windows command line in words, enough to find a mode word (`__edge__`), which never has quotes or spaces: split on
/// whitespace outside double quotes, the quotes dropped.
#[cfg_attr(not(test), allow(dead_code))]
fn split_windows_args(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    fn seen(args: &[&str], exe: Option<&str>, started_before_self: bool) -> Seen {
        Seen {
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            exe: exe.map(PathBuf::from),
            started_before_self,
            started_before_status: true,
        }
    }

    const OWN: &str = "/home/u/.ppm/bin/ppm";
    fn judge(s: &Seen, fresh: bool) -> bool {
        // Only `/opt/g/@hienlh/ppm/src/…` is an installed `@hienlh/ppm` package here.
        ts_mode_from(Some(s), "__edge__", Some(Path::new(OWN)), fresh, &|p| p.starts_with("/opt/g/@hienlh/ppm"))
    }

    /// 0.27 run by Bun from an installed `@hienlh/ppm` package, or 0.27's compiled binary at the very path this binary
    /// now has (marked replaced, older than this process, no database of this build yet): 0.27's, and nothing else.
    #[test]
    fn only_a_proof_of_027s_code_or_binary_counts() {
        let bun = ["/usr/bin/bun", "run", "/opt/g/@hienlh/ppm/src/services/edge-forwarder.ts", "__edge__", "8080"];
        assert!(judge(&seen(&bun, Some("/usr/bin/bun"), false), false));
        assert!(judge(&seen(&[OWN, "__edge__", "8080"], Some("/home/u/.ppm/bin/ppm (deleted)"), true), true));
        assert!(judge(&seen(&[OWN, "__edge__"], Some("/home/u/.ppm/bin/ppm.old"), true), true));
        assert!(judge(&seen(&[OWN, "__edge__"], Some(OWN), true), true));

        // An unrelated older process: the mode word, older than this one, in a fresh folder, but another program.
        assert!(!judge(&seen(&["/usr/bin/sh", "-c", "x", "__edge__"], Some("/usr/bin/sh"), true), true));
        // Bun running a .ts file that is not in a `@hienlh/ppm` package.
        let other_ts = ["/usr/bin/bun", "run", "/home/u/app/src/edge.ts", "__edge__"];
        assert!(!judge(&seen(&other_ts, Some("/usr/bin/bun"), true), true));
        // This binary's path, but not older than this process, or in a folder this build already uses: this build's own.
        assert!(!judge(&seen(&[OWN, "__edge__"], Some(OWN), false), true));
        assert!(!judge(&seen(&[OWN, "__edge__"], Some(OWN), true), false));
        // This binary's path and older, but started after 0.27 last wrote its status: a PID 0.27 recorded that another
        // PPM from the same binary has taken since.
        let reused = Seen { started_before_status: false, ..seen(&[OWN, "__edge__"], Some(OWN), true) };
        assert!(!judge(&reused, true));
        // An unknown executable never proves the second case; no mode word, nothing at all.
        assert!(!judge(&seen(&[OWN, "__edge__"], None, true), true));
        assert!(!judge(&seen(&bun[..3], Some("/usr/bin/bun"), true), true));
        assert!(!ts_mode_from(None, "__edge__", Some(Path::new(OWN)), true, &|_| true));
    }

    /// Refusing to start needs no proof: only a process provably this build's own (this binary, and not an older one in
    /// a folder this build never ran in) is let through.
    #[test]
    fn only_this_builds_own_process_does_not_refuse_the_start() {
        let h = |fresh| Handover {
            ts_home: PathBuf::from("/h"),
            rs_home: PathBuf::from("/h"),
            shim: None,
            managed: false,
            own_pid: 1,
            own_exe: Some(PathBuf::from(OWN)),
            fresh,
            status_written_ms: None,
        };
        assert!(own_build(Some(Path::new(OWN)), &h(false), true), "this build's running server");
        assert!(!own_build(Some(Path::new(OWN)), &h(true), true), "0.27's binary at this path, in a fresh folder");
        assert!(!own_build(Some(Path::new("/home/u/.ppm/bin/ppm-0.27")), &h(false), false), "another binary");
        assert!(!own_build(None, &h(false), false), "an executable that cannot be read refuses");
    }

    #[test]
    fn a_ppm_package_is_read_from_its_own_package_json() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("node_modules/@hienlh/ppm");
        fs::create_dir_all(pkg.join("src/services")).unwrap();
        let entry = pkg.join("src/services/edge-forwarder.ts");
        assert!(!in_ppm_package(&entry), "no package.json");
        fs::write(pkg.join("package.json"), r#"{"name":"left-pad"}"#).unwrap();
        assert!(!in_ppm_package(&entry), "another package");
        fs::write(pkg.join("package.json"), r#"{"name":"@hienlh/ppm","version":"0.27.3"}"#).unwrap();
        assert!(in_ppm_package(&entry));
        assert!(is_ts_entry(r"C:\Users\u\.bun\install\global\node_modules\@hienlh\ppm\src\index.ts"));
        assert!(!is_ts_entry("/opt/x/src/index.js") && !is_ts_entry("/opt/x/lib/index.ts"));
    }

    #[test]
    fn etime_reads_every_form_ps_prints() {
        assert_eq!(parse_etime("00:05"), Some(5));
        assert_eq!(parse_etime(" 12:34 "), Some(754));
        assert_eq!(parse_etime("01:02:03"), Some(3723));
        assert_eq!(parse_etime("2-01:00:00"), Some(2 * 86_400 + 3_600));
        assert_eq!(parse_etime("x"), None);
        assert_eq!(parse_etime("1:2:3:4"), None);
    }

    #[test]
    fn windows_command_lines_split_outside_quotes() {
        assert_eq!(
            split_windows_args(r#""C:\Program Files\bun\bun.exe" run "C:\a b\src\index.ts" __supervise__ 8080"#),
            vec![r"C:\Program Files\bun\bun.exe", "run", r"C:\a b\src\index.ts", "__supervise__", "8080"]
        );
        assert_eq!(split_windows_args("  ppm.exe   __edge__ "), vec!["ppm.exe", "__edge__"]);
    }

    #[test]
    fn only_a_folder_with_no_database_of_this_build_is_fresh() {
        let dir = tempfile::tempdir().unwrap();
        assert!(no_rs_database(dir.path()));
        fs::write(dir.path().join("ppm.db"), "").unwrap();
        assert!(no_rs_database(dir.path()), "0.27's own database");
        fs::write(dir.path().join("ppm-rs.dev.db"), "").unwrap();
        assert!(!no_rs_database(dir.path()));
        assert!(no_rs_database(&dir.path().join("missing")));
    }

    /// A child started more than a second after this process reads as younger, and this process as its parent: the order
    /// this build reads ages in. (Its own parent is no good here: a `timeout` or shell that execs the test binary starts
    /// in the same clock tick, and a tie is rightly not "started before". macOS counts whole seconds.)
    #[test]
    fn a_parent_started_before_its_child() {
        let me = std::process::id();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let mut cmd = if cfg!(windows) {
            let mut c = std::process::Command::new("ping");
            c.args(["-n", "6", "127.0.0.1"]);
            c
        } else {
            let mut c = std::process::Command::new("sleep");
            c.arg("5");
            c
        };
        let mut child = cmd.stdout(std::process::Stdio::null()).spawn().expect("a child process");
        let kid = child.id();
        let (older, younger, parent) =
            (proc_info::started_before(me, kid), proc_info::started_before(kid, me), proc_info::parent(kid));
        let _ = child.kill();
        let _ = child.wait();
        assert!(older, "this process started before its child");
        assert!(!younger, "the child did not start before this process");
        assert_eq!(parent, Some(me));
        assert!(proc_info::readable());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};

    #[test]
    fn the_handoff_changes_supervisor_pid_and_nothing_else() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("status.json");
        fs::write(&path, r#"{"supervisorPid":4100,"state":"upgrading","edgePid":4200,"shareUrl":"https://a.trycloudflare.com","port":8080}"#)
            .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        write_supervisor_pid(&path, 5150).unwrap();
        let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            after,
            serde_json::json!({"supervisorPid":5150,"state":"upgrading","edgePid":4200,"shareUrl":"https://a.trycloudflare.com","port":8080})
        );
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1, "no temp file left beside it");
    }

    #[test]
    fn a_ts_supervisor_is_bun_running_the_ts_entry_in_supervise_mode() {
        let args = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let pkg = "/home/u/.npm-global/lib/node_modules/@hienlh/ppm";
        assert!(runs_ts_supervisor(&args(&format!(
            "/home/u/.bun/bin/bun run {pkg}/src/services/supervisor.ts __supervise__ 8080 0.0.0.0 --share"
        ))));
        // This build under 0.27's unit (the launcher's child) and on its own: not 0.27's supervisor.
        assert!(!runs_ts_supervisor(&args(&format!(
            "{pkg}/node_modules/@hienlh/ppm-linux-x64/ppm __supervise__ 8080 0.0.0.0 --share"
        ))));
        // 0.27's server and edge, run from the same package, are not its supervisor.
        assert!(!runs_ts_supervisor(&args(&format!("/home/u/.bun/bin/bun run {pkg}/src/server/index.ts __serve__ 0 127.0.0.1"))));
        assert!(!runs_ts_supervisor(&args(&format!(
            "/home/u/.bun/bin/bun run {pkg}/src/services/edge-forwarder.ts __edge__ 8080 0.0.0.0"
        ))));
    }

    #[test]
    fn this_process_is_not_a_ts_supervisor() {
        assert!(!is_ts_supervisor(std::process::id()));
    }

    struct Proc(Child);
    impl Drop for Proc {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    impl Proc {
        fn pid(&self) -> u32 {
            self.0.id()
        }
        fn reaped(&mut self) -> bool {
            for _ in 0..50 {
                if self.0.try_wait().unwrap().is_some() {
                    return true;
                }
                thread::sleep(Duration::from_millis(100));
            }
            false
        }
    }

    /// Waits until `p` shows its new image: the spawner is let go inside `execve` (vfork), a moment before the child's
    /// arguments and name are in place, so `/proc/<pid>/cmdline` can still read empty.
    fn settled(p: Proc) -> Proc {
        for _ in 0..100 {
            if proc_info::args(p.pid()).is_some_and(|a| !a.is_empty()) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        p
    }

    /// An installed `@hienlh/ppm` package of 0.27 (its `package.json` and `src/`), shared by the tests of this process.
    fn ts_package() -> PathBuf {
        static PKG: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        PKG.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("ppm285-ts-pkg-{}", std::process::id())).join("node_modules/@hienlh/ppm");
            fs::create_dir_all(dir.join("src/services")).unwrap();
            fs::write(dir.join("package.json"), r#"{"name":"@hienlh/ppm","version":"0.27.3"}"#).unwrap();
            dir
        })
        .clone()
    }

    /// 0.27 running a mode the way Bun runs it, `<runtime> <pkg>/src/services/edge-forwarder.ts __edge__ …`: here
    /// `sh -c 'sleep 60; :' <entry> __edge__ 8080` (`$0` is the entry, `$1` the word; the `:` keeps sh from exec'ing
    /// sleep in its place).
    fn ts_mode(mode: &str) -> Proc {
        let entry = ts_package().join("src/services/edge-forwarder.ts");
        let entry = entry.to_string_lossy().into_owned();
        settled(Proc(Command::new("sh").args(["-c", "sleep 60; :", &entry, mode, "8080"]).stdin(Stdio::null()).spawn().unwrap()))
    }

    /// A program that merely has the mode word among its arguments, as anything on the machine could.
    fn lookalike(mode: &str) -> Proc {
        settled(Proc(Command::new("sh").args(["-c", "sleep 60; :", mode, "8080"]).stdin(Stdio::null()).spawn().unwrap()))
    }

    fn fake_cloudflared(dir: &Path) -> Proc {
        // A link, not a copy: a freshly written executable is "text file busy" while another test thread forks.
        let bin = dir.join("cloudflared");
        std::os::unix::fs::symlink("/bin/sleep", &bin).unwrap();
        settled(Proc(Command::new(&bin).arg("60").spawn().unwrap()))
    }

    fn handover(tmp: &Path) -> Handover {
        Handover {
            ts_home: tmp.join(".ppm"),
            rs_home: tmp.join(".ppm-rs"),
            shim: None,
            managed: true,
            own_pid: std::process::id(),
            own_exe: std::env::current_exe().ok(),
            fresh: false,
            status_written_ms: None,
        }
    }

    fn status_of(v: Value) -> Map<String, Value> {
        serde_json::from_value(v).unwrap()
    }

    /// Each leftover is stopped only once its PID is shown to be what 0.27's status calls it: a PID now held by
    /// something else (here a plain `sleep` named as the share host, and a `__edge__` process named as the tunnel) is
    /// left alone.
    #[test]
    fn only_what_the_status_names_and_proves_to_be_027s_is_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let mut edge = ts_mode("__edge__");
        let mut tunnel = fake_cloudflared(tmp.path());
        let stranger = Proc(Command::new("sleep").arg("60").spawn().unwrap());
        let edge_as_tunnel = ts_mode("__edge__");
        let status = status_of(serde_json::json!({
            "edgePid": edge.pid(),
            "tunnelPid": tunnel.pid(),
            "shareHostPid": stranger.pid(),
            "shareHostTunnelPid": edge_as_tunnel.pid(),
        }));
        let lines = stop_leftovers(&status, &handover(tmp.path()));
        assert!(edge.reaped() && tunnel.reaped(), "{lines:?}");
        assert!(super::super::is_pid_running(stranger.pid()));
        assert!(super::super::is_pid_running(edge_as_tunnel.pid()));
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[0].starts_with("Stopped PPM 0.27's edge forwarder"), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains(&format!("shareHostPid {} is now another process", stranger.pid()))));
    }

    /// The safety case: a process older than this one, in a folder where this build has no database yet, carrying the
    /// mode word and named by 0.27's status, is still left alone when nothing proves it is 0.27's (not 0.27's code, not
    /// this binary's path). Age and folder never count on their own.
    #[test]
    fn an_unrelated_older_process_survives_the_takeover() {
        let tmp = tempfile::tempdir().unwrap();
        let older = lookalike("__edge__");
        // A process started after it plays this supervisor, so `older` really is the older one.
        let me = settled(Proc(Command::new("sleep").arg("60").spawn().unwrap()));
        let mut h = handover(tmp.path());
        h.own_pid = me.pid();
        h.fresh = true;
        assert!(proc_info::started_before(older.pid(), me.pid()));
        let status = status_of(serde_json::json!({ "edgePid": older.pid(), "pid": older.pid() }));
        let lines = stop_leftovers(&status, &h);
        assert!(super::super::is_pid_running(older.pid()), "{lines:?}");
        assert_eq!(lines, vec![format!("PPM 0.27's edgePid {} is now another process; left alone", older.pid())]);
        assert_eq!(still_running(&status, &h), None);
    }

    /// A live 0.27 server or supervisor stops the start; a dead PID, or one that is no longer 0.27's, does not.
    #[test]
    fn a_running_027_server_or_supervisor_stops_the_start() {
        let tmp = tempfile::tempdir().unwrap();
        let h = handover(tmp.path());
        let server = ts_mode("__serve__");
        let status = status_of(serde_json::json!({ "pid": server.pid(), "supervisorPid": 2_000_000 }));
        assert_eq!(still_running(&status, &h), Some(format!("PPM 0.27's server is still running (PID {})", server.pid())));
        let supervisor = ts_mode("__supervise__");
        let status = status_of(serde_json::json!({ "supervisorPid": supervisor.pid() }));
        assert_eq!(
            still_running(&status, &h),
            Some(format!("PPM 0.27's supervisor is still running (PID {})", supervisor.pid()))
        );
        let stranger = Proc(Command::new("sleep").arg("60").spawn().unwrap());
        let status = status_of(serde_json::json!({ "pid": stranger.pid(), "supervisorPid": 2_000_000 }));
        assert_eq!(still_running(&status, &h), None);
    }

    /// The handoff is only for the 0.27 supervisor that started this process's launcher, outside a service manager,
    /// mid-upgrade. Here the test process plays the launcher (its parent plays 0.27's supervisor when it carries
    /// `__supervise__`, which a test runner's parent never does).
    #[test]
    fn the_handoff_is_only_for_the_027_supervisor_that_started_the_launcher() {
        let tmp = tempfile::tempdir().unwrap();
        let me = std::process::id();
        let parent = proc_info::parent(me).unwrap();
        let mut h = handover(tmp.path());
        h.managed = false;
        h.shim = Some(me);
        h.own_pid = 1_999_999;
        let status = status_of(serde_json::json!({ "state": "upgrading", "supervisorPid": parent }));
        // The parent is not a 0.27 supervisor.
        assert_eq!(handoff_target(&status, &h), None);

        // A launcher whose parent is a 0.27 supervisor: `sh -c` with `__supervise__` as `$0`, starting a child.
        let mut child = Command::new("sh")
            .args(["-c", "sleep 60 & echo $!; wait", "__supervise__", "8080", "0.0.0.0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = String::new();
        use std::io::BufRead;
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut out).unwrap();
        let launcher_parent = settled(Proc(child));
        let launcher: u32 = out.trim().parse().unwrap();
        h.shim = Some(launcher);
        let status = status_of(serde_json::json!({ "state": "upgrading", "supervisorPid": launcher_parent.pid() }));
        assert_eq!(handoff_target(&status, &h), Some(launcher_parent.pid()));
        // Not mid-upgrade, under a service manager, or not started by the launcher: no handoff.
        let mut running = status.clone();
        running.insert("state".into(), "running".into());
        assert_eq!(handoff_target(&running, &h), None);
        h.managed = true;
        assert_eq!(handoff_target(&status, &h), None);
        h.managed = false;
        h.shim = None;
        assert_eq!(handoff_target(&status, &h), None);
        let _ = Command::new("kill").arg(launcher.to_string()).status();
    }

    /// The takeover runs once per data home: it stops 0.27's edge and records that it ran, and a later start leaves
    /// an edge the same status names alone. 0.27's folder is not written.
    #[test]
    fn the_takeover_runs_once_per_home_and_writes_nothing_into_027s_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let h = handover(tmp.path());
        fs::create_dir_all(&h.ts_home).unwrap();
        fs::create_dir_all(&h.rs_home).unwrap();
        let mut edge = ts_mode("__edge__");
        let status_path = h.ts_home.join("status.json");
        fs::write(&status_path, serde_json::json!({ "state": "upgrading", "supervisorPid": 2_000_000, "edgePid": edge.pid() }).to_string())
            .unwrap();
        let before = fs::read(&status_path).unwrap();

        let lines = take_over_once(&h).unwrap();
        assert!(edge.reaped(), "{lines:?}");
        assert_eq!(lines, vec![format!("Stopped PPM 0.27's edge forwarder (PID {})", edge.pid())]);
        let record: Value = serde_json::from_str(&fs::read_to_string(h.rs_home.join(DONE_MARKER)).unwrap()).unwrap();
        assert_eq!(record["did"][0], lines[0].as_str());
        assert_eq!(fs::read(&status_path).unwrap(), before);
        assert_eq!(fs::read_dir(&h.ts_home).unwrap().count(), 1);

        let second = ts_mode("__edge__");
        fs::write(&status_path, serde_json::json!({ "edgePid": second.pid() }).to_string()).unwrap();
        assert_eq!(take_over_once(&h).unwrap(), Vec::<String>::new());
        assert!(super::super::is_pid_running(second.pid()));
    }

    /// Upgrade, the documented way back to 0.27 (this build's database moved aside, the marker left behind), upgrade
    /// again: the takeover runs again and stops the 0.27 that ran in between, instead of trusting the old marker
    /// (ppm/415). With this build's database there, the marker still holds.
    #[test]
    fn after_going_back_to_027_the_next_upgrade_takes_over_again() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = handover(tmp.path());
        fs::create_dir_all(&h.ts_home).unwrap();
        fs::create_dir_all(&h.rs_home).unwrap();
        fs::write(h.rs_home.join(DONE_MARKER), "{}").unwrap();
        let status_path = h.ts_home.join("status.json");
        // The 0.27 that ran after the way back left its edge behind.
        let mut edge = ts_mode("__edge__");
        fs::write(&status_path, serde_json::json!({ "edgePid": edge.pid() }).to_string()).unwrap();
        // This build's database is still there: the marker holds and nothing is stopped.
        h.fresh = false;
        assert_eq!(take_over_once(&h).unwrap(), Vec::<String>::new());
        assert!(super::super::is_pid_running(edge.pid()));
        // Moved aside, as the way back does: the takeover runs again.
        h.fresh = true;
        let lines = take_over_once(&h).unwrap();
        assert!(edge.reaped(), "{lines:?}");
        assert_eq!(lines, vec![format!("Stopped PPM 0.27's edge forwarder (PID {})", edge.pid())]);
        let record: Value = serde_json::from_str(&fs::read_to_string(h.rs_home.join(DONE_MARKER)).unwrap()).unwrap();
        assert_eq!(record["did"][0], lines[0].as_str(), "the marker is written again");
        // A 0.27 server running again after the way back stops the start, as on the first upgrade.
        let server = ts_mode("__serve__");
        fs::write(&status_path, serde_json::json!({ "pid": server.pid() }).to_string()).unwrap();
        assert!(take_over_once(&h).unwrap_err().contains("still running"));
    }

    /// A start that took over and then waited on data too old to import forgets it, so the start after PPM 0.27 has
    /// run again stops that run's edge too.
    #[test]
    fn a_forgotten_takeover_runs_again_at_the_next_start() {
        let tmp = tempfile::tempdir().unwrap();
        let h = handover(tmp.path());
        fs::create_dir_all(&h.ts_home).unwrap();
        fs::create_dir_all(&h.rs_home).unwrap();
        let status_path = h.ts_home.join("status.json");
        let mut first = ts_mode("__edge__");
        fs::write(&status_path, serde_json::json!({ "edgePid": first.pid() }).to_string()).unwrap();
        take_over_once(&h).unwrap();
        assert!(first.reaped() && h.rs_home.join(DONE_MARKER).exists());

        forget(&h.rs_home).unwrap();
        assert!(!h.rs_home.join(DONE_MARKER).exists());
        forget(&h.rs_home).expect("nothing to forget is not an error");
        let mut second = ts_mode("__edge__");
        fs::write(&status_path, serde_json::json!({ "edgePid": second.pid() }).to_string()).unwrap();
        let lines = take_over_once(&h).unwrap();
        assert!(second.reaped(), "{lines:?}");
        assert_eq!(lines, vec![format!("Stopped PPM 0.27's edge forwarder (PID {})", second.pid())]);
    }

    #[test]
    fn a_test_run_skips_the_takeover_in_the_users_real_ppm_and_not_in_a_scratch_one() {
        // Reads only: `refused_under_test` decides, and nothing here runs the takeover itself.
        let real = std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".ppm");
        let line = refused_under_test(&real).expect("the real ~/.ppm is refused under cargo test");
        assert!(line.starts_with("Not taking over PPM 0.27:") && line.contains("cargo test"), "{line}");
        let scratch = tempfile::tempdir().unwrap();
        assert_eq!(refused_under_test(&scratch.path().join(".ppm")), None);
    }

    /// 0.27's folder is `PPM_HOME`, else `~/.ppm`, and never while this build names a home of its own: its PPM
    /// Assistant's shell on `~/.ppm-rs` sets `PPM_HOME` and `PPM_RS_HOME` both to that home.
    #[test]
    fn is_ts_home_is_0_27s_folder_unless_this_build_names_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let user = tmp.path();
        let ts = user.join(".ppm");
        let rs = user.join(".ppm-rs");
        fs::create_dir_all(&ts).unwrap();
        fs::create_dir_all(&rs).unwrap();
        let os = |p: &Path| Some(p.as_os_str().to_owned());
        assert!(is_ts_home_in(&ts, None, None, Some(user)));
        assert!(!is_ts_home_in(&rs, None, None, Some(user)));
        assert!(is_ts_home_in(&rs, os(&rs), None, Some(user)), "0.27 run with PPM_HOME");
        assert!(!is_ts_home_in(&ts, os(&rs), None, Some(user)));
        assert!(!is_ts_home_in(&rs, os(&rs), os(&rs), Some(user)), "the Assistant's shell");
        assert!(!is_ts_home_in(&ts, None, os(&ts), Some(user)), "PPM_RS_HOME names 0.27's folder");
        assert!(!is_ts_home_in(&ts, None, None, None));
    }

    /// `ts_still_running` reads 0.27's status in the folder it is given and names a live server.
    #[test]
    fn ts_still_running_names_a_live_027_server_from_its_status() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(ts_still_running(tmp.path()), None);
        let server = ts_mode("__serve__");
        fs::write(tmp.path().join("status.json"), serde_json::json!({ "pid": server.pid() }).to_string()).unwrap();
        assert_eq!(ts_still_running(tmp.path()), Some(format!("PPM 0.27's server is still running (PID {})", server.pid())));
    }

    /// With 0.27 still running the start is refused and nothing is recorded, so the next start tries again.
    #[test]
    fn a_refused_takeover_records_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let h = handover(tmp.path());
        fs::create_dir_all(&h.ts_home).unwrap();
        fs::create_dir_all(&h.rs_home).unwrap();
        let server = ts_mode("__serve__");
        fs::write(h.ts_home.join("status.json"), serde_json::json!({ "pid": server.pid() }).to_string()).unwrap();
        let err = take_over_once(&h).unwrap_err();
        assert_eq!(err, format!("PPM 0.27's server is still running (PID {}); stop it first", server.pid()));
        assert!(!h.rs_home.join(DONE_MARKER).exists());
        assert!(super::super::is_pid_running(server.pid()));
    }
}
