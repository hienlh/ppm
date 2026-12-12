//! The one way a test writes a stand-in program (a fake `claude`, `npm`, `gst-launch-1.0`, …) that the code under
//! test then runs.
//!
//! Linux refuses to exec a file that any process has open for writing (`ETXTBSY`, "Text file busy"). Closing the
//! file is not enough in a test binary: while it was open, any other test thread may have forked a child, and that
//! child holds a copy of the descriptor until it reaches its own exec (close-on-exec), a moment later. Writing under
//! another name and renaming keeps the same file, so it does not close that window by itself. What does is waiting
//! for it: after the rename this runs the script once in a probe mode that exits at its first line, trying again
//! only while exec answers `ETXTBSY`. A copy inherited before the close is the only one there can be, so once one
//! run gets through, every later run does too.
//!
//! Off Unix there is no exec bit and no such refusal, so the script is only written.
#![cfg(test)]

use std::path::Path;
#[cfg(unix)]
use std::{
    io,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[cfg(unix)]
/// The variable that makes a script written here exit before its own first line.
const PROBE_VAR: &str = "PPM_FAKE_SCRIPT_PROBE";
#[cfg(unix)]
/// How long a probe keeps trying while the file is busy; a forked child reaches its exec well within it.
const BUSY_BUDGET: Duration = Duration::from_secs(10);

/// Writes `body` (a `#!` script) to `path` as an executable (0755), and returns once it can be run.
pub(crate) fn write_fake_script(path: &Path, body: &str) {
    #[cfg(not(unix))]
    std::fs::write(path, body).unwrap_or_else(|e| panic!("writing {}: {e}", path.display()));
    #[cfg(unix)]
    write_renamed(path, &with_probe_exit(body)).unwrap_or_else(|e| panic!("writing {}: {e}", path.display()));
    #[cfg(unix)]
    wait_until_runnable(path, BUSY_BUDGET).unwrap_or_else(|e| panic!("running {}: {e}", path.display()));
}

#[cfg(unix)]
/// `body` with a line after its `#!` line that exits at once when [`PROBE_VAR`] is set.
fn with_probe_exit(body: &str) -> String {
    let (shebang, rest) = body.split_once('\n').unwrap_or((body, ""));
    assert!(shebang.starts_with("#!"), "a fake script starts with #!: {shebang:?}");
    let exit = if shebang.contains("python") {
        format!("import os as _ppm_os\nif _ppm_os.environ.get(\"{PROBE_VAR}\"): raise SystemExit(0)")
    } else if shebang.contains("node") || shebang.contains("bun") {
        format!("if (process.env.{PROBE_VAR}) process.exit(0);")
    } else {
        format!("[ -n \"${{{PROBE_VAR}:-}}\" ] && exit 0")
    };
    format!("{shebang}\n{exit}\n{rest}")
}

#[cfg(unix)]
/// Writes `content` to a file of its own beside `path`, makes it executable and renames it into place.
fn write_renamed(path: &Path, content: &str) -> io::Result<()> {
    let name = path.file_name().ok_or_else(|| io::Error::other("no file name"))?.to_string_lossy();
    let part = path.with_file_name(format!(".{name}.{}.part", uuid::Uuid::new_v4().simple()));
    std::fs::write(&part, content)?;
    std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&part, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })
}

#[cfg(unix)]
/// Runs `path` in probe mode until exec stops answering `ETXTBSY` (for at most `budget`). Any other failure, a
/// probe that does not exit 0, and a file still busy after `budget` come back as errors.
fn wait_until_runnable(path: &Path, budget: Duration) -> io::Result<()> {
    let started = Instant::now();
    let mut wait = Duration::from_millis(2);
    loop {
        let run = Command::new(path)
            .env(PROBE_VAR, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match run {
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && started.elapsed() < budget => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_millis(100));
            }
            Err(e) => return Err(e),
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => return Err(io::Error::other(format!("the probe run ended with {status}"))),
        }
    }
}

#[cfg(unix)]
mod tests {
    use super::*;

    fn busy(e: &io::Error) -> bool {
        e.raw_os_error() == Some(libc::ETXTBSY)
    }

