//! Which processes run an executable from a folder, so a release folder is never replaced under another PPM.
//!
//! A release-folder upgrade (`release_upgrade`) renames the files a folder's PPM runs from. Only this PPM's own
//! processes may be running from it then: its supervisor, edge and server (named in its `status.json`), this process,
//! and whatever those started. Any other process with its executable there is another PPM sharing the folder (on
//! HIEN-PC, a scratch test run from the live install's folder), and the upgrade is refused rather than pulling the
//! files from under it.
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// One process: its PID, its parent's, and its executable when it can be read.
#[derive(Debug, Clone)]
pub(crate) struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub exe: Option<PathBuf>,
}

/// The PIDs this home's PPM is known by: this process and what its `status.json` names.
pub(crate) fn own_pids(home: &Path) -> Vec<u32> {
    let status = crate::network::supervisor_state::read_status(home);
    let mut out = vec![std::process::id()];
    for key in ["supervisorPid", "pid", "edgePid", "shareHostPid"] {
        if let Some(pid) = status.get(key).and_then(|v| v.as_u64()).and_then(|n| u32::try_from(n).ok()).filter(|&p| p > 1) {
            out.push(pid);
        }
    }
    out
}

/// The processes in `procs` whose executable lies in `dir` and that are neither in `allowed` nor started, at any depth,
/// by one of them.
pub(crate) fn foreign(procs: &[Proc], dir: &Path, allowed: &[u32]) -> Vec<u32> {
    let mut ours: HashSet<u32> = allowed.iter().copied().collect();
    // Parents before children is not guaranteed: grow the set until it stops growing.
    loop {
        let before = ours.len();
        for p in procs {
            if ours.contains(&p.ppid) && p.pid != p.ppid {
                ours.insert(p.pid);
            }
        }
        if ours.len() == before {
            break;
        }
    }
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.strip_suffix(" (deleted)").unwrap_or(&s).to_owned();
        if cfg!(any(windows, target_os = "macos")) { s.to_lowercase() } else { s }
    };
    let root = format!("{}/", norm(dir).trim_end_matches('/'));
    procs
        .iter()
        .filter(|p| !ours.contains(&p.pid) && p.exe.as_deref().is_some_and(|e| norm(e).starts_with(&root)))
        .map(|p| p.pid)
        .collect()
}

/// One row of `ps -axo pid=,ppid=,comm=`. `ps` pads its columns to the widest value, so the fields are split on runs of
/// whitespace; the command (a path that may hold spaces) is the rest of the row.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_ps_row(row: &str) -> Option<Proc> {
    let (pid, rest) = row.trim_start().split_once(char::is_whitespace)?;
    let rest = rest.trim_start();
    let (ppid, comm) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let comm = comm.trim();
    Some(Proc { pid: pid.parse().ok()?, ppid: ppid.parse().ok()?, exe: (!comm.is_empty()).then(|| PathBuf::from(comm)) })
}

/// Every process the system lists. On Windows only the images PPM runs from its folders (`ppm`, `ppm-walk`, `claude`) get
/// their path read.
pub(crate) fn list() -> Vec<Proc> {
    #[cfg(target_os = "linux")]
    {
        let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
        dir.flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .filter_map(|pid| {
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                let ppid = stat[stat.rfind(')')? + 1..].split_whitespace().nth(1)?.parse().ok()?;
                Some(Proc { pid, ppid, exe: std::fs::read_link(format!("/proc/{pid}/exe")).ok() })
            })
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(out) = crate::hidden_spawn::command("ps").args(["-axo", "pid=,ppid=,comm="]).output() else { return Vec::new() };
        String::from_utf8_lossy(&out.stdout).lines().filter_map(parse_ps_row).collect()
    }
    #[cfg(windows)]
    {
        let Some(table) = crate::win_proc_tree::reaper::read_windows_process_list() else { return Vec::new() };
        table
            .into_iter()
            .map(|e| {
                let exe = matches!(e.name.as_str(), "ppm" | "ppm-walk" | "claude")
                    .then(|| crate::supervisor::ts_upgrade::process_exe_created(e.pid, e.create_time_100ns))
                    .flatten();
                Proc { pid: e.pid, ppid: e.ppid, exe }
            })
            .collect()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        Vec::new()
    }
}

