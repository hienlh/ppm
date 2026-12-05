//! Which `codex` a Codex spawn runs, and saying so once.
//!
//! The reference runs `bun x @openai/codex …`, and `bun x` itself runs the first `codex` on the server's `PATH` when there
//! is one (measured with bun 1.3: `~/.local/bin` on `PATH` gave its codex 0.154.0, without it bun's cached npm latest,
//! 0.174.0). Only when no `codex` is on `PATH` does it fall back to the npm package. This server spawns the CLI itself
//! (docs/deviations.md, AI providers): `$PPM_RS_CODEX_CLI` when set, else `codex` from `PATH`, which is the reference's
//! first choice too. Neither says which binary that turned out to be, and a stale one on `PATH` fails turns with errors
//! that name a model, not a version. So the first spawn of each binary logs its path and `--version`.

use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

/// What a Codex spawn runs and where that resolves to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// What is handed to `Command::new`, unchanged from before this resolver existed.
    pub spawn: OsString,
    /// The file the OS runs for it (`None`: nothing on `PATH`, the spawn will fail).
    pub path: Option<PathBuf>,
    /// `PPM_RS_CODEX_CLI` or `PATH`.
    pub source: &'static str,
}

/// The order: `$PPM_RS_CODEX_CLI` when set, else `codex` looked up on `path_env` the way the spawn will.
pub(crate) fn resolve(override_cli: Option<OsString>, path_env: Option<&OsStr>) -> Resolved {
    let (spawn, source) = match override_cli {
        Some(cli) => (cli, "PPM_RS_CODEX_CLI"),
        None => (OsString::from("codex"), "PATH"),
    };
    let path = lookup(&spawn, path_env);
    Resolved { spawn, path, source }
}

/// The file `Command::new(program)` runs: a program with a directory in it as is, else the first `PATH` entry holding it
/// as an executable file (Windows: with `.exe`, which is all `Command` appends).
fn lookup(program: &OsStr, path_env: Option<&OsStr>) -> Option<PathBuf> {
    let given = Path::new(program);
    if program.is_empty() {
        return None;
    }
    if given.components().count() > 1 {
        return runnable(given).then(|| given.to_path_buf());
    }
    let name = if cfg!(windows) && given.extension().is_none() {
        let mut n = program.to_owned();
        n.push(".exe");
        n
    } else {
        program.to_owned()
    };
    std::env::split_paths(path_env?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(&name))
        .find(|candidate| runnable(candidate))
}

fn runnable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// The CLI every live Codex spawn runs. The first time each binary is resolved, its path and version are logged.
pub(crate) fn cli() -> OsString {
    let path_env = std::env::var_os("PATH");
    let resolved = resolve(std::env::var_os("PPM_RS_CODEX_CLI"), path_env.as_deref());
    static SEEN: OnceLock<Mutex<HashSet<(OsString, Option<PathBuf>)>>> = OnceLock::new();
    let first = SEEN
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert((resolved.spawn.clone(), resolved.path.clone()));
    if first {
        let Resolved { spawn, path, source } = &resolved;
        match path.clone() {
            None => eprintln!("[codex] {} (from {source}) is not a runnable file on PATH", spawn.to_string_lossy()),
            Some(path) => {
                let source = *source;
                // Off the caller's thread: a version that hangs must not hold up the chat that is starting.
                std::thread::spawn(move || {
                    eprintln!("[codex] runs {} (from {source}): {}", path.display(), version(&path));
                });
            }
        }
    }
    resolved.spawn
}

/// `<path> --version`'s first line, or why there is none. Bounded at 10 s.
fn version(path: &Path) -> String {
    let child = std::process::Command::new(path)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return format!("--version could not start: {e}"),
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return "--version did not answer within 10 s".into();
            }
        }
    }
    let mut out = String::new();
    if let Some(stdout) = child.stdout.take() {
        use std::io::Read;
        let _ = stdout.take(4096).read_to_string(&mut out);
    }
    match out.lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(line) => line.to_owned(),
        None => "--version printed nothing".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exe(dir: &Path, name: &str, mode: u32) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\necho codex-cli 9.9.9\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = mode;
        p
    }

    #[test]
    fn the_override_wins_then_the_first_runnable_codex_on_path() {
        let tmp = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "codex.exe" } else { "codex" };
        let (a, b, c) = (tmp.path().join("a"), tmp.path().join("b"), tmp.path().join("c"));
        // `a` holds a codex that cannot run (not executable), `b` and `c` runnable ones: `b` is what the spawn runs.
        exe(&a, name, 0o644);
        let in_b = exe(&b, name, 0o755);
        exe(&c, name, 0o755);
        let path = std::env::join_paths([&a, &b, &c]).unwrap();
        let from_path = resolve(None, Some(&path));
        #[cfg(unix)]
        assert_eq!(from_path, Resolved { spawn: "codex".into(), path: Some(in_b.clone()), source: "PATH" });
        #[cfg(not(unix))]
        assert_eq!(from_path.source, "PATH");

        // The override is taken over every `PATH` entry, by path as given or by name on `PATH`.
        let pinned = exe(&tmp.path().join("pinned"), "codex-latest", 0o755);
        assert_eq!(
            resolve(Some(pinned.clone().into()), Some(&path)),
            Resolved { spawn: pinned.clone().into(), path: Some(pinned.clone()), source: "PPM_RS_CODEX_CLI" }
        );
        let by_name = resolve(Some("codex-latest".into()), Some(&std::env::join_paths([&a, &pinned.parent().unwrap().to_path_buf()]).unwrap()));
        assert_eq!(by_name.spawn, OsString::from("codex-latest"));
        assert_eq!(by_name.source, "PPM_RS_CODEX_CLI");
        #[cfg(unix)]
        assert_eq!(by_name.path, Some(pinned.clone()));

        // Nothing on `PATH`, no `PATH`, an override that names no file: still spawned as before, resolved to nothing.
        assert_eq!(resolve(None, Some(&std::env::join_paths([&tmp.path().join("empty")]).unwrap())).path, None);
        assert_eq!(resolve(None, None), Resolved { spawn: "codex".into(), path: None, source: "PATH" });
        assert_eq!(resolve(Some(tmp.path().join("gone").into()), Some(&path)).path, None);
        let _ = in_b;
    }

    #[cfg(unix)]
    #[test]
    fn the_version_is_the_first_line_codex_prints() {
        let tmp = tempfile::tempdir().unwrap();
        let ok = exe(tmp.path(), "codex", 0o755);
        assert_eq!(version(&ok), "codex-cli 9.9.9");
        let quiet = tmp.path().join("quiet");
        std::fs::write(&quiet, "#!/bin/sh\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&quiet, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(version(&quiet), "--version printed nothing");
    }
}
