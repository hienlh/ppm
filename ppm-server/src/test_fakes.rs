//! Test fakes: scripts that stand in for a CLI (claude, codex, npm, gst-launch, cloudflared…) in a test.
//!
//! macOS assesses every newly written executable on its first run, one file at a time across the whole machine:
//! measured on the release Mac, a fresh script's first start took 220-390 ms and a second start of the same file
//! 35 ms. A test that writes a fake and then spawns it under a short deadline therefore races every other test (and
//! every other cargo on the box) writing a fake at the same moment, and loses now and then, a different test each run.
//!
//! [`write_fake`] writes the script, makes it executable and runs it once before the test gets it, so the assessment
//! is paid outside any deadline. The warm-up run passes `--ppm-warm-up` as its only argument; a line put right after
//! the shebang answers it by exiting 0 before the fake's own code runs, so the warm-up logs nothing, reads no stdin and
//! touches no marker file. A fake that is rewritten later in a test is a new file to macOS: write it with
//! [`write_fake`] again.

use std::path::Path;

/// The argument of the warm-up run. A fake's own code never sees it.
const WARM_UP_ARG: &str = "--ppm-warm-up";

/// Writes `source` (a script starting with its shebang line) to `path` with mode 0o755 and runs it once.
pub(crate) fn write_fake(path: &Path, source: &str) {
    write_fake_mode(path, source, 0o755);
}

/// [`write_fake`] with the given mode bits. A mode that does not let its owner (the test) run the file writes it as it
/// is and runs nothing: such a fake exists to be refused.
pub(crate) fn write_fake_mode(path: &Path, source: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    if mode & 0o100 == 0 {
        std::fs::write(path, source).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        return;
    }
    let (shebang, body) = source.split_once('\n').unwrap_or((source, ""));
    assert!(shebang.starts_with("#!"), "a fake starts with its shebang line: {shebang}");
    let guard = warm_up_guard(shebang);
    // Written under a name of its own and renamed into place, so nothing ever runs a half-written fake.
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("fake");
    let staged = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&staged, format!("{shebang}\n{guard}\n{body}")).unwrap();
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(mode)).unwrap();
    std::fs::rename(&staged, path).unwrap();
    warm_up(path);
}

/// Runs a fake written by [`write_fake`] with the warm-up argument and checks it exited 0.
///
/// The warm-up also waits out "Text file busy" (ETXTBSY): another test thread that forked while this fake's write
/// descriptor was open keeps a copy of it until its child reaches its own exec, and the kernel refuses to exec a file
/// anyone holds open for writing. Such a copy can only have been inherited before the close, so once one run gets
/// through every later one does; the warm-up retries for at most 10 s (rust-rewrite c1c569a0d, ppm/117).
fn warm_up(path: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        let run = std::process::Command::new(path)
            .arg(WARM_UP_ARG)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        match run {
            Err(err) if err.raw_os_error() == Some(libc::ETXTBSY) && std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            other => {
                break other.unwrap_or_else(|err| panic!("the fake {} could not start for its warm-up: {err}", path.display()))
            }
        }
    };
    assert!(status.success(), "the fake {}'s warm-up run failed: {status}", path.display());
}

/// The line that makes a fake exit at once when its only argument is the warm-up one, in the fake's own language.
fn warm_up_guard(shebang: &str) -> String {
    let interpreter = shebang.trim_start_matches("#!").split_whitespace().filter(|word| *word != "/usr/bin/env").next()
        .unwrap_or("");
    let name = interpreter.rsplit('/').next().unwrap_or(interpreter);
    if name.starts_with("python") {
        format!("import sys as _ppm_sys\nif _ppm_sys.argv[1:] == [\"{WARM_UP_ARG}\"]: _ppm_sys.exit(0)")
    } else if matches!(name, "sh" | "bash" | "dash" | "zsh") {
        format!("[ \"$#\" = 1 ] && [ \"$1\" = {WARM_UP_ARG} ] && exit 0")
    } else if matches!(name, "node" | "bun") {
        format!("if (process.argv.length === 3 && process.argv[2] === \"{WARM_UP_ARG}\") process.exit(0);")
    } else {
        panic!("no warm-up guard for a fake run by {shebang}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_warmed_up_fake_runs_its_own_code_only_when_called_for_real() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");
        let fake = dir.path().join("fake");
        write_fake(&fake, &format!("#!/bin/sh\nset -e\necho \"$@\" >> '{}'\n", marker.display()));
        assert!(!marker.exists(), "the warm-up run reached the fake's own code");
        let out = std::process::Command::new(&fake).arg("--version").status().unwrap();
        assert!(out.success());
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "--version\n");

        let py = dir.path().join("fake.py");
        write_fake(&py, &format!("#!/usr/bin/env python3\nopen('{}', 'a').write('py\\n')\n", marker.display()));
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "--version\n");
    }

    #[test]
    fn a_fake_without_an_execute_bit_is_written_and_never_run() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake");
        write_fake_mode(&fake, "#!/bin/sh\nexit 1\n", 0o644);
        assert_eq!(std::fs::read_to_string(&fake).unwrap(), "#!/bin/sh\nexit 1\n");
        // Runnable by other users only: the test cannot run it either.
        write_fake_mode(&fake, "#!/bin/sh\nexit 1\n", 0o611);
        assert_eq!(std::fs::read_to_string(&fake).unwrap(), "#!/bin/sh\nexit 1\n");
    }
}
