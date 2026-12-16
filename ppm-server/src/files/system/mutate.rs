use super::*;
use std::{
    process::{Command, Stdio},
    thread,
    time::Duration,
};

pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/fs/mkdir", post(mkdir))
        .route("/api/fs/touch", post(touch))
        .route("/api/fs/rename", post(rename))
        .route("/api/fs/copy", post(copy))
        .route("/api/fs/move", post(move_entry))
        .route("/api/fs/delete", axum::routing::delete(remove))
        .route("/api/fs/rmdir", axum::routing::delete(remove))
}
fn writable(path: &FsPath) -> Result<(), Failure> {
    let home = resolve("~")?;
    if path.parent().is_none()
        || (crate::storage::platform_win::path_starts_with(path, &home)
            && crate::storage::platform_win::path_starts_with(&home, path))
    {
        return Err(Failure(
            StatusCode::FORBIDDEN,
            format!("Refusing to modify a protected path: {}", path.display()),
        ));
    }
    Ok(())
}
fn new_parent(root: &Project, path: &FsPath) -> Result<(), Failure> {
    root.directory(
        &path
            .parent()
            .ok_or_else(|| bad("Missing parent directory"))?
            .to_string_lossy(),
    )?;
    Ok(())
}
fn collision(e: Failure, dst: &FsPath) -> Failure {
    if e.1.starts_with("Already exists:") {
        Failure(
            StatusCode::CONFLICT,
            format!("Already exists: {}", dst.display()),
        )
    } else {
        e
    }
}
fn run_command(command: &mut Command, timeout: Duration) -> Result<(), String> {
    // The Windows trash command is `powershell.exe`, and `git init` a console program too.
    let mut child = crate::platform::hide_console(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("exit code {}", status.code().unwrap_or(-1)))
                }
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(result
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "timed out".into()));
            }
        }
    }
}
async fn create(s: Server, v: Value, dir: bool) -> Response {
    let Some(input) = v["path"].as_str().filter(|s| !s.is_empty()) else {
        return bad("path is required").into_response();
    };
    let git = dir && v["gitInit"] != false;
    with_path(s, input.to_owned(), move |root, path| {
        writable(path)?;
        new_parent(root, path)?;
        root.create(&path.to_string_lossy(), dir)
            .map_err(|e| collision(e, path))?;
        if git {
            let handle = root.directory(&path.to_string_lossy())?;
            run_command(
                Command::new("git")
                    .arg("init")
                    .current_dir(descriptor_path(&handle)),
                Duration::from_secs(5),
            )
            .map_err(|e| bad(format!("git init failed: {e}")))?;
        }
        let mut data = json!({"path":path});
        if dir {
            data["gitInitialized"] = git.into();
        }
        Ok((StatusCode::CREATED, api::ok(data)).into_response())
    })
    .await
    .unwrap_or_else(failure)
}
async fn mkdir(State(s): State<Server>, Body(v, _): Body<Value, crate::body::FsCaught500>) -> Response {
    create(s, v, true).await
}
async fn touch(State(s): State<Server>, Body(v, _): Body<Value, crate::body::FsCaught500>) -> Response {
    create(s, v, false).await
}

async fn rename(State(s): State<Server>, Body(v, _): Body<Value, crate::body::FsCaught500>) -> Response {
    let (Some(input), Some(name)) = (
        v["path"].as_str().filter(|s| !s.is_empty()),
        v["newName"].as_str().filter(|s| !s.is_empty()),
    ) else {
        return bad("path and newName are required").into_response();
    };
    if name.contains(['/', '\\']) || matches!(name, "." | "..") {
        return failure(bad("newName must be a bare file name"));
    }
    let name = name.to_owned();
    with_path(s, input.to_owned(), move |root, src| {
        writable(src)?;
        let dst = src.with_file_name(name);
        root.rename(&src.to_string_lossy(), &dst.to_string_lossy())
            .map_err(|e| collision(e, &dst))?;
        Ok(api::ok(json!({"from":src,"to":dst})).into_response())
    })
    .await
    .unwrap_or_else(failure)
}
async fn copy(State(s): State<Server>, Body(v, _): Body<Value, crate::body::FsCaught500>) -> Response {
    transfer(s, v, false).await
}
async fn move_entry(State(s): State<Server>, Body(v, _): Body<Value, crate::body::FsCaught500>) -> Response {
    transfer(s, v, true).await
}
async fn transfer(s: Server, v: Value, moving: bool) -> Response {
    let (Some(input), Some(dst)) = (
        v["source"].as_str().filter(|s| !s.is_empty()),
        v["destination"].as_str().filter(|s| !s.is_empty()),
    ) else {
        return bad("source and destination are required").into_response();
    };
    let dst = match resolve(dst) {
        Ok(p) => p,
        Err(e) => return failure(e),
    };
    with_path(s, input.to_owned(), move |root, src| {
        let from = src.to_string_lossy();
        let to = dst.to_string_lossy();
        new_parent(root, &dst)?;
        let mut data = json!({"source":src,"destination":dst});
        if moving {
            writable(src)?;
            let mut cross = false;
            let mut removed = true;
            match root.rename(&from, &to) {
                Ok(()) => (),
                Err(e) if e.1.contains("os error 18") => {
                    cross = true;
                    root.copy(&from, &to).map_err(|e| collision(e, &dst))?;
                    removed = root.remove(&from).is_ok();
                }
                Err(e) => return Err(collision(e, &dst)),
            }
            data["crossDevice"] = cross.into();
            data["sourceRemoved"] = removed.into();
        } else {
            root.copy(&from, &to).map_err(|e| collision(e, &dst))?;
        }
        Ok(api::ok(data).into_response())
    })
    .await
    .unwrap_or_else(failure)
}
const WINDOWS_TRASH_PATH_ENV: &str = "PPM_TRASH_PATH";
const WINDOWS_TRASH_FILE_SCRIPT: &str = "Add-Type -AssemblyName Microsoft.VisualBasic; [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($env:PPM_TRASH_PATH,'OnlyErrorDialogs','SendToRecycleBin')";
const WINDOWS_TRASH_DIR_SCRIPT: &str = "Add-Type -AssemblyName Microsoft.VisualBasic; [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($env:PPM_TRASH_PATH,'OnlyErrorDialogs','SendToRecycleBin')";

