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
/// skipped. On Windows a `.cmd`, as npm installs, is never run: the `codex.exe` behind it is. Nothing found is an error: the caller refuses to start Codex rather than spawn a bare name, which the OS
/// would look up again from the project's directory.
pub(crate) fn resolve(override_cli: Option<OsString>, path_env: Option<&OsStr>, cwd: Option<&Path>) -> Result<Resolved, String> {
    resolve_for(override_cli, path_env, cwd, cfg!(windows))
}

/// [`resolve`] with the platform's file-name rule as an argument, so the Windows rule is tested on every platform.
fn resolve_for(override_cli: Option<OsString>, path_env: Option<&OsStr>, cwd: Option<&Path>, windows: bool) -> Result<Resolved, String> {
    // Joined with the server's directory, a path must come out absolute. On Windows a drive-relative one (`D:tools\codex`)
    // does not: joining replaces the directory with it, and the OS would read it against that drive's current folder.
    let absolute = |p: &Path| -> Result<PathBuf, String> {
        if p.is_absolute() {
            return Ok(p.to_path_buf());
        }
        let cwd = cwd.ok_or_else(|| {
            format!("Codex CLI not resolved: {} is relative and this server's working directory cannot be read", p.display())
        })?;
        Some(cwd.join(p)).filter(|joined| joined.is_absolute()).ok_or_else(|| {
            format!("Codex CLI not resolved: {} is not an absolute path once taken from this server's directory", p.display())
        })
    };
    if let Some(given) = override_cli {
        let named = Path::new(&given);
        let found = if given.is_empty() {
            Found::Nothing
        } else if named.components().count() > 1 {
            look(&absolute(named)?, windows)
        } else {
            on_path(&given, path_env, &absolute, windows)?
        };
        let why = |what: String| format!("Codex CLI not found: PPM_RS_CODEX_CLI names {}, {what}", named.display());
        return match found {
            Found::Exe(path) => Ok(Resolved { path, source: "PPM_RS_CODEX_CLI" }),
            Found::Shim(shim) => Err(why(format!("and {}", empty_shim(&shim)))),
            Found::Nothing => Err(why("which is not a file this server may run".to_owned())),
        };
    }
    match on_path(OsStr::new("codex"), path_env, &absolute, windows)? {
        Found::Exe(path) => Ok(Resolved { path, source: "PATH" }),
        Found::Shim(shim) => Err(format!("Codex CLI not found: {}", empty_shim(&shim))),
        Found::Nothing => Err("Codex CLI not found: no `codex` on this server's PATH that it may run".to_owned()),
    }
}

/// What a name stands for.
enum Found {
    /// A file to run.
    Exe(PathBuf),
    /// Only a Windows script with no `codex.exe` behind it.
    Shim(PathBuf),
    Nothing,
}

fn empty_shim(shim: &Path) -> String {
    format!(
        "{} is a script with no codex.exe behind it. Reinstall Codex (`npm install -g @openai/codex`) or set PPM_RS_CODEX_CLI to a codex.exe",
        shim.display()
    )
}

/// What `path` stands for: the file the OS runs for it, or on Windows the `codex.exe` behind the script it names.
fn look(path: &Path, windows: bool) -> Found {
    let script = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    let shim = if windows && script(path) {
        path.to_path_buf()
    } else {
        let file = os_file(path, windows);
        if runnable(&file) {
            return Found::Exe(file);
        }
        if !windows || path.extension().is_some() {
            return Found::Nothing;
        }
        path.with_extension("cmd")
    };
    if !shim.is_file() {
        return Found::Nothing;
    }
    match behind_shim(&shim) {
        Some(exe) => Found::Exe(exe),
        None => Found::Shim(shim),
    }
}

/// The `codex.exe` of the npm package a shim belongs to: a global install keeps the shim beside `node_modules`, a local
/// one in `node_modules/.bin`. This machine's architecture first; Windows on ARM also runs x64 programs, and its Node may
/// be either.
fn behind_shim(shim: &Path) -> Option<PathBuf> {
    let dir = shim.parent()?;
    let modules = if dir.file_name().is_some_and(|n| n == ".bin") { dir.parent()?.to_path_buf() } else { dir.join("node_modules") };
    let package = modules.join("@openai/codex");
    let arches = if cfg!(target_arch = "aarch64") { ["arm64", "x64"] } else { ["x64", "arm64"] };
    arches.into_iter().find_map(|arch| super::managed::vendor_binary(&package, "win32", arch)).filter(|exe| runnable(exe))
}

