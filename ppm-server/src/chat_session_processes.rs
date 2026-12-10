//! Stops what an AI chat left running on Linux (`src/services/chat-session-processes/` in TS
//! `b22b8718`): servers, emulators, and daemons its commands started and walked away from.
//!
//! Every command a chat's Claude CLI runs is wrapped by `CLAUDE_CODE_SHELL_PREFIX` (`run`) into
//! a transient systemd scope (`ppmcmd-<uuid>.scope`) under `app-ppmchat-<instance>-<session>.slice`,
//! and a `systemd-run` shim on `PATH` routes agent-started `systemd-run --user` units into the
//! same session slice unless the caller names a slice explicitly.
//!
//! - On non-Linux hosts or Linux without a working systemd user manager, routing stays off and
//!   all hooks are clean no-ops.
//! - At `ai.leftover_processes_idle_minutes == 0` (the default), commands are routed all the same,
//!   while the idle sweep and session deletion only log what they would have stopped (against
//!   `LOG_ONLY_IDLE_MINUTES = 30`, each unit once while it lasts) instead of stopping anything.
//! - Startup sweep and `stop_command_scopes_sync` act even at `0`, because they stop only
//!   `ppmcmd-*` scopes that would have died with PPM's cgroup before commands had scopes of their own.

#[cfg(any(target_os = "linux", test))]
use serde_json::Value;
#[cfg(any(target_os = "linux", test))]
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;

pub(crate) mod memory;

/// Unset means 0: nothing is stopped on idle or delete until a limit is set, only logged.
#[cfg(any(target_os = "linux", test))]
pub const DEFAULT_LEFTOVER_IDLE_MINUTES: u64 = 0;
/// With no limit set, the server log names what this limit would have stopped.
#[cfg(target_os = "linux")]
pub const LOG_ONLY_IDLE_MINUTES: u64 = 30;
/// A day: anything longer is "never", which is 0.
#[cfg(any(target_os = "linux", test))]
pub const MAX_LEFTOVER_IDLE_MINUTES: u64 = 1440;

/// What the CLI's commands read to know their session's slice.
#[cfg(any(target_os = "linux", test))]
pub const SLICE_ENV: &str = "PPM_CHAT_SLICE";
/// Directory under `<ppm-home>/bin/` holding the two scripts; how an inherited copy is recognised.
#[cfg(any(target_os = "linux", test))]
pub const SESSION_SHELL_DIR: &str = "chat-session-shell";
/// Name prefix of the scope every command runs in, as opposed to a unit the agent made itself.
#[cfg(any(target_os = "linux", test))]
pub const COMMAND_SCOPE_PREFIX: &str = "ppmcmd-";

#[cfg(any(target_os = "linux", test))]
pub fn is_valid_leftover_idle_minutes(value: &Value) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return (n <= MAX_LEFTOVER_IDLE_MINUTES).then_some(n);
    }
    if let Some(n) = value.as_f64() {
        if n.is_finite()
            && n.fract() == 0.0
            && (0.0..=(MAX_LEFTOVER_IDLE_MINUTES as f64)).contains(&n)
        {
            return Some(n as u64);
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
pub fn leftover_idle_minutes_from_ai(ai: &Value) -> u64 {
    ai.get("leftover_processes_idle_minutes")
        .and_then(is_valid_leftover_idle_minutes)
        .unwrap_or(DEFAULT_LEFTOVER_IDLE_MINUTES)
}

#[cfg(any(target_os = "linux", test))]
fn is_lowercase_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &c) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if c != b'-' {
                return false;
            }
        } else if !matches!(c, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    true
}

#[cfg(any(target_os = "linux", test))]
pub fn instance_tag(db_path: &str) -> String {
    format!("{:x}", Sha256::digest(db_path.as_bytes()))[..8].to_owned()
}

#[cfg(any(target_os = "linux", test))]
pub fn instance_slice_name(instance: &str) -> String {
    format!("app-ppmchat-{instance}.slice")
}

/// Returns `None` for an id that is not a lowercase UUID: it could not be read back from the name.
#[cfg(any(target_os = "linux", test))]
pub fn session_slice_name(instance: &str, session_id: &str) -> Option<String> {
    if !is_lowercase_uuid(session_id) {
        return None;
    }
    Some(format!(
        "app-ppmchat-{instance}-{}.slice",
        session_id.replace('-', "")
    ))
}

#[cfg(any(target_os = "linux", test))]
pub fn session_id_of_slice(instance: &str, slice_name: &str) -> Option<String> {
    let prefix = format!("app-ppmchat-{instance}-");
    let hex = slice_name.strip_prefix(&prefix)?.strip_suffix(".slice")?;
    if hex.len() != 32 || !hex.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

/// Extracts the PPM session id a Claude CLI invocation is spawned for (`chatSessionIdOf` in TS).
/// A fork's first CLI (`--fork-session` with `--resume` and no `--session-id`) is left untracked
/// rather than filed under the session it was forked from.
pub fn chat_session_id_from_args<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut session_id: Option<&'a str> = None;
    let mut resume: Option<&'a str> = None;
    let mut fork_session = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        if arg == "--fork-session" {
            fork_session = true;
        } else if arg == "--session-id" {
            if let Some(&val) = args.get(i + 1) {
                if !val.is_empty() {
                    session_id = Some(val);
                }
                i += 1;
            }
        } else if let Some(val) = arg.strip_prefix("--session-id=") {
            if !val.is_empty() {
                session_id = Some(val);
            }
        } else if arg == "--resume" {
            if let Some(&val) = args.get(i + 1) {
                if !val.is_empty() {
                    resume = Some(val);
                }
                i += 1;
            }
        } else if let Some(val) = arg.strip_prefix("--resume=") {
            if !val.is_empty() {
                resume = Some(val);
            }
        }
        i += 1;
    }
    session_id.or_else(|| if fork_session { None } else { resume })
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionShell {
    /// The `CLAUDE_CODE_SHELL_PREFIX` script.
    pub prefix: PathBuf,
    /// Directory put first on the CLI's `PATH`, holding the `systemd-run` shim.
    pub path_dir: PathBuf,
    /// File that, while it exists, has the prefix run every command untracked: `systemd-run` is failing.
    pub untracked: PathBuf,
}

#[cfg(any(target_os = "linux", test))]
fn is_ours(path: &str) -> bool {
    path.contains(&format!("/{SESSION_SHELL_DIR}/"))
}

/// Returns the CLI environment with its commands routed into `slice`, or with no routing at all
/// when `slice` is `None`. Either way any inherited PPM routing is dropped first.
#[cfg(any(target_os = "linux", test))]
pub fn with_session_slice(
    env: &HashMap<String, String>,
    slice: Option<&str>,
    shell: Option<&SessionShell>,
) -> HashMap<String, String> {
    let mut out = env.clone();
    out.remove(SLICE_ENV);
    if out
        .get("CLAUDE_CODE_SHELL_PREFIX")
        .is_some_and(|p| is_ours(p))
    {
        out.remove("CLAUDE_CODE_SHELL_PREFIX");
    }
    let Some(raw_path) = out.get("PATH").cloned() else {
        return out;
    };
    let filtered: Vec<&str> = raw_path
        .split(':')
        .filter(|dir| !dir.is_empty() && !is_ours(&format!("{dir}/")))
        .collect();
    out.insert("PATH".to_owned(), filtered.join(":"));

    let (Some(slice), Some(shell)) = (slice, shell) else {
        return out;
    };
    let Some(prefix_str) = shell.prefix.to_str() else {
        return out;
    };
    let Some(path_dir_str) = shell.path_dir.to_str() else {
        return out;
    };
    // The CLI splits a prefix at its last " -" into program and flags, so such a path cannot be
    // passed at all. A non-empty prefix of the user's own wins, and the session goes untracked;
    // an exported empty string is treated as unset (matching TS truthiness in session-slice.ts).
    if prefix_str.contains(" -")
        || out
            .get("CLAUDE_CODE_SHELL_PREFIX")
            .is_some_and(|v| !v.is_empty())
    {
        return out;
    }
    out.insert(SLICE_ENV.to_owned(), slice.to_owned());
    out.insert("CLAUDE_CODE_SHELL_PREFIX".to_owned(), prefix_str.to_owned());
    let mut new_path = Vec::with_capacity(filtered.len() + 1);
    new_path.push(path_dir_str);
    new_path.extend(filtered);
    out.insert("PATH".to_owned(), new_path.join(":"));
    out
}

/// Pure session activity snapshot queried from `Chats`.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SessionActivity {
    pub busy: bool,
    pub last_active_at: Option<i64>,
}

