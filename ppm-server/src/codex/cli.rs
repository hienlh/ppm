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

/// The file a Codex spawn runs.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// Absolute, so the spawn runs the very file the log names whatever directory the app-server is started in.
    pub path: PathBuf,
    /// `PPM_RS_CODEX_CLI` or `PATH`.
    pub source: &'static str,
}

/// The order: `$PPM_RS_CODEX_CLI` when set, else `codex` looked up on `path_env`. Anything relative (an override like
/// `./bin/codex`, a `PATH` entry like `bin`) is taken from `cwd`, the server's own directory, never the project the
/// app-server is started in; with no `cwd` (it could not be read) a relative one is an error. Empty `PATH` entries are
/// skipped. Nothing found is an error: the caller refuses to start Codex rather than spawn a bare name, which the OS
/// would look up again from the project's directory.
pub(crate) fn resolve(override_cli: Option<OsString>, path_env: Option<&OsStr>, cwd: Option<&Path>) -> Result<Resolved, String> {
    let absolute = |p: &Path| -> Result<PathBuf, String> {
        if p.is_absolute() {
            return Ok(p.to_path_buf());
        }
        cwd.map(|cwd| cwd.join(p)).ok_or_else(|| {
            format!("Codex CLI not resolved: {} is relative and this server's working directory cannot be read", p.display())
        })
    };
    if let Some(given) = override_cli {
        let named = Path::new(&given);
        let found = if given.is_empty() {
            None
        } else if named.components().count() > 1 {
            Some(absolute(named)?).filter(|file| runnable(file))
        } else {
            on_path(&given, path_env, &absolute)?
        };
        return found.map(|path| Resolved { path, source: "PPM_RS_CODEX_CLI" }).ok_or_else(|| {
            format!("Codex CLI not found: PPM_RS_CODEX_CLI names {}, which is not a file this server may run", named.display())
        });
    }
    on_path(OsStr::new("codex"), path_env, &absolute)?
        .map(|path| Resolved { path, source: "PATH" })
        .ok_or_else(|| "Codex CLI not found: no `codex` on this server's PATH that it may run".to_owned())
}