/// The file the OS runs for `path`: on Windows a name with no extension is its `.exe`, which is what `Command` appends,
/// for a name looked up on `PATH` and for a path with a directory alike.
fn os_file(path: &Path, windows: bool) -> PathBuf {
    if windows && path.extension().is_none() {
        let mut file = path.as_os_str().to_owned();
        file.push(".exe");
        file.into()
    } else {
        path.to_path_buf()
    }
}

/// The first `PATH` entry where `name` stands for a file to run (by [`look`]'s rule), as an absolute path. A script with
/// nothing behind it does not stop the search: it is the answer only when no later entry has a file.
fn on_path(
    name: &OsStr,
    path_env: Option<&OsStr>,
    absolute: &dyn Fn(&Path) -> Result<PathBuf, String>,
    windows: bool,
) -> Result<Found, String> {
    let mut empty = Found::Nothing;
    for dir in std::env::split_paths(path_env.unwrap_or_default()).filter(|dir| !dir.as_os_str().is_empty()) {
        match look(&absolute(&dir)?.join(name), windows) {
            Found::Exe(file) => return Ok(Found::Exe(file)),
            Found::Shim(shim) if matches!(empty, Found::Nothing) => empty = Found::Shim(shim),
            _ => {}
        }
    }
    Ok(empty)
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
                std::thread::spawn(move || log_info!("codex", "runs {} (from {source}): {}", path.display(), version(&path)));
            }
            Ok(path.into_os_string())
        }
        Err(why) => {
            if first {
                log_info!("codex", "{why}");
            }
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, why))
        }
    }
}

