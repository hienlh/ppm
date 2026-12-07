//! Names and places of the Windows remote-desktop helper (`win32-helper/helper-paths.ts`): a few Task
//! Scheduler tasks that run a fixed PowerShell script as SYSTEM, so PPM (which never runs as an
//! administrator) can bring its own disconnected session back to the console.
//!
//! Everything the SYSTEM side reads or writes lives under Program Files, where a normal user can
//! create, rename or replace nothing, the state files included.

use std::path::{Path, PathBuf};

/// Bumped whenever the generated scripts change, so an older install reports "update needed".
pub(crate) const HELPER_VERSION: u32 = 3;

/// The oldest installed helper PPM still runs: v1 had none of the safety rules (it turned the virtual
/// display off while it was the console session's only screen, which locked a PC out); v2 has all of
/// them and v3 only added run timings.
pub(crate) const MIN_USABLE_HELPER_VERSION: u32 = 2;

/// Each action is its own task with a fixed command line: a task cannot be handed anything.
pub(crate) const HELPER_ACTIONS: [&str; 5] = ["Reattach", "DisplayOn", "DisplayOff", "Confirm", "Rescue"];
/// What PPM itself starts. `Rescue` is only ever started by its own timer.
pub(crate) const PPM_HELPER_ACTIONS: [&str; 4] = ["Reattach", "DisplayOn", "DisplayOff", "Confirm"];

/// How long after `Reattach`/`DisplayOn` the safety net runs unless confirmed.
pub(crate) const RESCUE_MINUTES: u32 = 5;

/// How many risky changes the SYSTEM helper makes per window, whoever asks.
pub(crate) const RATE_WINDOW_MINUTES: u32 = 30;
/// `RATE_LIMITS`, in TS's key order (the rate-limit script lists the groups in it).
pub(crate) const RATE_LIMITS: [(&str, u32); 2] = [("reattach", 3), ("display", 4)];

pub(crate) fn rate_limit(group: &str) -> u32 {
    RATE_LIMITS.iter().find(|(g, _)| *g == group).map_or(0, |(_, n)| *n)
}

/// One top-level folder. Not `\PPM\…`: `\PPM` is already PPM's own autostart *task* on Windows.
pub(crate) const TASK_FOLDER_NAME: &str = "PPM-RemoteDesktop";

pub(crate) fn task_folder() -> String {
    format!("\\{TASK_FOLDER_NAME}\\")
}

pub(crate) fn task_name(action: &str) -> String {
    format!("{}{action}", task_folder())
}

/// `process.env.X || fallback`: an empty value counts as unset.
fn env_or(name: &str, fallback: &str) -> String {
    std::env::var(name).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| fallback.to_string())
}

/// `path.win32.join` for the absolute paths built here: parts joined by `\`, runs of separators
/// collapsed to one.
pub(crate) fn win_join(parts: &[&str]) -> String {
    let joined = parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join("\\");
    let mut out = String::with_capacity(joined.len());
    let mut last_sep = false;
    for c in joined.chars() {
        let sep = c == '\\' || c == '/';
        if sep {
            if !last_sep {
                out.push('\\');
            }
        } else {
            out.push(c);
        }
        last_sep = sep;
    }
    out
}

fn system_root() -> String {
    env_or("SystemRoot", "C:\\Windows")
}

/// Always the absolute path: a task or an elevated launch must not resolve PowerShell on PATH.
pub(crate) fn powershell_exe() -> String {
    win_join(&[&system_root(), "System32", "WindowsPowerShell", "v1.0", "powershell.exe"])
}

pub(crate) fn schtasks_exe() -> String {
    win_join(&[&system_root(), "System32", "schtasks.exe"])
}

pub(crate) fn whoami_exe() -> String {
    win_join(&[&system_root(), "System32", "whoami.exe"])
}

#[derive(Debug, Clone)]
pub(crate) struct HelperPaths {
    /// `%ProgramFiles%\PPM\RemoteDesktopHelper`, admin-writable only.
    #[allow(dead_code)] // Named for parity with TS; the scripts carry it, PPM itself never reads it.
    pub install_dir: String,
    pub helper_script: String,
    pub state_dir: String,
    pub install_record: String,
    pub last_run: String,
    #[allow(dead_code)] // Named for parity with TS; only the helper itself writes it.
    pub log: String,
    /// Where PPM (unelevated) stages the payload the elevated bootstrap reads and re-verifies.
    pub staging_dir: PathBuf,
}

impl HelperPaths {
    pub(crate) fn state_file(&self, name: &str) -> String {
        win_join(&[&self.state_dir, name])
    }
}

pub(crate) fn helper_paths(home: &Path) -> HelperPaths {
    let install_dir = win_join(&[&env_or("ProgramFiles", "C:\\Program Files"), "PPM", "RemoteDesktopHelper"]);
    let state_dir = win_join(&[&install_dir, "state"]);
    HelperPaths {
        helper_script: win_join(&[&install_dir, "helper.ps1"]),
        install_record: win_join(&[&state_dir, "install.json"]),
        last_run: win_join(&[&state_dir, "last-run.json"]),
        log: win_join(&[&state_dir, "helper.log"]),
        install_dir,
        state_dir,
        staging_dir: home.join("remote-desktop-helper"),
    }
}