struct TrashCommand {
    program: PathBuf,
    args: Vec<std::ffi::OsString>,
    env: Vec<(&'static str, std::ffi::OsString)>,
}

fn osa_literal(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn no_trash(reason: impl Into<String>) -> Failure {
    Failure(
        StatusCode::CONFLICT,
        format!("No OS trash backend available: {}", reason.into()),
    )
}

fn current_trash_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

fn is_directory_target(path: &FsPath) -> Result<bool, Failure> {
    let link = std::fs::symlink_metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Failure(StatusCode::NOT_FOUND, format!("Not found: {}", path.display()))
        } else {
            bad(e.to_string())
        }
    })?;
    if !link.file_type().is_symlink() {
        return Ok(link.is_dir());
    }
    Ok(std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false))
}

fn trash_command_for<F>(
    platform: &str,
    path: &FsPath,
    is_dir: bool,
    mut which: F,
) -> Result<TrashCommand, Failure>
where
    F: FnMut(&str) -> Option<PathBuf>,
{
    match platform {
        "win32" => {
            let shell = which("powershell")
                .or_else(|| which("pwsh"))
                .ok_or_else(|| no_trash("powershell not found on PATH"))?;
            let script = if is_dir {
                WINDOWS_TRASH_DIR_SCRIPT
            } else {
                WINDOWS_TRASH_FILE_SCRIPT
            };
            Ok(TrashCommand {
                program: shell,
                args: vec![
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-Command".into(),
                    script.into(),
                ],
                env: vec![(WINDOWS_TRASH_PATH_ENV, path.as_os_str().to_owned())],
            })
        }
        "darwin" => {
            if let Some(trash) = which("trash") {
                return Ok(TrashCommand {
                    program: trash,
                    args: vec![path.as_os_str().to_owned()],
                    env: Vec::new(),
                });
            }
            let osascript = which("osascript")
                .ok_or_else(|| no_trash("neither trash nor osascript found on PATH"))?;
            let script = format!(
                "tell application \"Finder\" to delete POSIX file {}",
                osa_literal(&path.to_string_lossy())
            );
            Ok(TrashCommand {
                program: osascript,
                args: vec!["-e".into(), script.into()],
                env: Vec::new(),
            })
        }
        _ => {
            if let Some(gio) = which("gio") {
                return Ok(TrashCommand {
                    program: gio,
                    args: vec!["trash".into(), path.as_os_str().to_owned()],
                    env: Vec::new(),
                });
            }
            if let Some(trash_put) = which("trash-put") {
                return Ok(TrashCommand {
                    program: trash_put,
                    args: vec![path.as_os_str().to_owned()],
                    env: Vec::new(),
                });
            }
            Err(no_trash("neither gio nor trash-put found on PATH"))
        }
    }
}

fn build_trash_command<F>(
    platform: &str,
    path: &FsPath,
    is_dir: bool,
    which: F,
) -> Result<Command, Failure>
where
    F: FnMut(&str) -> Option<PathBuf>,
{
    let trash = trash_command_for(platform, path, is_dir, which)?;
    let mut command = Command::new(trash.program);
    command.args(trash.args);
    for (key, value) in trash.env {
        command.env(key, value);
    }
    Ok(command)
}