/// `<path> --version`'s first line, or why there is none. Bounded at 10 s.
pub(crate) fn version(path: &Path) -> String {
    let mut command = std::process::Command::new(path);
    let child = crate::hidden_spawn::hide(&mut command)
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
        crate::test_fakes::write_fake_mode(&p, &format!("#!/bin/sh\ntouch '{}'\necho codex-cli {tag}\n", marker.display()), mode);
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

    /// Windows' rule, checked here with `windows: true`: a name with no extension runs as its `.exe`, whether it comes with a
    /// directory or from `PATH`. And a path that joining with the server's directory leaves relative is refused.
    #[test]
    fn the_windows_exe_rule_holds_for_a_path_and_a_name_and_a_join_must_come_out_absolute() {
        let tmp = tempfile::tempdir().unwrap();
        let tools = tmp.path().join("tools");
        let exe_file = exe(&tools, "codex.exe", "win", 0o755);
        let cwd = Some(tmp.path());
        let pinned = Ok(Resolved { path: exe_file.clone(), source: "PPM_RS_CODEX_CLI" });
        assert_eq!(resolve_for(Some(tools.join("codex").into()), None, cwd, true), pinned);
        assert_eq!(resolve_for(Some("./tools/codex".into()), None, cwd, true), pinned);
        assert_eq!(resolve_for(Some(tools.join("codex.exe").into()), None, cwd, true), pinned);
        assert_eq!(resolve_for(None, Some(tools.as_os_str()), cwd, true), Ok(Resolved { path: exe_file, source: "PATH" }));
        // Without the Windows rule only the name as given counts: there is no `codex` in `tools`.
        assert!(resolve_for(Some(tools.join("codex").into()), None, cwd, false).is_err());
        assert!(resolve_for(None, Some(tools.as_os_str()), cwd, false).is_err());

        // A server directory that is itself relative stands in for a join that stays relative (Windows' `D:tools`).
        let relative = resolve_for(Some("./tools/codex".into()), None, Some(Path::new("server")), true).unwrap_err();
        assert!(relative.contains("not an absolute path"), "{relative}");
        assert!(resolve_for(None, Some(OsStr::new("tools")), Some(Path::new("server")), false).is_err());
    }

    #[test]
    fn the_version_is_the_first_line_codex_prints() {
        let tmp = tempfile::tempdir().unwrap();
        let ok = exe(tmp.path(), "codex", "9.9.9", 0o755);
        assert_eq!(version(&ok), "codex-cli 9.9.9");
        let quiet = tmp.path().join("quiet");
        crate::test_fakes::write_fake(&quiet, "#!/bin/sh\nexit 0\n");
        assert_eq!(version(&quiet), "--version printed nothing");
    }

    /// Windows: an npm install puts `codex.cmd` on `PATH`; the `codex.exe` behind it is run, in each layout npm uses.
    #[test]
    fn an_npm_shim_on_windows_resolves_to_the_codex_exe_behind_it() {
        let tmp = tempfile::tempdir().unwrap();
        let x64 = "vendor/x86_64-pc-windows-msvc/bin";
        let arm = "vendor/aarch64-pc-windows-msvc/bin";
        let find = |dir: &Path| resolve_for(None, Some(dir.as_os_str()), Some(tmp.path()), true);
        let found = |path: PathBuf| Ok(Resolved { path, source: "PATH" });
        // The shim's folder, the folder on `PATH`, and where the exe sits under the former's `node_modules`.
        let install = |name: &str, shim_dir: &str, exe_in: &str| {
            let shim = exe(&tmp.path().join(name).join(shim_dir), "codex.cmd", "shim", 0o755);
            let behind = exe(&tmp.path().join(name).join("node_modules/@openai").join(exe_in), "codex.exe", "behind", 0o755);
            (shim.parent().unwrap().to_path_buf(), behind)
        };
        for (name, shim_dir, exe_in) in [
            ("global-nested", "", format!("codex/node_modules/@openai/codex-win32-x64/{x64}")),
            ("global-arm64", "", format!("codex/node_modules/@openai/codex-win32-arm64/{arm}")),
            ("global-hoisted", "", format!("codex-win32-x64/{x64}")),
            ("global-vendored", "", format!("codex/{x64}")),
            ("local-bin", "node_modules/.bin", format!("codex-win32-x64/{x64}")),
        ] {
            let (dir, behind) = install(name, shim_dir, &exe_in);
            assert_eq!(find(&dir), found(behind), "{name}");
        }
        // A `codex.exe` beside the shim is what Windows itself would run.
        let (dir, _) = install("both", "", &format!("codex-win32-x64/{x64}"));
        let beside = exe(&dir, "codex.exe", "beside", 0o755);
        assert_eq!(find(&dir), found(beside));
        // Elsewhere a `.cmd` is nothing.
        let (dir, _) = install("unix", "", &format!("codex-win32-x64/{x64}"));
        assert!(resolve_for(None, Some(dir.as_os_str()), Some(tmp.path()), false).is_err());
    }

    /// A shim with no exe behind it is never run: a later `PATH` entry is still taken, else the error names the shim.
    #[test]
    fn a_shim_with_no_exe_behind_it_is_never_run() {
        let tmp = tempfile::tempdir().unwrap();
        let (broken, good) = (tmp.path().join("broken"), tmp.path().join("good"));
        let shim = exe(&broken, "codex.cmd", "shim", 0o755);
        let real = exe(&good, "codex.exe", "real", 0o755);
        let cwd = Some(tmp.path());
        let both = std::env::join_paths([&broken, &good]).unwrap();
        assert_eq!(resolve_for(None, Some(&both), cwd, true), Ok(Resolved { path: real, source: "PATH" }));
        let why = resolve_for(None, Some(broken.as_os_str()), cwd, true).unwrap_err();
        assert!(why.contains("codex.cmd") && why.contains("no codex.exe behind it"), "{why}");
        // The override, by path (either script kind, any case) or by name.
        let bat = exe(&broken, "other.BAT", "bat", 0o755);
        for given in [shim.clone().into_os_string(), bat.into_os_string(), broken.join("codex").into_os_string(), "codex".into()] {
            let why = resolve_for(Some(given.clone()), Some(broken.as_os_str()), cwd, true).unwrap_err();
            assert!(why.contains("PPM_RS_CODEX_CLI") && why.contains("no codex.exe behind it"), "{given:?}: {why}");
        }
        let behind = exe(&broken.join("node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin"), "codex.exe", "behind", 0o755);
        for given in [shim.into_os_string(), "codex".into()] {
            let got = resolve_for(Some(given), Some(broken.as_os_str()), cwd, true);
            assert_eq!(got, Ok(Resolved { path: behind.clone(), source: "PPM_RS_CODEX_CLI" }));
        }
    }
}

// The two Windows forms on Windows itself: `C:\tools\codex` with only `codex.exe` on disk, and a drive-relative path.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn a_directory_override_without_exe_runs_its_exe_and_a_drive_relative_path_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("codex.exe");
        std::fs::write(&file, b"MZ").unwrap();
        let cwd = Some(tmp.path());
        assert_eq!(resolve(Some(tmp.path().join("codex").into()), None, cwd), Ok(Resolved { path: file.clone(), source: "PPM_RS_CODEX_CLI" }));
        assert_eq!(resolve(None, Some(tmp.path().as_os_str()), cwd), Ok(Resolved { path: file, source: "PATH" }));
        for drive_relative in [r"D:tools\codex.exe", r"D:tools\codex"] {
            let refused = resolve(Some(drive_relative.into()), None, cwd).unwrap_err();
            assert!(refused.contains("not an absolute path"), "{drive_relative}: {refused}");
        }
        let refused = resolve(None, Some(OsStr::new("D:tools")), cwd).unwrap_err();
        assert!(refused.contains("not an absolute path"), "{refused}");
    }
}
