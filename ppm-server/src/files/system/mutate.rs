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
    let mut child = command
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
fn ps_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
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
) -> Result<(PathBuf, Vec<std::ffi::OsString>), Failure>
where
    F: FnMut(&str) -> Option<PathBuf>,
{
    match platform {
        "win32" => {
            let shell = which("powershell")
                .or_else(|| which("pwsh"))
                .ok_or_else(|| no_trash("powershell not found on PATH"))?;
            let method = if is_dir {
                "DeleteDirectory"
            } else {
                "DeleteFile"
            };
            let script = format!(
                "Add-Type -AssemblyName Microsoft.VisualBasic; [Microsoft.VisualBasic.FileIO.FileSystem]::{method}({},'OnlyErrorDialogs','SendToRecycleBin')",
                ps_literal(&path.to_string_lossy())
            );
            Ok((
                shell,
                vec![
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-Command".into(),
                    script.into(),
                ],
            ))
        }
        "darwin" => {
            if let Some(trash) = which("trash") {
                return Ok((trash, vec![path.as_os_str().to_owned()]));
            }
            let osascript = which("osascript")
                .ok_or_else(|| no_trash("neither trash nor osascript found on PATH"))?;
            let script = format!(
                "tell application \"Finder\" to delete POSIX file {}",
                osa_literal(&path.to_string_lossy())
            );
            Ok((osascript, vec!["-e".into(), script.into()]))
        }
        _ => {
            if let Some(gio) = which("gio") {
                return Ok((gio, vec!["trash".into(), path.as_os_str().to_owned()]));
            }
            if let Some(trash_put) = which("trash-put") {
                return Ok((trash_put, vec![path.as_os_str().to_owned()]));
            }
            Err(no_trash("neither gio nor trash-put found on PATH"))
        }
    }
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
            let (program, args) = trash_command_for(
                current_trash_platform(),
                path,
                is_dir,
                |name| crate::storage::platform_win::which_in_path(name, None),
            )?;
            let mut command = Command::new(program);
            command.args(args);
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
    fn windows_trash_command_uses_visual_basic_recycle_bin_and_escapes_quotes() {
        let lookup = |name: &str| match name {
            "powershell" => Some(PathBuf::from("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe")),
            _ => None,
        };
        let (prog, args) = trash_command_for(
            "win32",
            FsPath::new("C:\\Users\\O'Brien\\notes.txt"),
            false,
            lookup,
        )
        .unwrap();
        assert_eq!(prog, PathBuf::from("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"));
        assert_eq!(args[0], "-NoProfile");
        assert_eq!(args[1], "-NonInteractive");
        assert_eq!(args[2], "-Command");
        assert_eq!(
            args[3].to_string_lossy(),
            "Add-Type -AssemblyName Microsoft.VisualBasic; [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile('C:\\Users\\O''Brien\\notes.txt','OnlyErrorDialogs','SendToRecycleBin')"
        );

        // Directories use DeleteDirectory and fall back to pwsh when powershell is absent.
        let pwsh_only = |name: &str| (name == "pwsh").then(|| PathBuf::from("C:\\Program Files\\PowerShell\\7\\pwsh.exe"));
        let (pwsh, dir_args) = trash_command_for(
            "win32",
            FsPath::new("C:\\work\\dir"),
            true,
            pwsh_only,
        )
        .unwrap();
        assert_eq!(pwsh, PathBuf::from("C:\\Program Files\\PowerShell\\7\\pwsh.exe"));
        assert!(dir_args[3]
            .to_string_lossy()
            .contains("DeleteDirectory('C:\\work\\dir','OnlyErrorDialogs','SendToRecycleBin')"));

        // Missing powershell and pwsh surfaces 409 NO_TRASH.
        let err = trash_command_for("win32", FsPath::new("C:\\work\\a.txt"), false, |_| None).unwrap_err();
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert_eq!(err.1, "No OS trash backend available: powershell not found on PATH");
    }

    #[test]
    fn posix_trash_commands_match_platform_defaults() {
        let (gio, gio_args) = trash_command_for(
            "linux",
            FsPath::new("/tmp/a.txt"),
            false,
            |n| (n == "gio").then(|| PathBuf::from("/usr/bin/gio")),
        )
        .unwrap();
        assert_eq!(gio, PathBuf::from("/usr/bin/gio"));
        assert_eq!(gio_args, vec![std::ffi::OsString::from("trash"), std::ffi::OsString::from("/tmp/a.txt")]);

        let (osa, osa_args) = trash_command_for(
            "darwin",
            FsPath::new("/tmp/a\"b.txt"),
            false,
            |n| (n == "osascript").then(|| PathBuf::from("/usr/bin/osascript")),
        )
        .unwrap();
        assert_eq!(osa, PathBuf::from("/usr/bin/osascript"));
        assert_eq!(osa_args[0], "-e");
        assert_eq!(
            osa_args[1].to_string_lossy(),
            "tell application \"Finder\" to delete POSIX file \"/tmp/a\\\"b.txt\""
        );
    }
}