/// Pure unit snapshot (`leftover-decisions.ts`).
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitSnapshot {
    pub name: String,
    pub comms: Vec<String>,
    pub attached: bool,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionClock {
    pub first_seen_at: i64,
    pub last_active_at: i64,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepReason {
    Idle,
    Startup,
}

#[cfg(any(target_os = "linux", test))]
pub fn advance_clock(
    clock: Option<SessionClock>,
    now: i64,
    busy: bool,
    last_active_at: Option<i64>,
) -> SessionClock {
    let mut next = clock.unwrap_or(SessionClock {
        first_seen_at: now,
        last_active_at: 0,
    });
    if busy {
        next.last_active_at = now;
    } else if let Some(at) = last_active_at.filter(|&v| v > 0) {
        next.last_active_at = next.last_active_at.max(at);
    }
    next
}

#[cfg(any(target_os = "linux", test))]
pub fn idle_past_limit(clock: SessionClock, now: i64, busy: bool, idle_ms: i64) -> bool {
    if busy || idle_ms <= 0 {
        return false;
    }
    now - clock.first_seen_at.max(clock.last_active_at) >= idle_ms
}

#[cfg(any(target_os = "linux", test))]
pub fn is_command_scope(unit: &str) -> bool {
    unit.starts_with(COMMAND_SCOPE_PREFIX)
}

#[cfg(any(target_os = "linux", test))]
pub fn units_to_stop(units: &[UnitSnapshot], why: SweepReason) -> Vec<UnitSnapshot> {
    units
        .iter()
        .filter(|u| !u.attached && (why == SweepReason::Idle || is_command_scope(&u.name)))
        .cloned()
        .collect()
}

/// Formats `ppm-tablet-emulator.service (qemu-system-x86, netsimd), command (sleep ×2)`, capped to
/// one log line (preserving first-seen process-name order per unit).
#[cfg(any(target_os = "linux", test))]
pub fn describe_units(units: &[UnitSnapshot], max_chars: usize) -> String {
    let parts: Vec<String> = units
        .iter()
        .map(|u| {
            let mut counts: Vec<(&str, usize)> = Vec::new();
            for c in &u.comms {
                if let Some(slot) = counts.iter_mut().find(|(k, _)| *k == c.as_str()) {
                    slot.1 += 1;
                } else {
                    counts.push((c.as_str(), 1));
                }
            }
            let what: Vec<String> = counts
                .into_iter()
                .map(|(c, n)| {
                    if n > 1 {
                        format!("{c} ×{n}")
                    } else {
                        c.to_owned()
                    }
                })
                .collect();
            let head = if is_command_scope(&u.name) {
                "command"
            } else {
                u.name.as_str()
            };
            if what.is_empty() {
                head.to_owned()
            } else {
                format!("{head} ({})", what.join(", "))
            }
        })
        .collect();
    let text = parts.join(", ");
    if text.chars().count() <= max_chars {
        text
    } else if max_chars == 0 {
        String::new()
    } else {
        let mut out: String = text.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

#[cfg(target_os = "linux")]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(target_os = "linux")]
pub fn prefix_script(systemd_run: &str, untracked: &str) -> String {
    let untracked_q = shell_quote(untracked);
    let systemd_run_q = shell_quote(systemd_run);
    format!(
        "#!/bin/sh\n\
# Written by PPM: runs one command of an AI chat inside that chat's systemd slice, so PPM can\n\
# stop whatever the command leaves running. $1 is the whole command line the Claude CLI built.\n\
shell=${{CLAUDE_CODE_SHELL:-${{SHELL:-/bin/bash}}}}\n\
case \"$shell\" in */zsh|*/bash) ;; *) shell=/bin/bash ;; esac\n\
[ -n \"${SLICE_ENV}\" ] || exec \"$shell\" -c \"$1\"\n\
[ ! -e {untracked_q} ] || exec \"$shell\" -c \"$1\"\n\
read -r id < /proc/sys/kernel/random/uuid\n\
exec {systemd_run_q} --user --scope --quiet --collect --slice=\"${SLICE_ENV}\" --unit=\"{COMMAND_SCOPE_PREFIX}$id\" --description=\"PPM chat command\" -- \"$shell\" -c \"$1\"\n"
    )
}

#[cfg(target_os = "linux")]
pub fn shim_script(systemd_run: &str) -> String {
    let systemd_run_q = shell_quote(systemd_run);
    format!(
        "#!/bin/sh\n\
# Written by PPM: a `systemd-run --user` started by an AI chat lands in that chat's slice, so PPM\n\
# stops it with everything else the chat left running. Naming a slice yourself keeps a unit out.\n\
if [ -n \"${SLICE_ENV}\" ]; then\n\
  user=; slice=\n\
  for a in \"$@\"; do\n\
    case \"$a\" in\n\
      --) break ;;\n\
      --user) user=1 ;;\n\
      --slice|--slice=*|--slice-inherit) slice=1 ;;\n\
    esac\n\
  done\n\
  if [ -n \"$user\" ] && [ -z \"$slice\" ]; then exec {systemd_run_q} --slice=\"${SLICE_ENV}\" \"$@\"; fi\n\
fi\n\
exec {systemd_run_q} \"$@\"\n"
    )
}

// ---------------------------------------------------------------------------
// Linux systemd/cgroupfs runtime
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::Server;
    use rusqlite::{Connection, OpenFlags};
    use std::{
        collections::HashSet,
        fs, io,
        os::unix::fs::PermissionsExt,
        path::Path,
        process::Stdio,
        sync::{
            atomic::{AtomicU64, Ordering},
            Arc, LazyLock, Mutex,
        },
        time::{Duration, SystemTime, UNIX_EPOCH},
    };
    use tokio::process::Command;

    const CGROUP_ROOT: &str = "/sys/fs/cgroup";
    const SWEEP_INTERVAL_MS: u64 = 60_000;
    const PROBE_TIMEOUT_MS: u64 = 5_000;
    /// `systemctl stop`'s exit status for a unit that is not loaded: one that has gone already.
    const NOT_LOADED: i32 = 5;

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    type IdleMinutesFn = Arc<dyn Fn() -> u64 + Send + Sync>;
    type OnStoppedFn = Arc<dyn Fn(&str, &str) + Send + Sync>;
    type OnWouldStopFn = Arc<dyn Fn(&str) + Send + Sync>;

    #[derive(Clone)]
    pub(super) struct Tracking {
        pub instance: String,
        pub shell: SessionShell,
        pub systemd_run: String,
        pub systemctl: String,
        pub failing: bool,
        pub instance_dir: PathBuf,
        pub own_cgroup: String,
        pub idle_minutes: IdleMinutesFn,
    }

    #[derive(Default)]
    pub(super) struct ServiceState {
        pub tracking: Option<Tracking>,
        pub clocks: HashMap<String, SessionClock>,
        pub reported: HashMap<String, HashSet<String>>,
        pub told_untracked: HashSet<String>,
        pub on_stopped: Option<OnStoppedFn>,
        pub on_would_stop: Option<OnWouldStopFn>,
    }

    static STATE: LazyLock<Mutex<ServiceState>> = LazyLock::new(|| Mutex::new(ServiceState::default()));

    fn now_epoch_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    /// Writes `content` atomically (`tmp + chmod 0755 + rename`) only when it differs from disk.
    fn write_if_changed(path: &Path, content: &str) -> io::Result<()> {
        if fs::read_to_string(path).ok().as_deref() == Some(content) {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
            return Ok(());
        }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp = PathBuf::from(format!("{}.{}.{seq}.tmp", path.display(), std::process::id()));
        fs::write(&temp, content)?;
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o755))?;
        fs::rename(&temp, path)?;
        Ok(())
    }

    pub(super) fn install_session_shell(dir: &Path, systemd_run: &str) -> io::Result<SessionShell> {
        let path_dir = dir.join("path");
        fs::create_dir_all(&path_dir)?;
        let prefix = dir.join("run");
        let untracked = dir.join("untracked");
        write_if_changed(&prefix, &prefix_script(systemd_run, &untracked.to_string_lossy()))?;
        write_if_changed(&path_dir.join("systemd-run"), &shim_script(systemd_run))?;
        Ok(SessionShell {
            prefix,
            path_dir,
            untracked,
        })
    }

    /// Locates an executable on `PATH`, skipping any PPM `chat-session-shell` directory so a PPM
    /// started from inside a tracked chat never resolves our own `systemd-run` shim.
    fn which_real(bin: &str) -> Option<String> {
        let path_env = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_env) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let dir_s = dir.to_string_lossy();
            if is_ours(&format!("{dir_s}/")) {
                continue;
            }
            let candidate = dir.join(bin);
            if let Ok(meta) = fs::metadata(&candidate) {
                if meta.is_file() && (meta.permissions().mode() & 0o111 != 0) {
                    return candidate.to_str().map(str::to_owned);
                }
            }
        }
        None
    }

    struct CmdResult {
        code: Option<i32>,
        out: String,
        err: String,
    }

    async fn run_cmd(program: &str, args: &[&str], timeout_ms: u64) -> CmdResult {
        let child = match Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                let msg = e.to_string();
                return CmdResult {
                    code: None,
                    out: msg.clone(),
                    err: msg,
                };
            }
        };
        match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output()).await
        {
            Ok(Ok(out)) => CmdResult {
                code: out.status.code(),
                out: String::from_utf8_lossy(&out.stdout).into_owned(),
                err: String::from_utf8_lossy(&out.stderr).into_owned(),
            },
            Ok(Err(e)) => {
                let msg = e.to_string();
                CmdResult {
                    code: None,
                    out: msg.clone(),
                    err: msg,
                }
            }
            Err(_) => CmdResult {
                code: None,
                out: String::new(),
                err: "timed out".to_owned(),
            },
        }
    }

    fn cgroup_of_path(path: &str) -> Option<String> {
        let text = fs::read_to_string(path).ok()?;
        text.lines()
            .find_map(|l| l.strip_prefix("0::"))
            .map(|s| s.trim_end_matches('\r').to_owned())
    }

    fn read_own_cgroup() -> Option<String> {
        cgroup_of_path("/proc/self/cgroup")
    }

    fn cgroup_of(pid: u32) -> Option<String> {
        cgroup_of_path(&format!("/proc/{pid}/cgroup"))
    }

    fn proc_stat(pid: u32) -> Option<(String, u32)> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let open = stat.find('(')?;
        let close = stat.rfind(')')?;
        if close <= open {
            return None;
        }
        let comm = stat[open + 1..close].to_owned();
        let rest = stat.get(close + 2..)?;
        let ppid = rest.split_whitespace().nth(1)?.parse::<u32>().ok()?;
        Some((comm, ppid))
    }

    /// True when some ancestor runs in PPM's own cgroup (a live CLI command or MCP server).
    fn descends_from_ppm(pid: u32, own_cgroup: &str) -> bool {
        let mut p = proc_stat(pid).map_or(0, |(_, ppid)| ppid);
        for _ in 0..64 {
            if p <= 1 {
                break;
            }
            if cgroup_of(p).as_deref() == Some(own_cgroup) {
                return true;
            }
            p = proc_stat(p).map_or(0, |(_, ppid)| ppid);
        }
        false
    }

    fn read_pids_file(path: &Path) -> Vec<u32> {
        fs::read_to_string(path)
            .ok()
            .map(|text| {
                text.lines()
                    .filter_map(|l| l.trim().parse::<u32>().ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn pids_under(dir: &Path) -> Vec<u32> {
        let mut pids = read_pids_file(&dir.join("cgroup.procs"));
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    pids.extend(pids_under(&entry.path()));
                }
            }
        }
        pids
    }

    fn populated(dir: &Path) -> bool {
        fs::read_to_string(dir.join("cgroup.events"))
            .ok()
            .is_some_and(|text| text.lines().any(|l| l.trim() == "populated 1"))
    }

    fn session_slices(t: &Tracking) -> HashMap<String, String> {
        let mut out = HashMap::new();
        let Ok(entries) = fs::read_dir(&t.instance_dir) else {
            return out;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if let Some(session_id) = session_id_of_slice(&t.instance, name) {
                if populated(&entry.path()) {
                    out.insert(session_id, name.to_owned());
                }
            }
        }
        out
    }

    fn is_unit_entry(name: &str) -> bool {
        if name.ends_with(".slice") {
            return false;
        }
        [".scope", ".service", ".socket", ".timer", ".path", ".mount"]
            .iter()
            .any(|ext| name.ends_with(ext))
    }

    fn snapshot_units(t: &Tracking, slice: &str) -> Vec<UnitSnapshot> {
        let slice_dir = t.instance_dir.join(slice);
        let Ok(entries) = fs::read_dir(&slice_dir) else {
            return Vec::new();
        };
        let mut units = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !is_unit_entry(name) {
                continue;
            }
            let pids = pids_under(&entry.path());
            if pids.is_empty() {
                continue;
            }
            let comms = pids
                .iter()
                .map(|&p| proc_stat(p).map_or_else(|| "?".to_owned(), |(c, _)| c))
                .collect();
            let attached = pids.iter().any(|&p| descends_from_ppm(p, &t.own_cgroup));
            units.push(UnitSnapshot {
                name: name.to_owned(),
                comms,
                attached,
            });
        }
        units
    }

    async fn stop_units_async(systemctl: String, names: Vec<String>) {
        if names.is_empty() {
            return;
        }
        let mut args: Vec<&str> = vec!["--user", "stop", "--no-block"];
        args.extend(names.iter().map(String::as_str));
        let res = run_cmd(&systemctl, &args, PROBE_TIMEOUT_MS).await;
        if res.code == Some(0) {
            return;
        }
        // `systemctl stop a b c` enqueues nothing when any unit is already gone (exit 5).
        for name in &names {
            let one = run_cmd(&systemctl, &["--user", "stop", "--no-block", name], PROBE_TIMEOUT_MS)
                .await;
            if one.code != Some(0) && one.code != Some(NOT_LOADED) {
                let err_snip: String = one.err.trim().chars().take(300).collect();
                log_warn!("chat-procs", "systemctl stop {name} failed ({:?}): {err_snip}",
                    one.code
                );
            }
        }
    }

    fn stop_units_sync_raw(systemctl: &str, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let run_one = |units: &[&str]| -> Option<i32> {
            std::process::Command::new(systemctl)
                .args(["--user", "stop", "--no-block"])
                .args(units)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .ok()
                .and_then(|s| s.code())
        };
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        if run_one(&refs) != Some(0) {
            for name in &refs {
                let _ = run_one(&[name]);
            }
        }
    }

    fn dispatch_stop_units(t: &Tracking, names: Vec<String>) {
        if names.is_empty() {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let systemctl = t.systemctl.clone();
            handle.spawn(async move {
                stop_units_async(systemctl, names).await;
            });
        } else {
            stop_units_sync_raw(&t.systemctl, &names);
        }
    }

    fn log_would_stop(
        state: &mut ServiceState,
        session_id: &str,
        what: &str,
        units: &[UnitSnapshot],
    ) {
        let named = state.reported.get(session_id);
        let fresh: Vec<UnitSnapshot> = units
            .iter()
            .filter(|u| !named.is_some_and(|set| set.contains(&u.name)))
            .cloned()
            .collect();
        let next_set: HashSet<String> = units.iter().map(|u| u.name.clone()).collect();
        state.reported.insert(session_id.to_owned(), next_set);
        if !fresh.is_empty() {
            let message = format!("session={session_id} would have stopped {what}, had a limit been set: {}", describe_units(&fresh, 400));
            log_info!("chat-procs", "{message}");
            let line = format!("[chat-procs] {message}");
            if let Some(cb) = &state.on_would_stop {
                cb(&line);
            }
        }
    }

    fn read_ai_settings(db_path: &Path) -> Option<Value> {
        let db = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        let _ = db.busy_timeout(Duration::from_secs(2));
        let raw = db
            .query_row::<String, _, _>("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
            .ok()?;
        serde_json::from_str::<Value>(&raw).ok()
    }

    pub(super) fn read_leftover_idle_minutes(db_path: &Path) -> u64 {
        read_ai_settings(db_path)
            .map_or(DEFAULT_LEFTOVER_IDLE_MINUTES, |ai| leftover_idle_minutes_from_ai(&ai))
    }

    pub(super) fn read_chat_memory_max_gb(db_path: &Path) -> u64 {
        read_ai_settings(db_path).map_or(memory::DEFAULT_CHAT_MEMORY_MAX_GB, |ai| {
            memory::chat_memory_max_gb_from_ai(&ai)
        })
    }

    /// The chat slices of this instance as they stand, largest first; empty when commands are not tracked.
    pub(super) fn chat_memory_usage(scrubber: &crate::vault::scrubber::TurnSecretScrubber) -> Vec<memory::SliceUsage> {
        let Some(t) = STATE.lock().ok().and_then(|s| s.tracking.clone()) else {
            return Vec::new();
        };
        memory::read_slices(&t.instance_dir, &t.instance, scrubber)
    }

    /// Reads every chat slice each `MONITOR_INTERVAL_MS`: keeps the cap set on all of them and reports a
    /// command the kernel killed at it (`memory.rs`).
    async fn memory_monitor(server: Server, db_path: PathBuf) {
        let interval_ms = std::env::var("PPM_CHAT_MEM_INTERVAL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(memory::MONITOR_INTERVAL_MS)
            .max(50);
        let mut prev: Option<HashMap<String, memory::SliceUsage>> = None;
        loop {
            if let Some(t) = STATE.lock().ok().and_then(|s| s.tracking.clone()) {
                let db = db_path.clone();
                let gb = tokio::task::spawn_blocking(move || read_chat_memory_max_gb(&db))
                    .await
                    .unwrap_or(memory::DEFAULT_CHAT_MEMORY_MAX_GB);
                let (slices, kills) =
                    memory::monitor_step(
                        &t.systemctl,
                        &t.instance_dir,
                        &t.instance,
                        gb,
                        prev.as_ref(),
                        &server.vault.scrubber,
                    )
                    .await;
                for kill in kills {
                    tokio::spawn(report_cap_kill(server.clone(), kill, gb));
                }
                prev = Some(slices.into_iter().map(|s| (s.slice.clone(), s)).collect());
            }
            tokio::time::sleep(Duration::from_millis(interval_ms)).await;
        }
    }

    /// A command killed at its chat's cap: a WARN line, a `memory` notification, and a note to the chat's AI
    /// when its turn is still running (an idle chat is not woken for it).
    pub(super) async fn report_cap_kill(server: Server, kill: memory::CapKill, gb: u64) {
        let info = crate::memory_guard::chat_info(&server, kill.session_id.clone()).await;
        let chat = memory::chat_label(
            &kill.session_id,
            info.as_ref().and_then(|i| i.title.as_deref()),
            info.as_ref().and_then(|i| i.project.as_deref()),
        );
        let text = memory::cap_kill_text(&kill, &chat, gb);
        log_warn!("chat-mem", "{}", text.log);
        let told = server.chats.tell_running_turn(&kill.session_id, &text.for_ai);
        if told {
            log_info!("chat-mem", "session={} told why its command stopped", kill.session_id);
        }
        let payload = crate::notifications::Payload {
            title: text.title,
            body: text.body,
            project: info.and_then(|i| i.project).unwrap_or_default(),
            session_id: kill.session_id.clone(),
            ..Default::default()
        };
        crate::notifications::broadcast(
            &server,
            "memory",
            payload,
            crate::notifications::Options {
                own_key: Some(format!("chat-mem-cap-{}", kill.session_id)),
                ..Default::default()
            },
        )
        .await;
    }

    pub(super) async fn init_with(
        home: &Path,
        db_path: &Path,
        idle_minutes: IdleMinutesFn,
    ) -> bool {
        if std::env::var_os("XDG_RUNTIME_DIR").is_none_or(|v| v.is_empty()) {
            return false;
        }
        let (Some(systemd_run), Some(systemctl)) =
            (which_real("systemd-run"), which_real("systemctl"))
        else {
            return false;
        };
        let probe = run_cmd(
            &systemd_run,
            &["--user", "--scope", "--quiet", "--collect", "--", "true"],
            PROBE_TIMEOUT_MS,
        )
        .await;
        if probe.code != Some(0) {
            let detail: String = if !probe.out.trim().is_empty() {
                probe.out.trim().chars().take(200).collect()
            } else if !probe.err.trim().is_empty() {
                probe.err.trim().chars().take(200).collect()
            } else {
                format!("{:?}", probe.code)
            };
            log_info!("chat-procs", "chat commands are not tracked: systemd-run --user --scope failed ({detail})"
            );
            return false;
        }
        let app_slice = run_cmd(
            &systemctl,
            &["--user", "show", "-p", "ControlGroup", "--value", "app.slice"],
            PROBE_TIMEOUT_MS,
        )
        .await
        .out
        .trim()
        .to_owned();
        let own_cgroup = read_own_cgroup();
        let app_slice_dir = PathBuf::from(format!("{CGROUP_ROOT}{app_slice}"));
        let Some(own_cgroup) = own_cgroup.filter(|_| !app_slice.is_empty() && app_slice_dir.exists())
        else {
            let shown = if app_slice.is_empty() {
                "none"
            } else {
                app_slice.as_str()
            };
            log_info!("chat-procs", "chat commands are not tracked: no cgroup for app.slice ({shown})"
            );
            return false;
        };
        let instance = instance_tag(&db_path.to_string_lossy());
        let shell_dir = home.join("bin").join(SESSION_SHELL_DIR);
        let shell = match install_session_shell(&shell_dir, &systemd_run) {
            Ok(s) => s,
            Err(e) => {
                log_warn!("chat-procs", "could not install session shell scripts: {e}");
                return false;
            }
        };
        let _ = fs::remove_file(&shell.untracked);
        let instance_dir = app_slice_dir
            .join("app-ppmchat.slice")
            .join(instance_slice_name(&instance));
        let limit = idle_minutes();
        let tracking = Tracking {
            instance: instance.clone(),
            shell,
            systemd_run,
            systemctl,
            failing: false,
            instance_dir,
            own_cgroup,
            idle_minutes,
        };
        if let Ok(mut state) = STATE.lock() {
            state.tracking = Some(tracking);
        }
        let mode_desc = if limit > 0 {
            format!("stopped after {limit} idle minutes")
        } else {
            format!(
                "never stopped, only logged after {LOG_ONLY_IDLE_MINUTES} idle minutes (no limit set)"
            )
        };
        log_info!("chat-procs", "chat commands run under {}; what a chat leaves running is {mode_desc}",
            instance_slice_name(&instance)
        );
        true
    }

    pub(super) async fn recheck_routing(override_systemd_run: Option<&str>) -> bool {
        let (systemd_run, untracked) = {
            let Ok(state) = STATE.lock() else {
                return false;
            };
            let Some(t) = &state.tracking else {
                return false;
            };
            (
                override_systemd_run
                    .map(str::to_owned)
                    .unwrap_or_else(|| t.systemd_run.clone()),
                t.shell.untracked.clone(),
            )
        };
        let probe = run_cmd(
            &systemd_run,
            &["--user", "--scope", "--quiet", "--collect", "--", "true"],
            PROBE_TIMEOUT_MS,
        )
        .await;
        let ok = probe.code == Some(0);
        // The file is shared with other PPM instances on the same home, so it follows every probe.
        if ok {
            if let Err(e) = fs::remove_file(&untracked) {
                if e.kind() != io::ErrorKind::NotFound {
                    log_warn!("chat-procs", "could not remove {}: {e}",
                        untracked.display()
                    );
                }
            }
        } else if let Err(e) = fs::write(&untracked, "") {
            log_warn!("chat-procs", "could not write {}: {e}", untracked.display());
        }
        if let Ok(mut state) = STATE.lock() {
            if let Some(t) = &mut state.tracking {
                if ok == t.failing {
                    if ok {
                        log_info!("chat-procs", "chat commands are tracked again: systemd-run --user --scope works"
                        );
                    } else {
                        let detail: String = if !probe.err.trim().is_empty() {
                            probe.err.trim().chars().take(200).collect()
                        } else {
                            format!("{:?}", probe.code)
                        };
                        log_warn!("chat-procs", "chat commands run untracked until systemd-run --user --scope works again: it failed ({detail})"
                        );
                    }
                }
                t.failing = !ok;
            }
        }
        ok
    }

    pub(super) fn chat_session_cli_env(
        session_id: Option<&str>,
        env: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let (tracking_opt, slice, systemctl) = {
            let Ok(state) = STATE.lock() else {
                return with_session_slice(env, None, None);
            };
            match &state.tracking {
                Some(t) if !t.failing => {
                    let slice = session_id.and_then(|id| session_slice_name(&t.instance, id));
                    (Some(t.shell.clone()), slice, Some(t.systemctl.clone()))
                }
                Some(t) => (Some(t.shell.clone()), None, None),
                None => (None, None, None),
            }
        };
        let out = with_session_slice(env, slice.as_deref(), tracking_opt.as_ref());
        if let (Some(systemctl), Some(slice)) = (&systemctl, out.get(SLICE_ENV)) {
            memory::ensure_cap(systemctl, slice);
        }
        if let (Some(shell), Some(_)) = (tracking_opt, slice) {
            if !out.contains_key(SLICE_ENV) {
                let why = if shell.prefix.to_string_lossy().contains(" -") {
                    format!(
                        "the path of PPM's directory contains \" -\", which the CLI cannot take in a shell prefix ({})",
                        shell.prefix.display()
                    )
                } else {
                    "CLAUDE_CODE_SHELL_PREFIX is set in PPM's environment, and a prefix of the user's own wins".to_owned()
                };
                if let Ok(mut state) = STATE.lock() {
                    if state.told_untracked.insert(why.clone()) {
                        log_info!("chat-procs", "chat commands are not tracked, so nothing they leave running is stopped: {why}"
                        );
                    }
                }
            }
        }
        out
    }

    pub(super) fn apply_cli_env(cmd: &mut Command, session_id: Option<&str>) {
        let mut base = HashMap::new();
        for key in [SLICE_ENV, "CLAUDE_CODE_SHELL_PREFIX", "PATH"] {
            if let Ok(val) = std::env::var(key) {
                base.insert(key.to_owned(), val);
            }
        }
        let next = chat_session_cli_env(session_id, &base);
        for key in [SLICE_ENV, "CLAUDE_CODE_SHELL_PREFIX"] {
            match next.get(key) {
                Some(v) => {
                    cmd.env(key, v);
                }
                None => {
                    cmd.env_remove(key);
                }
            }
        }
        if let Some(v) = next.get("PATH") {
            cmd.env("PATH", v);
        }
    }

    pub(super) fn sweep_leftovers_with(
        activity: &dyn Fn(&str) -> SessionActivity,
        why: SweepReason,
        now_ms: i64,
    ) {
        let t = {
            let Ok(state) = STATE.lock() else {
                return;
            };
            let Some(t) = state.tracking.clone() else {
                return;
            };
            t
        };
        let slices = session_slices(&t);
        if let Ok(mut state) = STATE.lock() {
            state.clocks.retain(|id, _| slices.contains_key(id));
            state.reported.retain(|id, _| slices.contains_key(id));
        }
        for (session_id, slice) in slices {
            let limit = (t.idle_minutes)();
            if why == SweepReason::Idle {
                let act = activity(&session_id);
                let past = if let Ok(mut state) = STATE.lock() {
                    let prev = state.clocks.get(&session_id).copied();
                    let next = advance_clock(prev, now_ms, act.busy, act.last_active_at);
                    state.clocks.insert(session_id.clone(), next);
                    let limit_min = if limit > 0 {
                        limit
                    } else {
                        LOG_ONLY_IDLE_MINUTES
                    };
                    idle_past_limit(next, now_ms, act.busy, (limit_min as i64) * 60_000)
                } else {
                    false
                };
                if !past {
                    continue;
                }
            }
            let stop = units_to_stop(&snapshot_units(&t, &slice), why);
            if stop.is_empty() {
                continue;
            }
            if why == SweepReason::Idle && limit == 0 {
                if let Ok(mut state) = STATE.lock() {
                    log_would_stop(
                        &mut state,
                        &session_id,
                        &format!(
                            "what it left running after {LOG_ONLY_IDLE_MINUTES} idle minutes"
                        ),
                        &stop,
                    );
                }
                continue;
            }
            let summary = match why {
                SweepReason::Idle => format!(
                    "stopped what it left running after {} idle minutes: {}",
                    (t.idle_minutes)(),
                    describe_units(&stop, 400)
                ),
                SweepReason::Startup => format!(
                    "stopped what its commands left running before PPM restarted: {}",
                    describe_units(&stop, 400)
                ),
            };
            log_info!("chat-procs", "session={session_id} {summary}");
            let on_stopped = STATE.lock().ok().and_then(|s| s.on_stopped.clone());
            if let Some(cb) = on_stopped {
                cb(&session_id, &summary);
            }
            dispatch_stop_units(&t, stop.into_iter().map(|u| u.name).collect());
        }
    }

    pub(super) fn stop_chat_session_processes(session_id: &str) {
        let t = {
            let Ok(mut state) = STATE.lock() else {
                return;
            };
            state.clocks.remove(session_id);
            let Some(t) = state.tracking.clone() else {
                return;
            };
            t
        };
        let Some(slice) = session_slice_name(&t.instance, session_id) else {
            return;
        };
        if !session_slices(&t).contains_key(session_id) {
            return;
        }
        let units = snapshot_units(&t, &slice);
        if (t.idle_minutes)() == 0 {
            if let Ok(mut state) = STATE.lock() {
                log_would_stop(
                    &mut state,
                    session_id,
                    "everything it was running, as it was deleted",
                    &units,
                );
            }
            return;
        }
        if !units.is_empty() {
            let summary = format!(
                "stopped everything it was running, as it was deleted: {}",
                describe_units(&units, 400)
            );
            log_info!("chat-procs", "session={session_id} {summary}");
            let on_stopped = STATE.lock().ok().and_then(|s| s.on_stopped.clone());
            if let Some(cb) = on_stopped {
                cb(session_id, &summary);
            }
        }
        dispatch_stop_units(&t, vec![slice]);
    }

    pub(super) fn stop_command_scopes_sync() {
        let t = {
            let Ok(state) = STATE.lock() else {
                return;
            };
            let Some(t) = state.tracking.clone() else {
                return;
            };
            t
        };
        let mut names = Vec::new();
        for slice in session_slices(&t).into_values() {
            if let Ok(entries) = fs::read_dir(t.instance_dir.join(&slice)) {
                for entry in entries.flatten() {
                    if let Some(name) = entry.file_name().to_str() {
                        if is_command_scope(name) {
                            names.push(name.to_owned());
                        }
                    }
                }
            }
        }
        stop_units_sync_raw(&t.systemctl, &names);
    }

    pub(super) fn start(server: Server, db_path: PathBuf) {
        let interval_ms = std::env::var("PPM_LEFTOVER_SWEEP_INTERVAL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(SWEEP_INTERVAL_MS)
            .max(50);
        tokio::spawn(async move {
            let home = (*server.home).clone();
            let db_for_limit = db_path.clone();
            let ok = init_with(
                &home,
                &db_path,
                Arc::new(move || read_leftover_idle_minutes(&db_for_limit)),
            )
            .await;
            if !ok {
                return;
            }
            tokio::spawn(memory_monitor(server.clone(), db_path.clone()));
            let activity = |sid: &str| server.chats.leftover_activity(sid);
            sweep_leftovers_with(&activity, SweepReason::Startup, now_epoch_ms());
            loop {
                tokio::time::sleep(Duration::from_millis(interval_ms)).await;
                if recheck_routing(None).await {
                    let activity = |sid: &str| server.chats.leftover_activity(sid);
                    sweep_leftovers_with(&activity, SweepReason::Idle, now_epoch_ms());
                }
            }
        });
    }

    #[cfg(test)]
    pub(super) fn set_test_callbacks(
        on_stopped: Option<OnStoppedFn>,
        on_would_stop: Option<OnWouldStopFn>,
    ) {
        if let Ok(mut state) = STATE.lock() {
            state.on_stopped = on_stopped;
            state.on_would_stop = on_would_stop;
        }
    }

    #[cfg(test)]
    pub(super) fn tracking_for_test() -> (String, PathBuf) {
        let state = STATE.lock().unwrap();
        let t = state.tracking.as_ref().expect("tracking");
        (t.systemctl.clone(), t.instance_dir.clone())
    }

    #[cfg(test)]
    pub(super) fn reset_for_test() {
        if let Ok(mut state) = STATE.lock() {
            state.tracking = None;
            state.clocks.clear();
            state.reported.clear();
            state.told_untracked.clear();
            state.on_stopped = None;
            state.on_would_stop = None;
        }
    }
}

// ---------------------------------------------------------------------------
// Cross-platform public hooks
// ---------------------------------------------------------------------------

pub(crate) fn start(server: crate::Server, db_path: PathBuf) {
    #[cfg(target_os = "linux")]
    linux::start(server, db_path);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (server, db_path);
    }
}

pub(crate) fn apply_cli_env(cmd: &mut tokio::process::Command, session_id: Option<&str>) {
    #[cfg(target_os = "linux")]
    linux::apply_cli_env(cmd, session_id);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (cmd, session_id);
    }
}

