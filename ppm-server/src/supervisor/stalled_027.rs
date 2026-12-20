//! Finishing an upgrade a PPM 0.27 binary install could not hand over (ppm/285, option A).
//!
//! 0.27 compiled with Bun respawns itself for an upgrade from `process.argv`, whose first word in a compiled binary is
//! `"bun"`, not the exe: the respawn fails, and 0.27 keeps running from `ppm.exe.old`, the name its updater gave the
//! running binary when it put this one in its place. On Windows nothing restarts it (no service manager): the `\PPM`
//! task runs this binary's `__ensure_supervisor__` every 2 minutes, which saw a live supervisor and did nothing, so 0.28
//! started only at the next reboot or logoff.
//!
//! So the watchdog stops that 0.27 and starts this build, which takes over and imports as on any first start
//! (`ts_upgrade`, `import::adopt`). The proof is strict and per process: its executable, read from the process itself
//! (`QueryFullProcessImageNameW`, which follows a rename), is exactly this binary's path plus `.old`, and it is stopped
//! through a handle pinned to it. Age, folder or a similar name never count. Nothing happens while an upgrade is in
//! flight (a fresh "upgrading" status, a staged release, a pending npm/bun install), and every stop is logged.
use serde_json::Value;
use std::path::{Path, PathBuf};

/// What 0.27's updater calls the running binary it moved aside (`upgrade.service.ts`).
const REPLACED_SUFFIX: &str = ".old";

/// True when `image` is `own_exe` renamed aside by 0.27's updater: the same path plus `.old`, nothing else.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_replaced_self(image: &Path, own_exe: &Path) -> bool {
    let image = image.to_string_lossy();
    let Some(stem) = image.strip_suffix(REPLACED_SUFFIX) else { return false };
    super::ts_upgrade::same_path(Path::new(stem), own_exe)
}

/// True while an upgrade is under way and nothing may be stopped: 0.27 or this build says "upgrading" within the
/// watchdog's grace, or this build has a release staged or an npm/bun install pending.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn upgrade_in_flight(status_state: Option<&str>, status_age_ms: Option<i64>, staged_or_pending: bool) -> bool {
    staged_or_pending
        || (status_state == Some("upgrading") && status_age_ms.is_none_or(|a| a < super::watchdog::UPGRADE_GRACE_MS))
}

/// One process of the stalled 0.27, by its `status.json` key, with what proved it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct Proven {
    pub key: &'static str,
    pub pid: u32,
    pub image: PathBuf,
}

/// The supervisor and server `status` names that are this binary renamed aside (`image_of` reads a PID's executable),
/// supervisor first; empty unless the supervisor itself is (only then did 0.27 fail to hand over).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn proven_027(status: &Value, own_exe: &Path, image_of: &dyn Fn(u32) -> Option<PathBuf>) -> Vec<Proven> {
    let pid_at = |key: &str| status.get(key).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).filter(|&p| p > 1);
    let mut out = Vec::new();
    for key in ["supervisorPid", "pid"] {
        let Some(pid) = pid_at(key) else { continue };
        if pid == std::process::id() || out.iter().any(|p: &Proven| p.pid == pid) {
            continue;
        }
        match image_of(pid) {
            Some(image) if is_replaced_self(&image, own_exe) => out.push(Proven { key, pid, image }),
            _ if key == "supervisorPid" => return Vec::new(),
            _ => {}
        }
    }
    out
}

/// Windows: the executable of a live `pid`, read on a handle whose creation time matches the process table's.
#[cfg(windows)]
fn image_of(pid: u32) -> Option<PathBuf> {
    let table = crate::win_proc_tree::reaper::read_windows_process_list()?;
    let e = table.into_iter().find(|e| e.pid == pid)?;
    super::ts_upgrade::process_exe_created(pid, e.create_time_100ns)
}

