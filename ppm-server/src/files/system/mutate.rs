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
    if path == FsPath::new("/") || path == resolve("~")? {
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
            let program = ["gio", "trash-put"].into_iter().find(|name| {
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                    .any(|p| p.join(name).is_file())
            });
            let no_trash = |s: String| {
                Failure(
                    StatusCode::CONFLICT,
                    format!("No OS trash backend available: {s}"),
                )
            };
            let program = program
                .ok_or_else(|| no_trash("neither gio nor trash-put found on PATH".into()))?;
            let mut command = Command::new(program);
            if program == "gio" {
                command.arg("trash");
            }
            run_command(command.arg(path), Duration::from_secs(10)).map_err(no_trash)?;
        }
        Ok(
            api::ok(json!({"removed":path,"trashed":!permanent,"permanent":permanent}))
                .into_response(),
        )
    })
    .await
    .unwrap_or_else(failure)
}
