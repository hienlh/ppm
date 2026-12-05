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
    /// What is handed to `Command::new`: the absolute path when one was found, so the spawn runs the very file the log
    /// names whatever directory the app-server is started in; else the name as given (the spawn then fails as before).
    pub spawn: OsString,
    /// The absolute file it resolved to (`None`: nothing runnable, the spawn will fail).
    pub path: Option<PathBuf>,
    /// `PPM_RS_CODEX_CLI` or `PATH`.
    pub source: &'static str,
}

/// The order: `$PPM_RS_CODEX_CLI` when set, else `codex` looked up on `path_env`. Anything relative (an override like
/// `./bin/codex`, a `PATH` entry like `bin`) is taken from `cwd`, the server's own directory, never the project the
/// app-server is started in. Empty `PATH` entries are skipped.
pub(crate) fn resolve(override_cli: Option<OsString>, path_env: Option<&OsStr>, cwd: &Path) -> Resolved {
    let (given, source) = match override_cli {
        Some(cli) => (cli, "PPM_RS_CODEX_CLI"),
        None => (OsString::from("codex"), "PATH"),
    };
    let path = lookup(&given, path_env, cwd);
    let spawn = path.clone().map_or(given, PathBuf::into_os_string);
    Resolved { spawn, path, source }
}

/// The absolute file for `program`: with a directory in it, that file; else the first `PATH` entry holding it as a file
/// this process may execute (Windows: with `.exe`, which is all `Command` appends).
fn lookup(program: &OsStr, path_env: Option<&OsStr>, cwd: &Path) -> Option<PathBuf> {
    let given = Path::new(program);
    if program.is_empty() {
        return None;
    }
    if given.components().count() > 1 {
        let file = cwd.join(given);
        return runnable(&file).then_some(file);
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
        .map(|dir| cwd.join(dir).join(&name))
        .find(|candidate| runnable(candidate))
}

/// A regular file this process may execute: `access(X_OK)` asks the kernel for this user, which mode bits alone do not say.
fn runnable(path: &Path) -> bool {
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    #[cfg(unix)]
    {
        rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// The CLI every live Codex spawn runs. The first time each binary is resolved, its path and version are logged.
pub(crate) fn cli() -> OsString {
    let path_env = std::env::var_os("PATH");
    let cwd = std::env::current_dir().unwrap_or_default();
    let resolved = resolve(std::env::var_os("PPM_RS_CODEX_CLI"), path_env.as_deref(), &cwd);
    static SEEN: OnceLock<Mutex<HashSet<(OsString, Option<PathBuf>)>>> = OnceLock::new();
    let first = SEEN
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert((resolved.spawn.clone(), resolved.path.clone()));
    if first {
        let Resolved { spawn, path, source } = &resolved;
        match path.clone() {
            None => eprintln!("[codex] {} (from {source}) is not a file this server may run", spawn.to_string_lossy()),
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

// The resolver's tests run Unix scripts; Windows has no execute bit to test.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A script printing `codex-cli <tag>`, with the given mode bits.
    fn exe(dir: &Path, name: &str, tag: &str, mode: u32) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\necho codex-cli {tag}\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    #[test]
    fn the_override_wins_then_the_first_codex_on_path_this_user_may_run() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b, c, d) = (tmp.path().join("a"), tmp.path().join("b"), tmp.path().join("c"), tmp.path().join("d"));
        // `a`: no execute bit at all. `b`: execute bits for group and others only, so `mode & 0o111` is set but this
        // user (the owner) may not run it. `c` and `d`: runnable; `c` is what the spawn runs.
        exe(&a, "codex", "a", 0o644);
        exe(&b, "codex", "b", 0o611);
        let in_c = exe(&c, "codex", "c", 0o755);
        exe(&d, "codex", "d", 0o755);
        let path = std::env::join_paths([&a, &b, &c, &d]).unwrap();
        assert_eq!(
            resolve(None, Some(&path), tmp.path()),
            Resolved { spawn: in_c.clone().into(), path: Some(in_c.clone()), source: "PATH" }
        );

        // The override is taken over every `PATH` entry, by path or by name on `PATH`.
        let pinned = exe(&tmp.path().join("pinned"), "codex-latest", "pinned", 0o755);
        assert_eq!(
            resolve(Some(pinned.clone().into()), Some(&path), tmp.path()),
            Resolved { spawn: pinned.clone().into(), path: Some(pinned.clone()), source: "PPM_RS_CODEX_CLI" }
        );
        let by_name = resolve(Some("codex-latest".into()), Some(&std::env::join_paths([&a, &tmp.path().join("pinned")]).unwrap()), tmp.path());
        assert_eq!((by_name.spawn, by_name.source), (OsString::from(pinned.clone()), "PPM_RS_CODEX_CLI"));

        // Nothing runnable, no `PATH`, an override naming no file: spawned by name as before, resolved to nothing.
        assert_eq!(resolve(None, Some(&std::env::join_paths([&a, &b]).unwrap()), tmp.path()).path, None);
        assert_eq!(resolve(None, None, tmp.path()), Resolved { spawn: "codex".into(), path: None, source: "PATH" });
        let gone = tmp.path().join("gone");
        assert_eq!(resolve(Some(gone.clone().into()), Some(&path), tmp.path()), Resolved { spawn: gone.into(), path: None, source: "PPM_RS_CODEX_CLI" });
    }

    /// A relative override or `PATH` entry is taken from the server's directory, and what is spawned is that absolute file:
    /// run from another directory (as the app-server is, from the project), it is still the file the probe ran.
    #[test]
    fn a_relative_cli_resolves_once_from_the_server_directory_and_runs_the_same_file_from_any_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, project) = (tmp.path().join("server"), tmp.path().join("project"));
        let ours = exe(&server.join("bin"), "codex", "server", 0o755);
        exe(&project.join("bin"), "codex", "project", 0o755);
        for resolved in [
            resolve(None, Some(OsStr::new("bin")), &server),
            resolve(Some("./bin/codex".into()), Some(OsStr::new("/nonexistent")), &server),
        ] {
            assert_eq!(resolved.path.as_deref(), Some(server.join("bin").join("codex").as_path()));
            assert!(Path::new(&resolved.spawn).is_absolute(), "{resolved:?}");
            assert_eq!(std::fs::canonicalize(&resolved.spawn).unwrap(), std::fs::canonicalize(&ours).unwrap());
            assert_eq!(version(resolved.path.as_deref().unwrap()), "codex-cli server");
            let out = std::process::Command::new(&resolved.spawn).arg("--version").current_dir(&project).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "codex-cli server", "{resolved:?} spawned from the project");
        }
    }

    #[test]
    fn the_version_is_the_first_line_codex_prints() {
        let tmp = tempfile::tempdir().unwrap();
        let ok = exe(tmp.path(), "codex", "9.9.9", 0o755);
        assert_eq!(version(&ok), "codex-cli 9.9.9");
        let quiet = tmp.path().join("quiet");
        std::fs::write(&quiet, "#!/bin/sh\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&quiet, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(version(&quiet), "--version printed nothing");
    }
}