/// The first `PATH` entry holding `name` as a file this process may execute (Windows: with `.exe`, which is all
/// `Command` appends), as an absolute path.
fn on_path(name: &OsStr, path_env: Option<&OsStr>, absolute: &dyn Fn(&Path) -> Result<PathBuf, String>) -> Result<Option<PathBuf>, String> {
    let name = if cfg!(windows) && Path::new(name).extension().is_none() {
        let mut n = name.to_owned();
        n.push(".exe");
        n
    } else {
        name.to_owned()
    };
    for dir in std::env::split_paths(path_env.unwrap_or_default()).filter(|dir| !dir.as_os_str().is_empty()) {
        let candidate = absolute(&dir)?.join(&name);
        if runnable(&candidate) {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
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

/// The CLI every live Codex spawn runs, from the server's environment and directory. The first time each answer is seen
/// it is logged: the binary's path and version, or why there is none.
pub(crate) fn cli() -> std::io::Result<OsString> {
    let cwd = std::env::current_dir().ok();
    cli_from(std::env::var_os("PPM_RS_CODEX_CLI"), std::env::var_os("PATH").as_deref(), cwd.as_deref())
}

fn cli_from(override_cli: Option<OsString>, path_env: Option<&OsStr>, cwd: Option<&Path>) -> std::io::Result<OsString> {
    let resolved = resolve(override_cli, path_env, cwd);
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let first = SEEN.get_or_init(Default::default).lock().unwrap().insert(format!("{resolved:?}"));
    match resolved {
        Ok(Resolved { path, source }) => {
            if first {
                let path = path.clone();
                // Off the caller's thread: a version that hangs must not hold up the chat that is starting.
                std::thread::spawn(move || eprintln!("[codex] runs {} (from {source}): {}", path.display(), version(&path)));
            }
            Ok(path.into_os_string())
        }
        Err(why) => {
            if first {
                eprintln!("[codex] {why}");
            }
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, why))
        }
    }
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

    /// A script printing `codex-cli <tag>` (and leaving `<dir>/ran-<tag>` behind), with the given mode bits.
    fn exe(dir: &Path, name: &str, tag: &str, mode: u32) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        let marker = dir.join(format!("ran-{tag}"));
        std::fs::write(&p, format!("#!/bin/sh\ntouch '{}'\necho codex-cli {tag}\n", marker.display())).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    #[test]
    fn the_override_wins_then_the_first_codex_on_path_this_user_may_run() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b, c, d) = (tmp.path().join("a"), tmp.path().join("b"), tmp.path().join("c"), tmp.path().join("d"));
        // `a`: no execute bit at all. `c` and `d`: runnable; `c` is what the spawn runs.
        exe(&a, "codex", "a", 0o644);
        let in_c = exe(&c, "codex", "c", 0o755);
        exe(&d, "codex", "d", 0o755);
        let cwd = Some(tmp.path());
        let path = std::env::join_paths([&a, &c, &d]).unwrap();
        assert_eq!(resolve(None, Some(&path), cwd), Ok(Resolved { path: in_c.clone(), source: "PATH" }));
        // `b`: execute bits for group and others only, so `mode & 0o111` is set but its owner may not run it. Root may
        // run anything with an execute bit (access(X_OK) says so too), so the case only holds for another user.
        if !rustix::process::geteuid().is_root() {
            exe(&b, "codex", "b", 0o611);
            let path = std::env::join_paths([&a, &b, &c]).unwrap();
            assert_eq!(resolve(None, Some(&path), cwd), Ok(Resolved { path: in_c.clone(), source: "PATH" }));
        }

        // The override is taken over every `PATH` entry, by path or by name on `PATH`.
        let pinned = exe(&tmp.path().join("pinned"), "codex-latest", "pinned", 0o755);
        assert_eq!(resolve(Some(pinned.clone().into()), Some(&path), cwd), Ok(Resolved { path: pinned.clone(), source: "PPM_RS_CODEX_CLI" }));
        let on_path = std::env::join_paths([&a, &tmp.path().join("pinned")]).unwrap();
        assert_eq!(resolve(Some("codex-latest".into()), Some(&on_path), cwd), Ok(Resolved { path: pinned, source: "PPM_RS_CODEX_CLI" }));

        // Nothing runnable, no `PATH`, an override naming no file or nothing: an error naming what was looked for.
        assert!(resolve(None, Some(&std::env::join_paths([&a]).unwrap()), cwd).unwrap_err().contains("no `codex` on this server's PATH"));
        assert!(resolve(None, None, cwd).is_err());
        let gone = resolve(Some(tmp.path().join("gone").into()), Some(&path), cwd).unwrap_err();
        assert!(gone.contains("PPM_RS_CODEX_CLI names") && gone.contains("gone"), "{gone}");
        assert!(resolve(Some(OsString::new()), Some(&path), cwd).is_err());
    }

    /// A relative override or `PATH` entry is taken from the server's directory, and what is spawned is that absolute file:
    /// run from another directory (as the app-server is, from the project), it is still the file the probe ran.
    #[test]
    fn a_relative_cli_resolves_once_from_the_server_directory_and_runs_the_same_file_from_any_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, project) = (tmp.path().join("server"), tmp.path().join("project"));
        let ours = exe(&server.join("bin"), "codex", "server", 0o755);
        exe(&project.join("bin"), "codex", "project", 0o755);
        for spawn in [
            cli_from(None, Some(OsStr::new("bin")), Some(&server)).unwrap(),
            cli_from(Some("./bin/codex".into()), Some(OsStr::new("/nonexistent")), Some(&server)).unwrap(),
        ] {
            assert!(Path::new(&spawn).is_absolute(), "{spawn:?}");
            assert_eq!(std::fs::canonicalize(&spawn).unwrap(), std::fs::canonicalize(&ours).unwrap());
            let out = std::process::Command::new(&spawn).arg("--version").current_dir(&project).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "codex-cli server", "{spawn:?} spawned from the project");
        }
        assert!(!project.join("bin/ran-project").exists());
    }

    /// The server has no CLI it may run, the project has `bin/codex`: nothing starts. The resolver answers an error, and the
    /// empty name a caller then holds is refused by the spawn itself, so the project's file never runs.
    #[tokio::test]
    async fn with_no_cli_on_the_server_a_projects_codex_is_never_started() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, project) = (tmp.path().join("server"), tmp.path().join("project"));
        std::fs::create_dir_all(&server).unwrap();
        exe(&project.join("bin"), "codex", "project", 0o755);
        for (given, path) in [(None, "bin"), (Some("./bin/codex"), "/nonexistent"), (Some("codex"), "bin")] {
            let refused = cli_from(given.map(OsString::from), Some(OsStr::new(path)), Some(&server)).unwrap_err();
            assert_eq!(refused.kind(), std::io::ErrorKind::NotFound, "{given:?} {path}: {refused}");
            assert!(refused.to_string().starts_with("Codex CLI not found"), "{refused}");
        }
        // A relative one with no readable working directory is an error too, never a guess.
        let unread = resolve(None, Some(OsStr::new("bin")), None).unwrap_err();
        assert!(unread.contains("working directory cannot be read"), "{unread}");
        // What a caller holds after a refusal (`unwrap_or_default`), spawned in the project's directory: refused.
        let empty = crate::codex::Client::open_with_cli(OsStr::new(""), &project, None, None, None, None, None, None).await;
        assert_eq!(empty.err().map(|e| e.kind()), Some(std::io::ErrorKind::NotFound));
        assert!(!project.join("bin/ran-project").exists(), "the project's codex ran");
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
