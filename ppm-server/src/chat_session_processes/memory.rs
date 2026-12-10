//! A memory cap on each chat's commands, and the per-chat cgroup reading the memory guard names
//! chats by (ppm/107; ppm-rs only, TS has neither).
//!
//! Every command of a chat runs in `app-ppmchat-<instance>-<session>.slice` (the parent module). The
//! cap `ai.chat_memory_max_gb` (16 by default, 0 = off) is set on each of those slices with
//! `systemctl --user set-property --runtime <slice> MemoryMax=<n>G MemorySwapMax=0`:
//! - `MemorySwapMax=0` as well, because `MemoryMax` alone only pushes the overflow into swap: one
//!   chat's jest held 39 GB of RAM and 29 GB of swap at once.
//! - No `MemoryHigh`. With no swap allowed, throttling at a high mark can only drop page cache, so a
//!   job that needs more than the cap crawls for minutes before the kernel kills it anyway. The kill
//!   at `MemoryMax` is the faster and clearer answer, and it is the one PPM reports.
//! - What the slice holds: the chat's Bash commands, the stdio MCP servers its Claude CLI starts (the
//!   CLI runs those through the same shell prefix, so each is a `ppmcmd-*.scope` too), and the
//!   `systemd-run --user` units the agent starts without `--slice`. The Claude CLI itself and the SDK
//!   host stay in PPM's own unit, so the cap never reaches them. A unit started with
//!   `systemd-run --user --slice=app.slice` (the ppm-rs 12G gate) is outside every chat slice and is
//!   not capped either. The kernel kills the largest process in the slice, which is the runaway
//!   command rather than an MCP server.
//! - The drop-ins live in `$XDG_RUNTIME_DIR/systemd/user.control/` and go with the next reboot.
//!
//! When the cap applies: as soon as a chat's CLI is given its slice (`ensure_cap`), and from the
//! monitor, which every `MONITOR_INTERVAL_MS` re-reads the setting, applies a changed value to every
//! chat slice of this instance, and applies it to any slice it has not set yet. So a change takes
//! effect within seconds, with no restart.
//!
//! A kill at the cap: the slice's own `memory.events.local` counts `oom` (its limit was hit) and its
//! `memory.events` counts `oom_kill` in the whole slice. The command that died is named from the
//! monitor's previous reading, because the scope is gone a few milliseconds after the kill.
//!
//! A command line is tool text, and PPM writes it to ppm.log, the pulse file, notices and the chat, so
//! it goes through the vault's turn scrubber as it is read (`command_text`), before any of them sees it.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::vault::scrubber::TurnSecretScrubber;
use serde_json::Value;
use std::collections::HashMap;

pub const DEFAULT_CHAT_MEMORY_MAX_GB: u64 = 16;
pub const MAX_CHAT_MEMORY_MAX_GB: u64 = 1024;
/// Reading every chat slice this often: a runaway command takes longer than this to reach a cap.
pub const MONITOR_INTERVAL_MS: u64 = 5_000;
/// Smaller scopes are summed but not described: naming their command costs `/proc` reads.
pub const DESCRIBE_MIN_MB: i64 = 64;
const COMMAND_CHARS: usize = 160;

/// A whole number of GB from 0 (off) to `MAX_CHAT_MEMORY_MAX_GB`.
pub fn valid_chat_memory_max_gb(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return (n <= MAX_CHAT_MEMORY_MAX_GB).then_some(n);
    }
    let n = v.as_f64()?;
    (n.is_finite() && n.fract() == 0.0 && (0.0..=MAX_CHAT_MEMORY_MAX_GB as f64).contains(&n))
        .then_some(n as u64)
}

pub fn chat_memory_max_gb_from_ai(ai: &Value) -> u64 {
    ai.get("chat_memory_max_gb")
        .and_then(valid_chat_memory_max_gb)
        .unwrap_or(DEFAULT_CHAT_MEMORY_MAX_GB)
}