/// TS `chatSessionCliEnv(sessionId, env)` on a whole environment: the SDK host's `options.env`, which the host passes
/// to the CLI untouched (`claude-cli-process-group.ts` `query`).
pub(crate) fn cli_env_map(env: HashMap<String, String>, session_id: Option<&str>) -> HashMap<String, String> {
    #[cfg(target_os = "linux")]
    {
        linux::chat_session_cli_env(session_id, &env)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = session_id;
        env
    }
}

pub(crate) fn stop_chat_session_processes(session_id: &str) {
    #[cfg(target_os = "linux")]
    linux::stop_chat_session_processes(session_id);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = session_id;
    }
}

/// Every chat slice of this instance with what it holds, largest first (`memory.rs`). Empty off Linux or with
/// commands untracked. Reads cgroupfs and `/proc`: call it off the async threads. Commands come back
/// scrubbed of the vault values `scrubber` holds, since every caller writes them somewhere.
pub(crate) fn chat_memory_usage(scrubber: &crate::vault::scrubber::TurnSecretScrubber) -> Vec<memory::SliceUsage> {
    #[cfg(target_os = "linux")]
    {
        linux::chat_memory_usage(scrubber)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = scrubber;
        Vec::new()
    }
}

/// True for a cgroup path (`/proc/<pid>/cgroup`'s `0::` line) inside some chat's slice: the process is one of
/// a chat's commands or MCP servers, charged to that chat rather than to PPM.
pub(crate) fn is_chat_command_cgroup(cgroup: &str) -> bool {
    cgroup.contains("/app-ppmchat.slice/")
}