    /// The failure seen in the suite (`could not run …/npm: Text file busy`, ppm/117's whisper stand-in), made
    /// deterministic by holding a descriptor open for writing the way a forked child does: a plain exec is refused,
    /// the probe waits until the descriptor goes and then the script runs.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_script_still_open_for_writing_is_waited_for_and_then_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool");
        write_renamed(&path, &with_probe_exit("#!/bin/sh\necho ran > \"$0.out\"\n")).unwrap();
        let held = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        // Reproduced: exec refuses it while the descriptor is open.
        assert!(busy(&Command::new(&path).status().unwrap_err()));
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(held);
        });
        let started = Instant::now();
        wait_until_runnable(&path, BUSY_BUDGET).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(100), "{:?}", started.elapsed());
        release.join().unwrap();
        // The probe exited before the script's own first line, and a real run now gets through.
        assert!(!dir.path().join("tool.out").exists());
        assert!(Command::new(&path).status().unwrap().success());
        assert_eq!(std::fs::read_to_string(dir.path().join("tool.out")).unwrap(), "ran\n");
    }

    /// Bounded, and only "busy" is waited for: a file busy past the budget and a script that cannot run at all
    /// come back as errors.
    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_busy_file_is_waited_for_and_never_past_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool");
        write_renamed(&path, &with_probe_exit("#!/bin/sh\nexit 0\n")).unwrap();
        let held = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let started = Instant::now();
        assert!(busy(&wait_until_runnable(&path, Duration::from_millis(200)).unwrap_err()));
        assert!(started.elapsed() >= Duration::from_millis(200));
        drop(held);
        let broken = dir.path().join("broken");
        write_renamed(&broken, "#!/nonexistent/interpreter\n").unwrap();
        let started = Instant::now();
        assert_eq!(wait_until_runnable(&broken, BUSY_BUDGET).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// A test that writes a script and makes it executable by hand brings the flake back; only production code that
    /// installs a program of its own may do that.
    #[test]
    fn no_test_writes_an_executable_by_hand() {
        const PRODUCTION: [&str; 2] = ["chat_session_processes.rs", "network/cloudflared.rs"];
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        let mut dirs = vec![src.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                let rel = path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
                if !rel.ends_with(".rs") || rel == "test_fake_script.rs" || PRODUCTION.contains(&rel.as_str()) {
                    continue;
                }
                let lines: Vec<String> = std::fs::read_to_string(&path).unwrap().lines().map(str::to_owned).collect();
                for (i, line) in lines.iter().enumerate() {
                    let Some(at) = line.find("fs::write(") else { continue };
                    // The written path, and whether the lines after it make that same path executable.
                    let near = lines[i..lines.len().min(i + 12)].join("\n");
                    let after = &near[at + "fs::write(".len()..];
                    let written = after.split(',').next().unwrap_or("").trim().trim_start_matches('&');
                    let executable = near.contains("from_mode(0o7") || near.contains("set_mode(0o7");
                    let same_path = near
                        .lines()
                        .any(|l| (l.contains("set_permissions(") || l.contains("metadata(")) && l.contains(written));
                    if !written.is_empty() && executable && same_path {
                        found.push(format!("{rel}:{}", i + 1));
                    }
                }
            }
        }
        assert!(found.is_empty(), "write stand-in scripts with crate::test_fake_script::write_fake_script: {found:?}");
    }

    #[test]
    fn every_kind_of_stand_in_exits_in_probe_mode_and_runs_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let mut kinds = vec![("sh", "#!/bin/sh\nset -eu\necho sh\n")];
        if Command::new("python3").arg("-c").arg("").status().is_ok_and(|s| s.success()) {
            kinds.push(("py", "#!/usr/bin/env python3\nprint('py')\n"));
        }
        for (name, body) in kinds {
            let path = dir.path().join(name);
            write_fake_script(&path, body);
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755, "{name}");
            let probe = Command::new(&path).env(PROBE_VAR, "1").output().unwrap();
            assert!(probe.status.success() && probe.stdout.is_empty(), "{name}: {probe:?}");
            let run = Command::new(&path).env_remove(PROBE_VAR).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), name);
        }
        // Nothing but the scripts is left in the folder.
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(left.iter().all(|n| !n.to_string_lossy().ends_with(".part")), "{left:?}");
    }
}