/// The `set-property` arguments for a cap; 0 lifts it.
pub fn cap_properties(gb: u64) -> [String; 2] {
    if gb == 0 {
        ["MemoryMax=infinity".into(), "MemorySwapMax=infinity".into()]
    } else {
        [format!("MemoryMax={gb}G"), "MemorySwapMax=0".into()]
    }
}

/// One counter of a cgroup `memory.events` / `memory.events.local` file.
pub fn event_count(text: &str, key: &str) -> u64 {
    text.lines()
        .find_map(|line| {
            let mut it = line.split_whitespace();
            (it.next() == Some(key)).then(|| it.next()?.parse().ok())?
        })
        .unwrap_or(0)
}

/// Reads one shell word (`'…'`, `"…"`, backslashes) from the start of `s`.
fn shell_word(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    out.push(c);
                }
            }
            '"' => {
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => {
                            if let Some(n) = chars.next() {
                                out.push(n);
                            }
                        }
                        _ => out.push(c),
                    }
                }
            }
            '\\' => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            c if c.is_whitespace() => break,
            c => out.push(c),
        }
    }
    out
}

/// What the AI ran, from the argv of a scope's first process: the Claude CLI wraps a Bash call as
/// `<shell> -c "source <snapshot> && … && eval '<command>' < /dev/null && pwd -P >| <file>"`, so the
/// word after the last `eval ` is the command; any other `<shell> -c <line>` gives the line, and any
/// other program its argv.
pub fn command_of_argv(argv: &[String]) -> String {
    let prog = argv
        .first()
        .map(|p| p.rsplit('/').next().unwrap_or(p))
        .unwrap_or("");
    if matches!(prog, "sh" | "bash" | "zsh" | "dash") {
        if let Some(i) = argv.iter().position(|a| a == "-c") {
            if let Some(line) = argv.get(i + 1) {
                if let Some(at) = line.rfind("&& eval ") {
                    let word = shell_word(&line[at + "&& eval ".len()..]);
                    if !word.is_empty() {
                        return word;
                    }
                }
                return line.clone();
            }
        }
    }
    argv.join(" ")
}

/// One line, secrets masked, at most `max` characters.
/// `command_of_argv` as PPM may write it anywhere: every vault value the turn scrubber holds (for any
/// session) is replaced before the text is cut, redacted or shown.
pub fn command_text(argv: &[String], scrubber: &TurnSecretScrubber) -> String {
    scrubber.scrub(&command_of_argv(argv), None)
}