/// The modes a PPM runs as for as long as it serves: a supervisor, a server, an edge or a share host. A `ppm` command
/// (`ppm logs -f`, the `\PPM` task's watchdog run) or a Claude CLI does not make a folder another PPM's, and Windows
/// renames a running executable anyway.
const SERVING_MODES: [&str; 4] = ["__supervise__", "__serve__", "__edge__", "__share_host__"];

/// A process gone since the listing does not count; one that cannot be opened or whose command line cannot be read
/// (another account's, elevated) does while it runs, since nothing shows it is not a serving PPM.
fn serves(pid: u32) -> bool {
    let Some(p) = crate::platform::ProcessId::from_raw(pid as i32).and_then(crate::platform::PinnedProcess::open) else {
        return crate::supervisor::is_pid_running(pid);
    };
    p.cmdline_args().is_none_or(|args| args.iter().any(|a| SERVING_MODES.contains(&a.as_str())))
}

/// `Err` naming another PPM that serves from `dir` (see the module comment).
pub(crate) fn refuse_if_shared(dir: &Path, home: &Path) -> Result<(), String> {
    let others: Vec<u32> = foreign(&list(), dir, &own_pids(home)).into_iter().filter(|&pid| serves(pid)).collect();
    if others.is_empty() {
        return Ok(());
    }
    Err(format!(
        "another PPM (PID {}) runs from {}, which this one would replace: stop it, or upgrade from its own folder",
        others.iter().map(u32::to_string).collect::<Vec<_>>().join(", "),
        dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, exe: &str) -> Proc {
        Proc { pid, ppid, exe: Some(PathBuf::from(exe)) }
    }

    #[test]
    fn only_a_process_outside_this_ppms_tree_running_from_the_folder_is_foreign() {
        let procs = vec![
            p(10, 1, "/opt/ppm/ppm"),           // this supervisor
            p(11, 10, "/opt/ppm/ppm"),          // its server
            p(12, 11, "/opt/ppm/ppm-walk"),     // the server's walker
            p(13, 11, "/usr/bin/bun"),          // the server's SDK host
            p(20, 1, "/opt/ppm/.upgrade-prev-a/ppm"), // an edge adopted across an upgrade, named in status
            p(30, 1, "/opt/ppm/ppm"),           // another PPM started from the same folder
            p(31, 30, "/opt/ppm/ppm-walk"),     // and its child
            p(40, 1, "/opt/ppmx/ppm"),          // a folder whose name merely starts the same
            p(41, 1, "/opt/ppm/ppm (deleted)"), // another PPM whose binary was replaced
        ];
        let mut found = foreign(&procs, Path::new("/opt/ppm"), &[10, 20]);
        found.sort();
        assert_eq!(found, vec![30, 31, 41]);
        assert_eq!(foreign(&procs, Path::new("/opt/ppm/"), &[10, 20, 30, 41]), Vec::<u32>::new());
    }

    #[test]
    fn this_process_and_the_status_pids_are_this_ppms() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("status.json"), r#"{"supervisorPid":4100,"pid":4200,"edgePid":4300,"tunnelPid":4400}"#).unwrap();
        let pids = own_pids(tmp.path());
        assert_eq!(pids[0], std::process::id());
        assert_eq!(&pids[1..], &[4100, 4200, 4300], "a tunnel is cloudflared, never from the folder");
    }

    /// `ps` pads every column to its widest value: a padded parent id or a path with spaces still reads as one row.
    #[test]
    fn a_padded_ps_row_is_read_whole() {
        let p = parse_ps_row("  4200     1 /Users/u/My Apps/ppm/ppm").unwrap();
        assert_eq!((p.pid, p.ppid), (4200, 1));
        assert_eq!(p.exe.as_deref(), Some(Path::new("/Users/u/My Apps/ppm/ppm")));
        let p = parse_ps_row("17976401 12 /opt/ppm/ppm-walk").unwrap();
        assert_eq!((p.pid, p.ppid), (17976401, 12));
        assert!(parse_ps_row("   99   7").unwrap().exe.is_none(), "no command");
        assert!(parse_ps_row("  PID  PPID COMM").is_none(), "a header is no row");
    }

    /// The live listing finds this test process's own executable in its folder, and calls it ours when allowed.
    #[test]
    fn the_listing_sees_this_process() {
        let me = std::env::current_exe().unwrap();
        let dir = me.parent().unwrap();
        let procs = list();
        assert!(procs.iter().any(|p| p.pid == std::process::id()) || cfg!(windows), "Windows reads only PPM's images");
        assert!(!foreign(&procs, dir, &[std::process::id()]).contains(&std::process::id()));
    }
}