async fn remove(State(s): State<Server>, body: axum::body::Bytes) -> Response {
    // A DELETE without a body is a client mistake, not a server error: the reference reads the
    // body with `.catch(() => ({}))`, so no body, no content type and malformed JSON all answer
    // "path is required".
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let Some(input) = v["path"].as_str().filter(|s| !s.is_empty()) else {
        return bad("path is required").into_response();
    };
    let permanent = v["permanent"] == true;
    with_path(s, input.to_owned(), move |root, path| {
        writable(path)?;
        if permanent {
            root.remove(&path.to_string_lossy())?;
        } else {
            let relative = root.relative(&path.to_string_lossy())?;
            root.check_tree(&relative)?;
            let is_dir = is_directory_target(path)?;
            let mut command = build_trash_command(
                current_trash_platform(),
                path,
                is_dir,
                |name| crate::storage::platform_win::which_in_path(name, None),
            )?;
            run_command(&mut command, Duration::from_secs(10)).map_err(no_trash)?;
        }
        Ok(
            api::ok(json!({"removed":path,"trashed":!permanent,"permanent":permanent}))
                .into_response(),
        )
    })
    .await
    .unwrap_or_else(failure)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_trash_command_passes_path_via_env_for_straight_and_curly_apostrophes() {
        let lookup = |name: &str| match name {
            "powershell" => Some(PathBuf::from("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe")),
            _ => None,
        };
        for file_path in [
            "C:\\Users\\O'Brien\\notes.txt",
            "C:\\Users\\O\u{2019}Brien\\notes.txt",
            "C:\\Users\\\u{2018}quoted\u{2019}\\\u{201A}low\u{201B}high.txt",
        ] {
            let cmd = build_trash_command("win32", FsPath::new(file_path), false, lookup).unwrap();
            assert_eq!(
                cmd.get_program(),
                std::ffi::OsStr::new("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe")
            );
            let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
            assert_eq!(args.len(), 4);
            assert_eq!(args[0], "-NoProfile");
            assert_eq!(args[1], "-NonInteractive");
            assert_eq!(args[2], "-Command");
            let script = args[3].to_string_lossy();
            assert_eq!(script, WINDOWS_TRASH_FILE_SCRIPT);
            assert!(!script.contains(file_path));
            assert!(!script.contains('"'));
            let envs: Vec<(&std::ffi::OsStr, Option<&std::ffi::OsStr>)> = cmd.get_envs().collect();
            assert_eq!(
                envs,
                vec![(
                    std::ffi::OsStr::new(WINDOWS_TRASH_PATH_ENV),
                    Some(std::ffi::OsStr::new(file_path)),
                )]
            );
        }

        // Directories (including curly apostrophe names) use DeleteDirectory with constant script
        // and fall back to pwsh when powershell is absent.
        let pwsh_only = |name: &str| {
            (name == "pwsh").then(|| PathBuf::from("C:\\Program Files\\PowerShell\\7\\pwsh.exe"))
        };
        for dir_path in [
            "C:\\work\\O'Brien's dir",
            "C:\\work\\O\u{2019}Brien\u{2019}s dir",
            "C:\\work\\\u{2018}O\u{201A}Brien\u{201B}s dir",
        ] {
            let cmd = build_trash_command("win32", FsPath::new(dir_path), true, pwsh_only).unwrap();
            assert_eq!(
                cmd.get_program(),
                std::ffi::OsStr::new("C:\\Program Files\\PowerShell\\7\\pwsh.exe")
            );
            let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
            let script = args[3].to_string_lossy();
            assert_eq!(script, WINDOWS_TRASH_DIR_SCRIPT);
            assert!(!script.contains(dir_path));
            assert!(!script.contains('"'));
            let envs: Vec<(&std::ffi::OsStr, Option<&std::ffi::OsStr>)> = cmd.get_envs().collect();
            assert_eq!(
                envs,
                vec![(
                    std::ffi::OsStr::new(WINDOWS_TRASH_PATH_ENV),
                    Some(std::ffi::OsStr::new(dir_path)),
                )]
            );
        }

        // Missing powershell and pwsh surfaces 409 NO_TRASH.
        let err = match build_trash_command("win32", FsPath::new("C:\\work\\a.txt"), false, |_| None) {
            Ok(_) => panic!("expected NO_TRASH error when powershell and pwsh are absent"),
            Err(err) => err,
        };
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert_eq!(err.1, "No OS trash backend available: powershell not found on PATH");
    }

    #[test]
    fn posix_trash_commands_match_platform_defaults() {
        let gio = build_trash_command(
            "linux",
            FsPath::new("/tmp/a.txt"),
            false,
            |n| (n == "gio").then(|| PathBuf::from("/usr/bin/gio")),
        )
        .unwrap();
        assert_eq!(gio.get_program(), std::ffi::OsStr::new("/usr/bin/gio"));
        assert_eq!(
            gio.get_args().collect::<Vec<_>>(),
            vec![std::ffi::OsStr::new("trash"), std::ffi::OsStr::new("/tmp/a.txt")]
        );
        assert_eq!(gio.get_envs().count(), 0);

        let osa = build_trash_command(
            "darwin",
            FsPath::new("/tmp/a\"b.txt"),
            false,
            |n| (n == "osascript").then(|| PathBuf::from("/usr/bin/osascript")),
        )
        .unwrap();
        assert_eq!(osa.get_program(), std::ffi::OsStr::new("/usr/bin/osascript"));
        let args: Vec<&std::ffi::OsStr> = osa.get_args().collect();
        assert_eq!(args[0], "-e");
        assert_eq!(
            args[1].to_string_lossy(),
            "tell application \"Finder\" to delete POSIX file \"/tmp/a\\\"b.txt\""
        );
        assert_eq!(osa.get_envs().count(), 0);
    }
}