pub fn short_command(cmd: &str, max: usize) -> String {
    let flat = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = crate::basic::system_procs::redact_secrets(&flat);
    if flat.chars().count() <= max {
        flat
    } else {
        let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScopeUsage {
    pub unit: String,
    /// `memory.current` + `memory.swap.current`.
    pub mb: i64,
    pub oom_kills: u64,
    /// What the AI ran (`command_of_argv` of the scope's first process).
    pub command: Option<String>,
    /// The scope's largest process when it is not the first one: its name and MB.
    pub biggest: Option<(String, i64)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SliceUsage {
    pub session_id: String,
    pub slice: String,
    /// `memory.current` + `memory.swap.current` of the whole slice.
    pub mb: i64,
    pub populated: bool,
    /// Times the slice's own limit was hit (`oom` in `memory.events.local`).
    pub cap_hits: u64,
    /// Processes the OOM killer took anywhere in the slice (`oom_kill` in `memory.events`).
    pub oom_kills: u64,
    /// Largest first.
    pub scopes: Vec<ScopeUsage>,
}

impl SliceUsage {
    pub fn top_scope(&self) -> Option<&ScopeUsage> {
        self.scopes.first()
    }
}

/// `npx jest --coverage` (node 15800 MB), or the unit's name when nothing could be read.
pub fn describe_scope(s: &ScopeUsage) -> String {
    let what = match s.command.as_deref() {
        Some(c) => format!("`{}`", short_command(c, COMMAND_CHARS)),
        None => s.unit.clone(),
    };
    match &s.biggest {
        Some((name, mb)) => format!("{what} ({name} {mb} MB)"),
        None => what,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapKill {
    pub session_id: String,
    pub slice: String,
    pub kills: u64,
    /// The scope that died or lost a process, as last read; `None` when it lived less than a reading.
    pub culprit: Option<ScopeUsage>,
}

/// Kills at a chat's cap since the previous reading. `prev` is `None` on the first reading, which only
/// sets the baseline: counters left by an earlier PPM run are not news.
pub fn detect_cap_kills(prev: Option<&HashMap<String, SliceUsage>>, now: &[SliceUsage]) -> Vec<CapKill> {
    let Some(prev) = prev else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for s in now {
        let before = prev.get(&s.slice);
        // A slice that is new since the last reading, or was recreated (its counters went back), starts at 0.
        let (hits0, kills0) = match before {
            Some(p) if p.cap_hits <= s.cap_hits && p.oom_kills <= s.oom_kills => (p.cap_hits, p.oom_kills),
            _ => (0, 0),
        };
        if s.cap_hits <= hits0 || s.oom_kills <= kills0 {
            continue;
        }
        // A scope still there whose own `oom_kill` rose is certainly the one; failing that, the largest
        // scope that went away since the last reading. That is a guess: a big job that ended normally in
        // the same interval as a smaller command was killed would be named instead.
        let now_kills = |unit: &str| s.scopes.iter().find(|x| x.unit == unit).map(|x| x.oom_kills);
        let old_scopes = || before.into_iter().flat_map(|p| p.scopes.iter());
        let culprit = old_scopes()
            .filter(|old| now_kills(&old.unit).is_some_and(|k| k > old.oom_kills))
            .max_by_key(|old| old.mb)
            .or_else(|| old_scopes().filter(|old| now_kills(&old.unit).is_none()).max_by_key(|old| old.mb))
            .cloned()
            .or_else(|| s.scopes.iter().filter(|x| x.oom_kills > 0).max_by_key(|x| x.mb).cloned());
        out.push(CapKill {
            session_id: s.session_id.clone(),
            slice: s.slice.clone(),
            kills: s.oom_kills - kills0,
            culprit,
        });
    }
    out
}

/// How a chat is named in the messages: `"Release build" (ppm, bf0f588d)`, or `bf0f588d (ppm)`.
pub fn chat_label(session_id: &str, title: Option<&str>, project: Option<&str>) -> String {
    let short: String = session_id.chars().take(8).collect();
    let project = project.filter(|p| !p.is_empty());
    match title.filter(|t| !t.is_empty()) {
        Some(t) => match project {
            Some(p) => format!("\"{t}\" ({p}, {short})"),
            None => format!("\"{t}\" ({short})"),
        },
        None => match project {
            Some(p) => format!("{short} ({p})"),
            None => short,
        },
    }
}

pub struct CapKillText {
    pub title: String,
    pub body: String,
    pub log: String,
    /// Read by the chat's AI, when its turn is still running.
    pub for_ai: String,
}

pub fn cap_kill_text(k: &CapKill, chat: &str, gb: u64) -> CapKillText {
    let what = k
        .culprit
        .as_ref()
        .map(describe_scope)
        .unwrap_or_else(|| "a command".into());
    let ran = k
        .culprit
        .as_ref()
        .and_then(|c| c.command.as_deref())
        .map(|c| format!("`{}`", short_command(c, COMMAND_CHARS)))
        .unwrap_or_else(|| "a command".into());
    let processes = if k.kills == 1 { "1 process".to_owned() } else { format!("{} processes", k.kills) };
    let unit = k.culprit.as_ref().map(|c| format!(" [{}]", c.unit)).unwrap_or_default();
    CapKillText {
        title: format!("Chat command stopped at its {gb} GB memory cap"),
        body: format!(
            "Chat {chat}: {what} reached the chat's {gb} GB memory cap and the kernel killed it. \
             The cap is in Settings → AI Provider (ai.chat_memory_max_gb, 0 = off)."
        ),
        log: format!(
            "session={} chat {chat}: {what}{unit} reached the chat memory cap of {gb} GB, the kernel killed {processes}",
            k.session_id
        ),
        for_ai: format!(
            "PPM: your command {ran} was killed by the kernel: this chat's commands reached their {gb} GB memory \
             cap (ai.chat_memory_max_gb). Running it again unchanged will hit the cap again; run less at once \
             (fewer workers, a subset of the tests) or ask the user to raise the cap."
        ),
    }
}

// ---------------------------------------------------------------------------
// Linux runtime
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
pub(crate) use runtime::*;

#[cfg(target_os = "linux")]
mod runtime {
    use super::*;
    use crate::chat_session_processes::session_id_of_slice;
    use std::{
        fs,
        path::Path,
        process::Stdio,
        sync::{
            atomic::{AtomicU64, Ordering},
            LazyLock, Mutex,
        },
        time::Duration,
    };

    /// The cap in force, as last read; `u64::MAX` until the monitor's first reading.
    static CAP_GB: AtomicU64 = AtomicU64::new(u64::MAX);
    /// Slice → the cap last set on it.
    static APPLIED: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    /// Slices a failure was already logged for: the monitor retries every reading, the log says it once.
    static WARNED: LazyLock<Mutex<std::collections::HashSet<String>>> =
        LazyLock::new(|| Mutex::new(std::collections::HashSet::new()));

    fn warn_once(slice: &str, why: &str) {
        if WARNED.lock().is_ok_and(|mut w| w.insert(slice.to_owned())) {
            log_warn!("chat-mem", "could not set the memory cap on {slice}: {why} (retried quietly)");
        }
    }

    fn mb_of(dir: &Path, file: &str) -> i64 {
        fs::read_to_string(dir.join(file))
            .ok()
            .and_then(|t| t.trim().parse::<i64>().ok())
            .map_or(0, |b| b / (1024 * 1024))
    }

    fn read_events(dir: &Path, file: &str) -> String {
        fs::read_to_string(dir.join(file)).unwrap_or_default()
    }

    fn pids_under(dir: &Path) -> Vec<u32> {
        let mut pids: Vec<u32> = fs::read_to_string(dir.join("cgroup.procs"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect();
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    pids.extend(pids_under(&e.path()));
                }
            }
        }
        pids
    }

    /// (start time, name, anonymous + swapped MB) of a process.
    fn proc_facts(pid: u32) -> Option<(u64, String, i64)> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let open = stat.find('(')?;
        let close = stat.rfind(')')?;
        let name = stat.get(open + 1..close)?.to_owned();
        let start = stat.get(close + 2..)?.split_whitespace().nth(19)?.parse().ok()?;
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let kb = |key: &str| -> i64 {
            status
                .lines()
                .find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse().ok())
                .unwrap_or(0)
        };
        Some((start, name, (kb("RssAnon:") + kb("VmSwap:")) / 1024))
    }

    fn argv_of(pid: u32) -> Vec<String> {
        fs::read(format!("/proc/{pid}/cmdline"))
            .unwrap_or_default()
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect()
    }

    fn describe_unit(dir: &Path, unit: &str, mb: i64, scrubber: &TurnSecretScrubber) -> ScopeUsage {
        let mut usage = ScopeUsage {
            unit: unit.to_owned(),
            mb,
            oom_kills: event_count(&read_events(dir, "memory.events"), "oom_kill"),
            ..Default::default()
        };
        if mb < DESCRIBE_MIN_MB {
            return usage;
        }
        let procs: Vec<(u32, (u64, String, i64))> = pids_under(dir)
            .into_iter()
            .filter_map(|p| Some((p, proc_facts(p)?)))
            .collect();
        let Some(first) = procs.iter().min_by_key(|(_, f)| f.0) else {
            return usage;
        };
        let argv = argv_of(first.0);
        if !argv.is_empty() {
            usage.command = Some(command_text(&argv, scrubber));
        }
        if let Some(big) = procs.iter().max_by_key(|(_, f)| f.2) {
            if big.0 != first.0 {
                usage.biggest = Some((big.1 .1.clone(), big.1 .2));
            }
        }
        usage
    }

    fn is_unit_dir(name: &str) -> bool {
        !name.ends_with(".slice")
            && [".scope", ".service", ".socket", ".timer", ".path", ".mount"]
                .iter()
                .any(|ext| name.ends_with(ext))
    }

    /// Every chat slice of `instance` under `instance_dir`, emptied ones included (their counters are
    /// still there), largest first. Commands come back scrubbed of vault values (`command_text`).
    pub(crate) fn read_slices(instance_dir: &Path, instance: &str, scrubber: &TurnSecretScrubber) -> Vec<SliceUsage> {
        let mut out = Vec::new();
        let Ok(entries) = fs::read_dir(instance_dir) else {
            return out;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(session_id) = session_id_of_slice(instance, &name) else {
                continue;
            };
            let dir = e.path();
            let populated = read_events(&dir, "cgroup.events")
                .lines()
                .any(|l| l.trim() == "populated 1");
            let mut scopes = Vec::new();
            if populated {
                if let Ok(units) = fs::read_dir(&dir) {
                    for u in units.flatten() {
                        let unit = u.file_name().to_string_lossy().into_owned();
                        if !is_unit_dir(&unit) {
                            continue;
                        }
                        let udir = u.path();
                        let mb = mb_of(&udir, "memory.current") + mb_of(&udir, "memory.swap.current");
                        scopes.push(describe_unit(&udir, &unit, mb, scrubber));
                    }
                }
            }
            scopes.sort_by(|a, b| b.mb.cmp(&a.mb).then_with(|| a.unit.cmp(&b.unit)));
            out.push(SliceUsage {
                session_id,
                mb: mb_of(&dir, "memory.current") + mb_of(&dir, "memory.swap.current"),
                populated,
                cap_hits: event_count(&read_events(&dir, "memory.events.local"), "oom"),
                oom_kills: event_count(&read_events(&dir, "memory.events"), "oom_kill"),
                slice: name,
                scopes,
            });
        }
        out.sort_by(|a, b| b.mb.cmp(&a.mb).then_with(|| a.slice.cmp(&b.slice)));
        out
    }

    pub(crate) fn current_cap_gb() -> Option<u64> {
        let v = CAP_GB.load(Ordering::Relaxed);
        (v != u64::MAX).then_some(v)
    }

    async fn set_property(systemctl: &str, slice: &str, gb: u64) -> bool {
        let props = cap_properties(gb);
        let run = tokio::process::Command::new(systemctl)
            .args(["--user", "set-property", "--runtime", slice, &props[0], &props[1]])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output();
        match tokio::time::timeout(Duration::from_secs(10), run).await {
            Ok(Ok(out)) if out.status.success() => {
                if let Ok(mut w) = WARNED.lock() {
                    w.remove(slice);
                }
                true
            }
            Ok(Ok(out)) => {
                let err: String = String::from_utf8_lossy(&out.stderr).trim().chars().take(200).collect();
                warn_once(slice, &err);
                false
            }
            Ok(Err(e)) => {
                warn_once(slice, &e.to_string());
                false
            }
            Err(_) => {
                warn_once(slice, "systemctl timed out");
                false
            }
        }
    }

    /// Sets the cap in force on `slices` that do not carry it yet. Returns how many were set.
    pub(crate) async fn apply_cap(systemctl: &str, slices: &[String], gb: u64) -> usize {
        let mut set = 0;
        for slice in slices {
            let current = APPLIED.lock().ok().and_then(|m| m.get(slice).copied());
            if current == Some(gb) {
                continue;
            }
            if set_property(systemctl, slice, gb).await {
                if let Ok(mut m) = APPLIED.lock() {
                    m.insert(slice.clone(), gb);
                }
                set += 1;
            }
        }
        set
    }

    /// Called as a chat's CLI is given `slice`: sets the cap before the CLI's first command, unless the
    /// monitor has not read the setting yet (it then sets it on its first reading).
    pub(crate) fn ensure_cap(systemctl: &str, slice: &str) {
        let Some(gb) = current_cap_gb() else {
            return;
        };
        if APPLIED.lock().ok().and_then(|m| m.get(slice).copied()) == Some(gb) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let systemctl = systemctl.to_owned();
        let slice = slice.to_owned();
        handle.spawn(async move {
            apply_cap(&systemctl, &[slice], gb).await;
        });
    }

    /// One monitor step: reads the cap, applies it where it is missing, and returns the kills at it.
    pub(crate) async fn monitor_step(
        systemctl: &str,
        instance_dir: &Path,
        instance: &str,
        gb: u64,
        prev: Option<&HashMap<String, SliceUsage>>,
        scrubber: &TurnSecretScrubber,
    ) -> (Vec<SliceUsage>, Vec<CapKill>) {
        let changed = CAP_GB.swap(gb, Ordering::Relaxed) != gb;
        let dir = instance_dir.to_path_buf();
        let inst = instance.to_owned();
        let scrubber = scrubber.clone();
        let slices = tokio::task::spawn_blocking(move || read_slices(&dir, &inst, &scrubber))
            .await
            .unwrap_or_default();
        let names: Vec<String> = slices.iter().map(|s| s.slice.clone()).collect();
        let set = apply_cap(systemctl, &names, gb).await;
        if changed && set > 0 {
            let what = if gb == 0 { "lifted".to_owned() } else { format!("{gb} GB") };
            log_info!("chat-mem", "chat memory cap {what}: set on {set} chat slice(s) of this instance");
        }
        let kills = detect_cap_kills(prev, &slices);
        (slices, kills)
    }

    #[cfg(test)]
    pub(crate) fn reset_for_test() {
        CAP_GB.store(u64::MAX, Ordering::Relaxed);
        if let Ok(mut m) = APPLIED.lock() {
            m.clear();
        }
        if let Ok(mut w) = WARNED.lock() {
            w.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn setting_defaults_validation_and_properties() {
        assert_eq!(chat_memory_max_gb_from_ai(&json!({})), 16);
        assert_eq!(chat_memory_max_gb_from_ai(&json!({"chat_memory_max_gb": 0})), 0);
        assert_eq!(chat_memory_max_gb_from_ai(&json!({"chat_memory_max_gb": 24.0})), 24);
        assert_eq!(chat_memory_max_gb_from_ai(&json!({"chat_memory_max_gb": 2.5})), 16);
        assert_eq!(chat_memory_max_gb_from_ai(&json!({"chat_memory_max_gb": 1025})), 16);
        assert_eq!(chat_memory_max_gb_from_ai(&json!({"chat_memory_max_gb": "8"})), 16);
        assert_eq!(chat_memory_max_gb_from_ai(&json!({"chat_memory_max_gb": -1})), 16);
        assert_eq!(cap_properties(16), ["MemoryMax=16G".to_owned(), "MemorySwapMax=0".to_owned()]);
        assert_eq!(cap_properties(0), ["MemoryMax=infinity".to_owned(), "MemorySwapMax=infinity".to_owned()]);
    }

    #[test]
    fn event_counts_read_one_key() {
        let text = "low 0\nhigh 0\nmax 37\noom 1\noom_kill 3\noom_group_kill 0\n";
        assert_eq!(event_count(text, "oom"), 1);
        assert_eq!(event_count(text, "oom_kill"), 3);
        assert_eq!(event_count(text, "missing"), 0);
    }

    #[test]
    fn command_of_argv_unwraps_the_claude_bash_wrapper() {
        let line = "source /home/u/.claude/shell-snapshots/snapshot-zsh-1.sh 2>/dev/null || true && { \\builtin unalias -- 'which'; } >/dev/null 2>&1 || true && eval 'npx jest --coverage 2>&1 | tail -n 40' \\< /dev/null && pwd -P >| /tmp/claude-1a2b-cwd";
        assert_eq!(command_of_argv(&argv(&["/usr/bin/zsh", "-c", line])), "npx jest --coverage 2>&1 | tail -n 40");
        let quoted = "true && eval 'grep '\"'\"'^0::'\"'\"' /proc/1/cgroup' < /dev/null && pwd -P >| /tmp/x";
        assert_eq!(command_of_argv(&argv(&["/bin/bash", "-c", quoted])), "grep '^0::' /proc/1/cgroup");
        assert_eq!(command_of_argv(&argv(&["sh", "-c", "sleep 3"])), "sleep 3");
        assert_eq!(command_of_argv(&argv(&["node", "jest.js", "-i"])), "node jest.js -i");
        assert_eq!(short_command("a\n  b\tc", 10), "a b c");
        assert_eq!(short_command("abcdefghijk", 5), "abcd…");
    }

    fn scope(unit: &str, mb: i64, oom_kills: u64, cmd: &str) -> ScopeUsage {
        ScopeUsage { unit: unit.into(), mb, oom_kills, command: Some(cmd.into()), biggest: None }
    }

    fn slice(name: &str, cap_hits: u64, oom_kills: u64, scopes: Vec<ScopeUsage>) -> SliceUsage {
        SliceUsage {
            session_id: "bf0f588d-c19e-42df-b2ff-de96dad6083c".into(),
            slice: name.into(),
            mb: scopes.iter().map(|s| s.mb).sum(),
            populated: !scopes.is_empty(),
            cap_hits,
            oom_kills,
            scopes,
        }
    }

    #[test]
    fn a_kill_at_the_cap_names_the_scope_that_died() {
        let before = slice(
            "s1",
            0,
            0,
            vec![scope("ppmcmd-b7ee.scope", 15_800, 0, "npx jest"), scope("ppmcmd-mcp.scope", 300, 0, "npm exec @playwright/mcp")],
        );
        let prev = HashMap::from([("s1".to_owned(), before.clone())]);
        // First reading: a baseline, counters left by an earlier run are not news.
        assert!(detect_cap_kills(None, &[slice("s1", 4, 4, vec![])]).is_empty());
        // Nothing happened.
        assert!(detect_cap_kills(Some(&prev), std::slice::from_ref(&before)).is_empty());
        // The jest scope is gone, the slice hit its own limit and lost a process.
        let after = slice("s1", 1, 1, vec![scope("ppmcmd-mcp.scope", 300, 0, "npm exec @playwright/mcp")]);
        let kills = detect_cap_kills(Some(&prev), &[after]);
        assert_eq!(kills.len(), 1);
        assert_eq!(kills[0].kills, 1);
        assert_eq!(kills[0].culprit.as_ref().unwrap().unit, "ppmcmd-b7ee.scope");
        // A kill with no hit of the slice's own limit (the machine ran out, or a unit's own limit) is not the cap.
        assert!(detect_cap_kills(Some(&prev), &[slice("s1", 0, 1, vec![])]).is_empty());
        // A slice created and killed between two readings: reported, its command unknown.
        let kills = detect_cap_kills(Some(&prev), &[before.clone(), slice("s2", 1, 2, vec![])]);
        assert_eq!(kills.len(), 1);
        assert_eq!((kills[0].slice.as_str(), kills[0].kills, kills[0].culprit.is_none()), ("s2", 2, true));
        // A scope still alive whose own counter rose is the culprit when nothing vanished.
        let alive = slice("s1", 1, 1, vec![scope("ppmcmd-b7ee.scope", 9_000, 1, "npx jest"), scope("ppmcmd-mcp.scope", 300, 0, "x")]);
        assert_eq!(detect_cap_kills(Some(&prev), &[alive])[0].culprit.as_ref().unwrap().mb, 15_800);
    }

    #[test]
    fn a_scope_whose_own_kill_count_rose_beats_a_bigger_one_that_ended() {
        let before = slice(
            "s1",
            0,
            0,
            vec![scope("ppmcmd-build.scope", 12_000, 0, "cargo build"), scope("ppmcmd-jest.scope", 3_000, 0, "npx jest")],
        );
        let prev = HashMap::from([("s1".to_owned(), before)]);
        // The build ended normally in the same interval as jest lost a process to the cap.
        let after = slice("s1", 1, 1, vec![scope("ppmcmd-jest.scope", 800, 1, "npx jest")]);
        let kills = detect_cap_kills(Some(&prev), &[after]);
        assert_eq!(kills[0].culprit.as_ref().unwrap().unit, "ppmcmd-jest.scope");
    }

    #[test]
    fn a_command_is_scrubbed_of_vault_values_before_anything_names_it() {
        let secret = "p107-Sekret-4c9e1b77";
        let scrubber = TurnSecretScrubber::default();
        scrubber.hold("another-session", &[("Deploy key".into(), secret.into())]);
        let line = format!("node push.js -H \"X-Key: {secret}\"");
        let cmd = command_text(&argv(&["/bin/zsh", "-c", &format!("source /s && eval '{line}' < /dev/null")]), &scrubber);
        assert!(!cmd.contains(secret) && cmd.contains("[vault:Deploy key]"), "{cmd}");
        let mut culprit = scope("ppmcmd-b7ee.scope", 15_800, 0, &cmd);
        culprit.biggest = Some(("node".into(), 15_200));
        let kill = CapKill {
            session_id: "bf0f588d-c19e-42df-b2ff-de96dad6083c".into(),
            slice: "s1".into(),
            kills: 1,
            culprit: Some(culprit.clone()),
        };
        let text = cap_kill_text(&kill, "\"Push\" (ppm, bf0f588d)", 16);
        for written in [describe_scope(&culprit), text.log, text.body, text.for_ai] {
            assert!(!written.contains(secret), "{written}");
            assert!(written.contains("[vault:Deploy key]"), "{written}");
        }
        // With nothing held the command is unchanged.
        let plain = command_text(&argv(&["node", "x.js"]), &TurnSecretScrubber::default());
        assert_eq!(plain, "node x.js");
    }

    #[test]
    fn cap_kill_text_names_chat_command_and_cap() {
        let mut culprit = scope("ppmcmd-b7ee.scope", 15_800, 0, "npx jest --coverage");
        culprit.biggest = Some(("node".into(), 15_200));
        let k = CapKill { session_id: "bf0f588d-c19e-42df-b2ff-de96dad6083c".into(), slice: "s".into(), kills: 1, culprit: Some(culprit) };
        let chat = chat_label(&k.session_id, Some("Fix the API"), Some("nxsys"));
        assert_eq!(chat, "\"Fix the API\" (nxsys, bf0f588d)");
        let t = cap_kill_text(&k, &chat, 16);
        assert_eq!(t.title, "Chat command stopped at its 16 GB memory cap");
        assert_eq!(
            t.body,
            "Chat \"Fix the API\" (nxsys, bf0f588d): `npx jest --coverage` (node 15200 MB) reached the chat's 16 GB memory cap and the kernel killed it. The cap is in Settings → AI Provider (ai.chat_memory_max_gb, 0 = off)."
        );
        assert_eq!(
            t.log,
            "session=bf0f588d-c19e-42df-b2ff-de96dad6083c chat \"Fix the API\" (nxsys, bf0f588d): `npx jest --coverage` (node 15200 MB) [ppmcmd-b7ee.scope] reached the chat memory cap of 16 GB, the kernel killed 1 process"
        );
        assert!(t.for_ai.starts_with("PPM: your command `npx jest --coverage` was killed by the kernel"));
        assert_eq!(chat_label("bf0f588d-c19e", None, Some("nxsys")), "bf0f588d (nxsys)");
        let unknown = CapKill { culprit: None, kills: 2, ..k };
        assert!(cap_kill_text(&unknown, "x", 8).log.ends_with("a command reached the chat memory cap of 8 GB, the kernel killed 2 processes"));
    }
}