pub(crate) fn stop_command_scopes_sync() {
    #[cfg(target_os = "linux")]
    linux::stop_command_scopes_sync();
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SESSION: &str = "9788398e-17b7-4ad6-93c0-6356ed3f409e";

    fn sample_shell() -> SessionShell {
        SessionShell {
            prefix: PathBuf::from("/home/u/.ppm/bin/chat-session-shell/run"),
            path_dir: PathBuf::from("/home/u/.ppm/bin/chat-session-shell/path"),
            untracked: PathBuf::from("/home/u/.ppm/bin/chat-session-shell/untracked"),
        }
    }

    #[test]
    fn slice_names_and_instance_tags_match_ts() {
        let prod = instance_tag("/home/u/.ppm/ppm.db");
        assert_eq!(prod.len(), 8);
        assert!(prod.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(instance_tag("/home/u/.ppm/ppm.db"), prod);
        assert_ne!(instance_tag("/home/u/.ppm/ppm.dev.db"), prod);

        let slice = session_slice_name("abcd1234", SESSION).unwrap();
        assert_eq!(
            slice,
            "app-ppmchat-abcd1234-9788398e17b74ad693c06356ed3f409e.slice"
        );
        assert!(slice.starts_with(
            &instance_slice_name("abcd1234").replace(".slice", "-")
        ));
        assert_eq!(session_id_of_slice("abcd1234", &slice).as_deref(), Some(SESSION));
        assert_eq!(session_id_of_slice("ffff0000", &slice), None);
        assert_eq!(session_id_of_slice("abcd1234", "app-ppmchat-abcd1234.slice"), None);
        assert_eq!(session_id_of_slice("abcd1234", "app-ppmchat-abcd1234-xyz.slice"), None);
        assert_eq!(session_slice_name("abcd1234", "not-a-uuid"), None);
        assert_eq!(session_slice_name("abcd1234", &SESSION.to_uppercase()), None);
    }

    #[test]
    fn chat_session_id_from_args_handles_both_forms_and_skips_fork() {
        assert_eq!(
            chat_session_id_from_args(&["--session-id", SESSION]),
            Some(SESSION)
        );
        assert_eq!(
            chat_session_id_from_args(&["--resume", SESSION]),
            Some(SESSION)
        );
        let eq = format!("--resume={SESSION}");
        assert_eq!(chat_session_id_from_args(&[eq.as_str()]), Some(SESSION));
        assert_eq!(
            chat_session_id_from_args(&["--resume", SESSION, "--fork-session"]),
            None
        );
        assert_eq!(
            chat_session_id_from_args(&["--session-id", SESSION, "--fork-session"]),
            Some(SESSION)
        );
        assert_eq!(chat_session_id_from_args(&["--no-session-persistence"]), None);
    }

    #[test]
    fn with_session_slice_routes_strips_inherited_and_respects_user_prefix() {
        let mut base = HashMap::new();
        base.insert("PATH".into(), "/usr/bin:/bin".into());
        base.insert("HOME".into(), "/home/u".into());
        let shell = sample_shell();

        let env = with_session_slice(&base, Some("app-ppmchat-a-b.slice"), Some(&shell));
        assert_eq!(env.get(SLICE_ENV).map(String::as_str), Some("app-ppmchat-a-b.slice"));
        assert_eq!(
            env.get("CLAUDE_CODE_SHELL_PREFIX").map(String::as_str),
            Some("/home/u/.ppm/bin/chat-session-shell/run")
        );
        assert_eq!(
            env.get("PATH").map(String::as_str),
            Some("/home/u/.ppm/bin/chat-session-shell/path:/usr/bin:/bin")
        );

        // Inherited routing from an ancestor chat is always dropped first.
        let mut inherited = base.clone();
        inherited.insert(SLICE_ENV.into(), "app-ppmchat-parent-x.slice".into());
        inherited.insert(
            "CLAUDE_CODE_SHELL_PREFIX".into(),
            "/home/u/.ppm/bin/chat-session-shell/run".into(),
        );
        inherited.insert(
            "PATH".into(),
            "/home/u/.ppm/bin/chat-session-shell/path:/usr/bin:/bin".into(),
        );
        let untracked = with_session_slice(&inherited, None, None);
        assert!(!untracked.contains_key(SLICE_ENV));
        assert!(!untracked.contains_key("CLAUDE_CODE_SHELL_PREFIX"));
        assert_eq!(untracked.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));

        // User's own non-empty prefix wins and leaves the session untracked.
        let mut custom = base.clone();
        custom.insert("CLAUDE_CODE_SHELL_PREFIX".into(), "/usr/local/bin/audit".into());
        let kept = with_session_slice(&custom, Some("app-ppmchat-a-b.slice"), Some(&shell));
        assert_eq!(
            kept.get("CLAUDE_CODE_SHELL_PREFIX").map(String::as_str),
            Some("/usr/local/bin/audit")
        );
        assert!(!kept.contains_key(SLICE_ENV));
        assert_eq!(kept.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));

        // An exported empty CLAUDE_CODE_SHELL_PREFIX is treated as unset (matching TS truthiness).
        let mut empty_prefix = base.clone();
        empty_prefix.insert("CLAUDE_CODE_SHELL_PREFIX".into(), String::new());
        let routed_empty =
            with_session_slice(&empty_prefix, Some("app-ppmchat-a-b.slice"), Some(&shell));
        assert_eq!(
            routed_empty.get(SLICE_ENV).map(String::as_str),
            Some("app-ppmchat-a-b.slice")
        );
        assert_eq!(
            routed_empty.get("CLAUDE_CODE_SHELL_PREFIX").map(String::as_str),
            Some("/home/u/.ppm/bin/chat-session-shell/run")
        );
        assert_eq!(
            routed_empty.get("PATH").map(String::as_str),
            Some("/home/u/.ppm/bin/chat-session-shell/path:/usr/bin:/bin")
        );

        // Prefix path containing " -" is left untracked.
        let bad_shell = SessionShell {
            prefix: PathBuf::from("/home/u/my -dir/run"),
            path_dir: PathBuf::from("/home/u/my -dir/path"),
            untracked: PathBuf::from("/home/u/my -dir/untracked"),
        };
        let skipped = with_session_slice(&base, Some("app-ppmchat-a-b.slice"), Some(&bad_shell));
        assert!(!skipped.contains_key(SLICE_ENV));
        assert!(!skipped.contains_key("CLAUDE_CODE_SHELL_PREFIX"));

        // Never invents PATH when absent.
        let mut no_path = HashMap::new();
        no_path.insert("HOME".into(), "/home/u".into());
        let np = with_session_slice(&no_path, Some("app-ppmchat-a-b.slice"), Some(&shell));
        assert!(!np.contains_key("PATH"));
        assert!(!np.contains_key(SLICE_ENV));
    }

    #[test]
    fn leftover_decisions_clock_units_and_describe_match_ts() {
        const MIN: i64 = 60_000;
        let clock = advance_clock(None, 1_000 * MIN, false, Some(10 * MIN));
        assert_eq!(clock.first_seen_at, 1_000 * MIN);
        assert!(!idle_past_limit(clock, 1_029 * MIN, false, 30 * MIN));
        assert!(idle_past_limit(clock, 1_030 * MIN, false, 30 * MIN));

        let clock = advance_clock(Some(clock), 1_050 * MIN, true, None);
        assert!(!idle_past_limit(clock, 1_079 * MIN, false, 30 * MIN));
        let clock = advance_clock(Some(clock), 1_090 * MIN, false, Some(1_085 * MIN));
        assert_eq!(clock.last_active_at, 1_085 * MIN);
        assert!(!idle_past_limit(clock, 1_114 * MIN, false, 30 * MIN));
        assert!(idle_past_limit(clock, 1_115 * MIN, false, 30 * MIN));
        assert!(!idle_past_limit(clock, 2_000 * MIN, true, 30 * MIN));
        assert!(!idle_past_limit(clock, 2_000 * MIN, false, 0));

        let units = vec![
            UnitSnapshot {
                name: "ppmcmd-1.scope".into(),
                comms: vec!["sleep".into(), "sleep".into()],
                attached: false,
            },
            UnitSnapshot {
                name: "ppmcmd-2.scope".into(),
                comms: vec!["bun".into()],
                attached: true,
            },
            UnitSnapshot {
                name: "ppm-tablet-emulator.service".into(),
                comms: vec!["qemu-system-x86".into(), "netsimd".into()],
                attached: false,
            },
        ];
        assert_eq!(
            units_to_stop(&units, SweepReason::Idle)
                .iter()
                .map(|u| u.name.as_str())
                .collect::<Vec<_>>(),
            vec!["ppmcmd-1.scope", "ppm-tablet-emulator.service"]
        );
        assert_eq!(
            units_to_stop(&units, SweepReason::Startup)
                .iter()
                .map(|u| u.name.as_str())
                .collect::<Vec<_>>(),
            vec!["ppmcmd-1.scope"]
        );
        assert_eq!(
            describe_units(&units_to_stop(&units, SweepReason::Idle), 400),
            "command (sleep ×2), ppm-tablet-emulator.service (qemu-system-x86, netsimd)"
        );

        assert_eq!(leftover_idle_minutes_from_ai(&json!({})), 0);
        assert_eq!(
            leftover_idle_minutes_from_ai(&json!({"leftover_processes_idle_minutes": 45})),
            45
        );
        assert_eq!(
            leftover_idle_minutes_from_ai(&json!({"leftover_processes_idle_minutes": 2000})),
            0
        );
        assert_eq!(
            leftover_idle_minutes_from_ai(&json!({"leftover_processes_idle_minutes": -5})),
            0
        );
    }

    #[cfg(target_os = "linux")]
    mod linux_tests {
        use super::*;
        use std::{
            fs,
            os::unix::fs::{MetadataExt, PermissionsExt},
            process::Command as StdCommand,
            sync::{
                atomic::{AtomicU64, Ordering},
                Arc, Mutex,
            },
            time::{Duration, Instant},
        };

        /// Serialize real-systemd tests because they share the process-wide `STATE` singleton.
        static SYSTEMD_TEST_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
            std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

        #[test]
        fn shell_scripts_wrap_commands_and_shim_systemd_run_matching_ts() {
            let dir = tempfile::tempdir().unwrap();
            let fake = dir.path().join("fake-systemd-run");
            let log = dir.path().join("calls.log");
            let fake_body = "#!/bin/sh\n\
for a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$FAKE_LOG\"; done\n\
printf -- '---\\n' >> \"$FAKE_LOG\"\n\
while [ $# -gt 0 ]; do\n\
  if [ \"$1\" = \"--\" ]; then shift; exec \"$@\"; fi\n\
  shift\n\
done\n";
            fs::write(&fake, fake_body).unwrap();
            fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
            let shell_dir = dir.path().join("chat-session-shell");
            let shell = linux::install_session_shell(&shell_dir, fake.to_str().unwrap()).unwrap();
            let slice = "app-ppmchat-abcd1234-9788398e17b74ad693c06356ed3f409e.slice";

            let take_calls = || -> Vec<Vec<String>> {
                let text = fs::read_to_string(&log).unwrap_or_default();
                let _ = fs::remove_file(&log);
                text.split("---\n")
                    .filter(|s| !s.is_empty())
                    .map(|chunk| chunk.trim_end().lines().map(str::to_owned).collect())
                    .collect()
            };

            // 1. Prefix wraps command into ppmcmd-<uuid> scope under PPM_CHAT_SLICE.
            let out = StdCommand::new(&shell.prefix)
                .arg("echo from-the-command; exit 7")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("FAKE_LOG", &log)
                .env(SLICE_ENV, slice)
                .env("SHELL", "/bin/bash")
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(7));
            assert_eq!(String::from_utf8_lossy(&out.stdout), "from-the-command\n");
            let calls = take_calls();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0][0..5], ["--user", "--scope", "--quiet", "--collect", &format!("--slice={slice}")]);
            assert!(calls[0][5].starts_with("--unit=ppmcmd-"));
            assert_eq!(calls[0][6..], ["--description=PPM chat command", "--", "/bin/bash", "-c", "echo from-the-command; exit 7"]);

            // 2. While `untracked` exists, prefix executes command directly without calling systemd-run.
            fs::write(&shell.untracked, "").unwrap();
            let out2 = StdCommand::new(&shell.prefix)
                .arg("echo untracked; exit 5")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("FAKE_LOG", &log)
                .env(SLICE_ENV, slice)
                .env("SHELL", "/bin/bash")
                .output()
                .unwrap();
            let _ = fs::remove_file(&shell.untracked);
            assert_eq!(out2.status.code(), Some(5));
            assert_eq!(String::from_utf8_lossy(&out2.stdout), "untracked\n");
            assert!(take_calls().is_empty());

            // 3. Shim injects --slice for `systemd-run --user` unless caller named a slice before `--`.
            let shim = shell.path_dir.join("systemd-run");
            let _ = StdCommand::new(&shim)
                .args(["--user", "--", "sh", "-c", "true", "--slice=x"])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("FAKE_LOG", &log)
                .env(SLICE_ENV, slice)
                .status()
                .unwrap();
            let _ = StdCommand::new(&shim)
                .args(["--user", "--slice=app.slice", "--", "true"])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("FAKE_LOG", &log)
                .env(SLICE_ENV, slice)
                .status()
                .unwrap();
            let calls = take_calls();
            assert_eq!(
                calls,
                vec![
                    vec![format!("--slice={slice}"), "--user".into(), "--".into(), "sh".into(), "-c".into(), "true".into(), "--slice=x".into()],
                    vec!["--user".into(), "--slice=app.slice".into(), "--".into(), "true".into()],
                ]
            );

            // 4. Atomic rename on change and no rewrite when unchanged.
            fs::write(&shell.prefix, "#!/bin/sh\nexit 99\n").unwrap();
            let old_ino = fs::metadata(&shell.prefix).unwrap().ino();
            linux::install_session_shell(&shell_dir, fake.to_str().unwrap()).unwrap();
            assert_ne!(fs::metadata(&shell.prefix).unwrap().ino(), old_ino);
            let mtime = fs::metadata(&shell.prefix).unwrap().modified().unwrap();
            linux::install_session_shell(&shell_dir, fake.to_str().unwrap()).unwrap();
            assert_eq!(fs::metadata(&shell.prefix).unwrap().modified().unwrap(), mtime);
            assert_eq!(fs::metadata(&shell.prefix).unwrap().permissions().mode() & 0o777, 0o755);
        }

        fn user_scopes_available() -> bool {
            if std::env::var_os("XDG_RUNTIME_DIR").is_none_or(|v| v.is_empty()) {
                return false;
            }
            StdCommand::new("systemd-run")
                .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
                .status()
                .is_ok_and(|s| s.success())
        }

        fn pid_running(pid: u32) -> bool {
            let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
                return false;
            };
            let Some(close) = stat.rfind(')') else {
                return false;
            };
            stat.get(close + 2..close + 3) != Some("Z")
        }

        fn cgroup_str(pid: u32) -> String {
            fs::read_to_string(format!("/proc/{pid}/cgroup"))
                .ok()
                .and_then(|s| {
                    s.lines()
                        .find_map(|l| l.strip_prefix("0::"))
                        .map(str::to_owned)
                })
                .unwrap_or_default()
        }

        fn unit_active(unit: &str) -> bool {
            StdCommand::new("systemctl")
                .args(["--user", "is-active", "--quiet", unit])
                .status()
                .is_ok_and(|s| s.success())
        }

        async fn wait_until(mut cond: impl FnMut() -> bool, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if cond() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            cond()
        }

        /// ppm/107: a real command in a scratch chat slice capped at 1 GB reaches for more, the kernel kills it, and
        /// the monitor reads the kill, names the command and reports it. Scratch instance only, cleaned in Drop.
        #[tokio::test]
        async fn systemd_chat_memory_cap_kills_the_command_and_reports_it() {
            if !user_scopes_available()
                || !StdCommand::new("python3").args(["-c", "pass"]).status().is_ok_and(|s| s.success())
            {
                return;
            }
            let _guard = SYSTEMD_TEST_LOCK.lock().await;
            let home = tempfile::tempdir().unwrap();
            let db_path = home.path().join(format!("ppm-test-{}.db", uuid::Uuid::new_v4()));
            let instance = instance_tag(&db_path.to_string_lossy());
            let sid = uuid::Uuid::new_v4().to_string();
            let slice = session_slice_name(&instance, &sid).unwrap();

            struct Cleanup {
                inst_slice: String,
                slice: String,
            }
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    linux::reset_for_test();
                    memory::reset_for_test();
                    let _ = StdCommand::new("systemctl")
                        .args(["--user", "stop", &self.inst_slice])
                        .status();
                    // The runtime drop-ins `set-property --runtime` wrote for the scratch slice.
                    if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR") {
                        let _ = fs::remove_dir_all(
                            PathBuf::from(rt).join("systemd/user.control").join(format!("{}.d", self.slice)),
                        );
                    }
                }
            }
            let _cleanup = Cleanup { inst_slice: instance_slice_name(&instance), slice: slice.clone() };

            assert!(linux::init_with(home.path(), &db_path, Arc::new(|| 0)).await);
            let (systemctl, instance_dir) = linux::tracking_for_test();
            // A vault value the command carries: nothing PPM writes about the command may show it.
            let secret = "p107-Sekret-77aa3b0d";
            let scrubber = crate::vault::scrubber::TurnSecretScrubber::default();
            scrubber.hold(&sid, &[("P107 key".into(), secret.into())]);
            let step = |gb: u64, prev: Option<HashMap<String, memory::SliceUsage>>| {
                let (systemctl, instance_dir, instance) = (systemctl.clone(), instance_dir.clone(), instance.clone());
                let scrubber = scrubber.clone();
                async move {
                    let (slices, kills) =
                        memory::monitor_step(&systemctl, &instance_dir, &instance, gb, prev.as_ref(), &scrubber).await;
                    let map: HashMap<String, memory::SliceUsage> =
                        slices.into_iter().map(|s| (s.slice.clone(), s)).collect();
                    (map, kills)
                }
            };
            // The first reading sets the cap in force (1 GB) and only takes a baseline.
            let (mut prev, kills) = step(1, None).await;
            assert!(kills.is_empty());

            // Giving a CLI its slice sets the cap on it, before the slice even exists.
            let mut base: HashMap<String, String> = std::env::vars().collect();
            base.insert("CLAUDE_CODE_SHELL".into(), "/bin/bash".into());
            let env = linux::chat_session_cli_env(Some(&sid), &base);
            assert_eq!(env.get(SLICE_ENV), Some(&slice));
            let show = |prop: &str| {
                let out = StdCommand::new("systemctl")
                    .args(["--user", "show", "-p", prop, "--value", &slice])
                    .output()
                    .unwrap();
                String::from_utf8_lossy(&out.stdout).trim().to_owned()
            };
            assert!(
                wait_until(|| show("MemoryMax") == "1073741824" && show("MemorySwapMax") == "0", Duration::from_secs(10)).await,
                "MemoryMax={} MemorySwapMax={}",
                show("MemoryMax"),
                show("MemorySwapMax")
            );

            // A command run the way the CLI runs one: it holds 200 MB long enough to be read, then reaches for 1.5 GB.
            let child = StdCommand::new(env.get("CLAUDE_CODE_SHELL_PREFIX").unwrap())
                .arg(format!(
                    "python3 -c 'import time; a=bytearray(200<<20); time.sleep(3); b=b\"x\"*(1536<<20); print(\"survived\")  # {secret}'"
                ))
                .env_clear()
                .envs(&env)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let mut seen = false;
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline && !seen {
                let (now, kills) = step(1, Some(prev.clone())).await;
                assert!(kills.is_empty());
                seen = now
                    .get(&slice)
                    .and_then(|s| s.top_scope())
                    .and_then(|t| t.command.as_deref())
                    .is_some_and(|c| c.contains("bytearray(200<<20)"));
                prev = now;
                if !seen {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
            assert!(seen, "the monitor must read the running command: {prev:?}");
            let out = child.wait_with_output().unwrap();
            assert!(!String::from_utf8_lossy(&out.stdout).contains("survived"), "the cap must stop the command");

            let (after, kills) = step(1, Some(prev.clone())).await;
            assert_eq!(kills.len(), 1, "{after:?}");
            let kill = &kills[0];
            assert_eq!(kill.session_id, sid);
            assert!(kill.kills >= 1);
            let culprit = kill.culprit.as_ref().expect("the command that died");
            assert!(culprit.unit.starts_with("ppmcmd-"), "{culprit:?}");
            assert!(culprit.command.as_deref().unwrap().contains("bytearray(200<<20)"), "{culprit:?}");
            assert!(!culprit.command.as_deref().unwrap().contains(secret), "{culprit:?}");
            assert!(culprit.command.as_deref().unwrap().contains("[vault:P107 key]"), "{culprit:?}");
            // The next reading does not report it again.
            let (after2, again) = step(1, Some(after)).await;
            assert!(again.is_empty());

            // Reported: a `memory` notification naming the chat, the command and the cap.
            let srv = crate::test_server(home.path().join("srv"));
            crate::api::db(srv.clone(), |db| {
                db.execute(
                    "INSERT OR REPLACE INTO settings(key, value) VALUES ('notifications', '{\"delay_seconds\":0}')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
            linux::report_cap_kill(srv.clone(), kill.clone(), 1).await;
            let (kind, session, title, body): (String, String, String, String) = crate::api::db(srv.clone(), |db| {
                Ok(db.query_row(
                    "SELECT kind, session_id, title, body FROM notification_feed ORDER BY id DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?)
            })
            .await
            .unwrap();
            // The feed files a `memory` notification under "other" (`notifications::feed::kind_for_event`).
            assert_eq!((kind.as_str(), session.as_str()), ("other", sid.as_str()));
            assert_eq!(title, "Chat command stopped at its 1 GB memory cap");
            assert!(body.contains(&sid[..8]) && body.contains("bytearray(200<<20)"), "{body}");
            assert!(!body.contains(secret), "{body}");

            // A changed setting reaches the existing slice at the next reading, and 0 lifts the cap.
            let (after3, _) = step(2, Some(after2)).await;
            assert_eq!(show("MemoryMax"), "2147483648");
            step(0, Some(after3)).await;
            assert_eq!((show("MemoryMax").as_str(), show("MemorySwapMax").as_str()), ("infinity", "infinity"));
        }

        /// Full real-systemd chain test using strictly scratch units under a random disposable
        /// instance slice stopped by exact name in Drop (never touches `ppm.service`).
        #[tokio::test]
        async fn systemd_full_chain_claude_env_idle_sweep_log_only_and_delete() {
            if !user_scopes_available() {
                return;
            }
            let _guard = SYSTEMD_TEST_LOCK.lock().await;
            let home = tempfile::tempdir().unwrap();
            let db_path = home
                .path()
                .join(format!("ppm-test-{}.db", uuid::Uuid::new_v4()));
            let instance = instance_tag(&db_path.to_string_lossy());
            let inst_slice = instance_slice_name(&instance);

            struct CleanupGuard {
                inst_slice: String,
                children: Vec<std::process::Child>,
            }
            impl Drop for CleanupGuard {
                fn drop(&mut self) {
                    linux::reset_for_test();
                    for child in &mut self.children {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    let _ = StdCommand::new("systemctl")
                        .args(["--user", "stop", &self.inst_slice])
                        .status();
                }
            }
            let mut cleanup = CleanupGuard {
                inst_slice: inst_slice.clone(),
                children: Vec::new(),
            };

            let idle_limit = Arc::new(AtomicU64::new(30));
            let idle_reader = idle_limit.clone();
            assert!(
                linux::init_with(
                    home.path(),
                    &db_path,
                    Arc::new(move || idle_reader.load(Ordering::Relaxed)),
                )
                .await
            );

            let stopped_log: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
            let would_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            {
                let sl = stopped_log.clone();
                let wl = would_log.clone();
                linux::set_test_callbacks(
                    Some(Arc::new(move |sid, summary| {
                        sl.lock().unwrap().push((sid.to_owned(), summary.to_owned()));
                    })),
                    Some(Arc::new(move |line| {
                        wl.lock().unwrap().push(line.to_owned());
                    })),
                );
            }

            // 1. Verify Claude CLI spawn (`claude::Connection::spawn_with_options`) receives
            //    CLAUDE_CODE_SHELL_PREFIX, PPM_CHAT_SLICE, and the PATH shim.
            let sid_env = uuid::Uuid::new_v4().to_string();
            let env_probe_cli = home.path().join("fake-claude-env.sh");
            let env_dump = home.path().join("env.out");
            fs::write(
                &env_probe_cli,
                format!(
                    "#!/bin/sh\nprintf '%s\\n%s\\n%s\\n' \"$PPM_CHAT_SLICE\" \"$CLAUDE_CODE_SHELL_PREFIX\" \"$PATH\" > '{}'\nexit 0\n",
                    env_dump.display()
                ),
            )
            .unwrap();
            fs::set_permissions(&env_probe_cli, fs::Permissions::from_mode(0o755)).unwrap();
            let conn = crate::claude::Connection::spawn_with_options(
                &env_probe_cli,
                home.path(),
                &crate::accounts::CliLogin::default(),
                &["--session-id", &sid_env],
                false,
            )
            .unwrap();
            let _ = conn.finish().await;
            let dumped = fs::read_to_string(&env_dump).unwrap();
            let mut dump_lines = dumped.lines();
            assert_eq!(
                dump_lines.next(),
                session_slice_name(&instance, &sid_env).as_deref()
            );
            assert!(
                dump_lines
                    .next()
                    .unwrap_or("")
                    .ends_with("/bin/chat-session-shell/run")
            );
            assert!(
                dump_lines
                    .next()
                    .unwrap_or("")
                    .starts_with(&home.path().join("bin/chat-session-shell/path").to_string_lossy().to_string())
            );

            // Helper: run a shell snippet the way Claude CLI runs a Bash tool call.
            let run_as_cli = |sid: &str, cmd_line: &str| -> String {
                let mut base: HashMap<String, String> = std::env::vars().collect();
                base.insert("CLAUDE_CODE_SHELL".into(), "/bin/bash".into());
                let env = linux::chat_session_cli_env(Some(sid), &base);
                let prefix = env.get("CLAUDE_CODE_SHELL_PREFIX").unwrap().clone();
                let out = StdCommand::new(&prefix)
                    .arg(cmd_line)
                    .env_clear()
                    .envs(&env)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "prefix failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                String::from_utf8_lossy(&out.stdout).trim().to_owned()
            };

            // 2. Idle sweep stops detached leftover + agent systemd-run unit,
            //    while sparing an attached live child descending from our own cgroup (CLI/MCP).
            let sid_sweep = uuid::Uuid::new_v4().to_string();
            let slice_sweep = session_slice_name(&instance, &sid_sweep).unwrap();
            let leftover_pid: u32 = run_as_cli(
                &sid_sweep,
                "sleep 300 >/dev/null 2>&1 </dev/null & echo $!",
            )
            .parse()
            .unwrap();
            assert!(
                cgroup_str(leftover_pid).contains(&format!("/{slice_sweep}/ppmcmd-")),
                "leftover cgroup: {}",
                cgroup_str(leftover_pid)
            );

            let agent_unit = format!("ppm-test-agent-{}.service", &uuid::Uuid::new_v4().to_string()[..8]);
            run_as_cli(
                &sid_sweep,
                &format!("systemd-run --user --quiet --unit={agent_unit} -- sleep 300"),
            );
            assert!(wait_until(|| unit_active(&agent_unit), Duration::from_secs(5)).await);

            // Attached live command held by this process (simulates live command or stdio MCP server).
            let mut base: HashMap<String, String> = std::env::vars().collect();
            base.insert("CLAUDE_CODE_SHELL".into(), "/bin/bash".into());
            let env_live = linux::chat_session_cli_env(Some(&sid_sweep), &base);
            let live_child = StdCommand::new(env_live.get("CLAUDE_CODE_SHELL_PREFIX").unwrap())
                .arg("sleep 300")
                .env_clear()
                .envs(&env_live)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let live_pid = live_child.id();
            cleanup.children.push(live_child);
            assert!(
                wait_until(
                    || cgroup_str(live_pid).contains(&format!("/{slice_sweep}/")),
                    Duration::from_secs(5)
                )
                .await
            );

            let t0 = 1_700_000_000_000i64;
            let idle_act = |_: &str| SessionActivity {
                busy: false,
                last_active_at: None,
            };
            linux::sweep_leftovers_with(&idle_act, SweepReason::Idle, t0);
            linux::sweep_leftovers_with(&idle_act, SweepReason::Idle, t0 + 30 * 60_000);
            assert!(
                wait_until(
                    || !pid_running(leftover_pid) && !unit_active(&agent_unit),
                    Duration::from_secs(10)
                )
                .await,
                "idle sweep must stop detached leftover and agent unit"
            );
            assert!(
                pid_running(live_pid),
                "idle sweep must never stop an attached live command or MCP server"
            );

            // 3. Deleting a session via `Chats::delete_session` (even with no live WS handle)
            //    stops everything in its slice.
            let sid_del = uuid::Uuid::new_v4().to_string();
            let del_leftover: u32 = run_as_cli(
                &sid_del,
                "sleep 300 >/dev/null 2>&1 </dev/null & echo $!",
            )
            .parse()
            .unwrap();
            let del_unit = format!("ppm-test-del-{}.service", &uuid::Uuid::new_v4().to_string()[..8]);
            run_as_cli(
                &sid_del,
                &format!("systemd-run --user --quiet --unit={del_unit} -- sleep 300"),
            );
            assert!(wait_until(|| unit_active(&del_unit), Duration::from_secs(5)).await);
            let test_srv = crate::test_server(home.path());
            assert_eq!(
                test_srv.chats.leftover_activity(&sid_del),
                SessionActivity { busy: false, last_active_at: None }
            );
            test_srv.chats.delete_session("demo", &sid_del).await;
            assert!(
                wait_until(
                    || !pid_running(del_leftover) && !unit_active(&del_unit),
                    Duration::from_secs(10)
                )
                .await,
                "Chats::delete_session must stop the session's entire slice"
            );

            // 4. At ai.leftover_processes_idle_minutes = 0: logs once and stops nothing,
            //    and read_leftover_idle_minutes reads the DB setting accurately.
            let real_db = crate::storage::open_at(&db_path, None).unwrap();
            assert_eq!(linux::read_leftover_idle_minutes(&db_path), 0);
            real_db
                .execute(
                    "INSERT OR REPLACE INTO settings(key, value) VALUES ('ai', '{\"leftover_processes_idle_minutes\": 45}')",
                    [],
                )
                .unwrap();
            assert_eq!(linux::read_leftover_idle_minutes(&db_path), 45);
            drop(real_db);

            idle_limit.store(0, Ordering::Relaxed);
            let sid_zero = uuid::Uuid::new_v4().to_string();
            let zero_pid: u32 = run_as_cli(
                &sid_zero,
                "sleep 300 >/dev/null 2>&1 </dev/null & echo $!",
            )
            .parse()
            .unwrap();
            let zero_agent = format!("ppm-test-zero-{}.service", &uuid::Uuid::new_v4().to_string()[..8]);
            run_as_cli(
                &sid_zero,
                &format!("systemd-run --user --quiet --unit={zero_agent} -- sleep 300"),
            );
            assert!(wait_until(|| unit_active(&zero_agent), Duration::from_secs(5)).await);
            linux::sweep_leftovers_with(&idle_act, SweepReason::Idle, t0);
            linux::sweep_leftovers_with(&idle_act, SweepReason::Idle, t0 + 29 * 60_000);
            assert!(
                would_log
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|l| !l.contains(&format!("session={sid_zero} "))),
                "must not log before 30 idle minutes"
            );
            linux::sweep_leftovers_with(&idle_act, SweepReason::Idle, t0 + 30 * 60_000);
            linux::sweep_leftovers_with(&idle_act, SweepReason::Idle, t0 + 31 * 60_000);
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(
                pid_running(zero_pid) && unit_active(&zero_agent),
                "limit=0 must never stop leftover processes"
            );
            let zero_logs: Vec<String> = would_log
                .lock()
                .unwrap()
                .iter()
                .filter(|l| l.contains(&format!("session={sid_zero} ")))
                .cloned()
                .collect();
            assert_eq!(
                zero_logs.len(),
                1,
                "limit=0 must log each unit exactly once while it lasts: {zero_logs:?}"
            );
            assert!(zero_logs[0].contains("would have stopped what it left running after 30 idle minutes"));
            assert!(
                stopped_log
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(sid, _)| sid != &sid_zero)
            );

            // 5. Startup sweep stops detached ppmcmd-* scopes even at limit=0, while sparing agent units.
            linux::sweep_leftovers_with(&idle_act, SweepReason::Startup, t0 + 32 * 60_000);
            assert!(
                wait_until(|| !pid_running(zero_pid), Duration::from_secs(10)).await,
                "startup sweep must stop detached command scopes even when limit=0"
            );
            assert!(
                unit_active(&zero_agent),
                "startup sweep must spare agent-started systemd-run units"
            );

            // 6. stop_command_scopes_sync stops live+detached ppmcmd-* scopes while sparing agent units.
            linux::stop_command_scopes_sync();
            assert!(
                wait_until(|| !pid_running(live_pid), Duration::from_secs(10)).await,
                "shutdown sync stop must stop command scopes"
            );
            assert!(
                unit_active(&zero_agent),
                "shutdown sync stop must spare agent-started systemd-run units"
            );

            // 7. recheck_routing failure writes untracked + disables new CLI routing, then recovers.
            let untracked_file = home.path().join("bin/chat-session-shell/untracked");
            assert!(!linux::recheck_routing(Some("/bin/false")).await);
            assert!(untracked_file.exists());
            let mut probe_env = HashMap::new();
            probe_env.insert("PATH".into(), "/usr/bin:/bin".into());
            assert!(
                !linux::chat_session_cli_env(Some(&sid_env), &probe_env).contains_key(SLICE_ENV),
                "failing probe must disable routing for new CLIs"
            );
            assert!(linux::recheck_routing(None).await);
            assert!(!untracked_file.exists());
            assert!(
                linux::chat_session_cli_env(Some(&sid_env), &probe_env).contains_key(SLICE_ENV),
                "recovered probe must restore routing"
            );
        }
    }
}