/// Stops a 0.27 that failed to hand over, when it is proven (see the module comment). True when it stopped one, so
/// the watchdog starts this build. Windows only: elsewhere a service manager restarts the new binary itself.
#[cfg(windows)]
pub(crate) fn finish(home: &Path, status: &Value, status_age_ms: Option<i64>) -> bool {
    let Ok(own_exe) = std::env::current_exe() else { return false };
    let state = status.get("state").and_then(Value::as_str);
    let dir = own_exe.parent().map(Path::to_path_buf);
    let staged = dir.as_deref().is_some_and(|d| d.join(crate::ops::release_upgrade::STAGE_DIR).exists());
    let pending = home.join(crate::ops::pm_upgrade::RECORD).exists();
    let proven = proven_027(status, &own_exe, &image_of);
    if proven.is_empty() {
        return false;
    }
    if upgrade_in_flight(state, status_age_ms, staged || pending) {
        super::watchdog::watchdog_log(
            home,
            "INFO",
            &format!(
                "PPM 0.27's supervisor (PID {}) runs from {}, but an upgrade is in flight (state {:?}, staged {staged}, \
                 pending {pending}): leaving it for now",
                proven[0].pid,
                proven[0].image.display(),
                state.unwrap_or("none")
            ),
        );
        return false;
    }
    let mut stopped_supervisor = false;
    for p in &proven {
        // Pinned first, then its executable read again on the pinned process: a PID reused since is never touched.
        let Some(pin) = crate::platform::ProcessId::from_raw(p.pid as i32).and_then(crate::platform::PinnedProcess::open) else {
            continue;
        };
        if !image_of(p.pid).is_some_and(|i| is_replaced_self(&i, &own_exe)) {
            continue;
        }
        let what = if p.key == "supervisorPid" { "supervisor" } else { "server" };
        super::watchdog::watchdog_log(
            home,
            "WARN",
            &format!(
                "PPM 0.27's {what} (PID {}) runs from {}, the binary this upgrade replaced, and could not hand over: \
                 stopping it so this version starts and finishes the upgrade",
                p.pid,
                p.image.display()
            ),
        );
        let gone = super::ts_upgrade::stop(&pin);
        if !gone {
            super::watchdog::watchdog_log(home, "ERROR", &format!("PPM 0.27's {what} (PID {}) did not exit", p.pid));
            return false;
        }
        stopped_supervisor |= p.key == "supervisorPid";
    }
    stopped_supervisor
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const OWN: &str = r"C:\Users\u\.ppm\bin\ppm.exe";

    fn images<'a>(map: &'a [(u32, &'a str)]) -> impl Fn(u32) -> Option<PathBuf> + 'a {
        move |pid| map.iter().find(|(p, _)| *p == pid).map(|(_, i)| PathBuf::from(*i))
    }

    #[test]
    fn only_this_binary_renamed_aside_counts() {
        let own = Path::new(OWN);
        assert!(is_replaced_self(Path::new(r"C:\Users\u\.ppm\bin\ppm.exe.old"), own));
        // Windows (and macOS) paths: case does not matter; the verbatim prefix never does.
        if cfg!(any(windows, target_os = "macos")) {
            assert!(is_replaced_self(Path::new(r"\\?\c:\users\U\.PPM\bin\PPM.EXE.old"), own));
        }
        assert!(is_replaced_self(Path::new(r"\\?\C:\Users\u\.ppm\bin\ppm.exe.old"), own));
        // This binary itself, another folder, a similar name, another suffix: never.
        assert!(!is_replaced_self(own, own));
        assert!(!is_replaced_self(Path::new(r"C:\Users\u\Downloads\ppm.exe.old"), own));
        assert!(!is_replaced_self(Path::new(r"C:\Users\u\.ppm\bin\ppm-old.exe"), own));
        assert!(!is_replaced_self(Path::new(r"C:\Users\u\.ppm\bin\ppm.exe.bak"), own));
        assert!(!is_replaced_self(Path::new(r"C:\Users\u\.ppm\bin\notppm.exe.old"), own));
    }

    /// The stalled 0.27: its supervisor and server run this binary renamed aside, and both are proven; the server is
    /// never taken without the supervisor (then nothing failed to hand over).
    #[test]
    fn a_supervisor_and_server_running_the_replaced_binary_are_proven() {
        let own = Path::new(OWN);
        let status = json!({ "supervisorPid": 4100, "pid": 4200, "edgePid": 4300 });
        let old = r"C:\Users\u\.ppm\bin\ppm.exe.old";
        let found = proven_027(&status, own, &images(&[(4100, old), (4200, old), (4300, old)]));
        assert_eq!(found.iter().map(|p| (p.key, p.pid)).collect::<Vec<_>>(), vec![("supervisorPid", 4100), ("pid", 4200)]);
        // The edge and tunnels are left to the takeover of the supervisor this build starts (`ts_upgrade`).

        // A supervisor that is this build itself (an ordinary running 0.28): nothing.
        assert!(proven_027(&status, own, &images(&[(4100, OWN), (4200, old)])).is_empty());
        // A supervisor that cannot be read: nothing.
        assert!(proven_027(&status, own, &images(&[(4200, old)])).is_empty());
    }

    /// An unrelated process holding the PID the status names, with a similar name, is never taken.
    #[test]
    fn an_unrelated_process_with_a_similar_name_is_refused() {
        let own = Path::new(OWN);
        let status = json!({ "supervisorPid": 4100, "pid": 4200 });
        for other in [
            r"C:\Program Files\Other\ppm.exe.old",
            r"C:\Users\u\.ppm\bin\ppm.exe.old.bak",
            r"C:\Users\u\AppData\Local\Temp\ppm.exe.old",
            r"C:\Windows\System32\svchost.exe",
        ] {
            assert!(proven_027(&status, own, &images(&[(4100, other), (4200, other)])).is_empty(), "{other}");
        }
    }

    #[test]
    fn nothing_is_stopped_while_an_upgrade_is_in_flight() {
        let grace = crate::supervisor::watchdog::UPGRADE_GRACE_MS;
        assert!(upgrade_in_flight(Some("upgrading"), Some(10_000), false));
        assert!(upgrade_in_flight(Some("upgrading"), None, false), "an unknown age counts as fresh");
        assert!(!upgrade_in_flight(Some("upgrading"), Some(grace + 1), false), "a stale upgrading is not in flight");
        assert!(!upgrade_in_flight(Some("running"), Some(10_000), false));
        assert!(upgrade_in_flight(Some("running"), Some(10_000), true), "a staged release or pending install");
    }
}
