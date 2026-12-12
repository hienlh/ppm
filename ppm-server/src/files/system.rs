mod browse;
mod mutate;
mod locate;
use super::*;
use axum::response::{IntoResponse, Response};
use std::{
    io::Read,
    path::{Component, Path as FsPath},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq)]
pub(super) enum DownloadScope {
    File(PathBuf),
    Project(String),
}
#[derive(Clone, Default)]
pub(crate) struct Downloads(Arc<Mutex<HashMap<String, (DownloadScope, Instant)>>>);
impl Downloads {
    pub(crate) fn valid(&self, token: &str) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|m| {
                m.get(token)
                    .map(|(_, t)| t.elapsed() < Duration::from_secs(30))
            })
            .unwrap_or(false)
    }
    fn consume(&self, token: &str, path: &FsPath) -> bool {
        let Ok(mut m) = self.0.lock() else {
            return false;
        };
        if m.get(token).is_some_and(|(p, t)| {
            *p == DownloadScope::File(path.to_owned()) && t.elapsed() < Duration::from_secs(30)
        }) {
            m.remove(token);
            true
        } else {
            false
        }
    }
    pub(super) fn project(&self, token: &str, name: &str) -> bool {
        self.0.lock().ok().is_some_and(|m| {
            m.get(token).is_some_and(|(scope, t)| {
                matches!(scope,DownloadScope::Project(project) if project==name)
                    && t.elapsed() < Duration::from_secs(30)
            })
        })
    }
    pub(super) fn issue(&self, scope: DownloadScope) -> Result<String, Failure> {
        let mut bytes = [0u8; 16];
        crate::platform::fill_random_bytes(&mut bytes).map_err(|e| bad(e.to_string()))?;
        let token = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let mut m = self.0.lock().map_err(|_| bad("Download unavailable"))?;
        m.retain(|_, (_, t)| t.elapsed() < Duration::from_secs(30));
        m.insert(token.clone(), (scope, Instant::now()));
        Ok(token)
    }
}
pub(super) fn routes() -> Router<Server> {
    Router::new()
        .merge(browse::routes())
        .route("/api/fs/locate", post(locate::run))
        .merge(mutate::routes())
        .route("/api/fs/read", get(read))
        .route("/api/fs/write", put(write))
        .route("/api/fs/upload", put(upload))
        .route("/api/fs/raw", get(raw))
        .route("/api/fs/download/token", post(token))
}
fn resolve_with_home(
    input: &str,
    home_env: Option<&std::ffi::OsStr>,
    userprofile_env: Option<&std::ffi::OsStr>,
    win32: bool,
) -> Result<PathBuf, Failure> {
    let home = || {
        home_env
            .filter(|v| !v.is_empty())
            .or_else(|| {
                if win32 {
                    userprofile_env.filter(|v| !v.is_empty())
                } else {
                    None
                }
            })
            .map(PathBuf::from)
            .ok_or_else(|| bad("HOME required"))
    };
    let path = if input == "~" {
        home()?
    } else if let Some(rest) = input
        .strip_prefix("~/")
        .or_else(|| input.strip_prefix("~\\"))
    {
        home()?.join(rest)
    } else {
        std::env::current_dir()
            .map_err(|e| bad(e.to_string()))?
            .join(input)
    };
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => (),
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}
pub(crate) fn resolve(input: &str) -> Result<PathBuf, Failure> {
    let home_env = std::env::var_os("HOME");
    let userprofile_env = std::env::var_os("USERPROFILE");
    resolve_with_home(
        input,
        home_env.as_deref(),
        userprofile_env.as_deref(),
        cfg!(windows),
    )
}
pub(crate) async fn with_path<T: Send + 'static>(
    s: Server,
    input: String,
    run: impl FnOnce(&Project, &FsPath) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    tokio::task::spawn_blocking(move || {
        let path = resolve(&input)?;
        let root = Project::system(&s.home, s.protected)?;
        run(&root, &path)
    })
    .await
    .map_err(|e| bad(e.to_string()))?
}
fn failure(e: Failure) -> Response {
    let code = match e.0 {
        StatusCode::NOT_FOUND => "ENOENT",
        StatusCode::FORBIDDEN => "EDENIED",
        StatusCode::CONFLICT if e.1.starts_with("No OS trash backend available") => "NO_TRASH",
        StatusCode::CONFLICT => "EEXIST",
        _ if e.1.contains("too large") => "EFBIG",
        _ => "EINVAL",
    };
    let message = if code == "EDENIED" {
        "Access denied".into()
    } else {
        e.1
    };
    (e.0, Json(json!({"ok":false,"error":message,"code":code}))).into_response()
}
fn query_path(q: &Params) -> Result<String, Failure> {
    q.get("path")
        .filter(|p| !p.is_empty())
        .cloned()
        .ok_or_else(|| bad("path is required"))
}
async fn read(State(s): State<Server>, Query(q): Query<Params>) -> Response {
    let path = match query_path(&q) {
        Ok(path) => path,
        Err(e) => return e.into_response(),
    };
    with_path(s, path, |root, path| {
        let file = root.file(&path.to_string_lossy())?;
        let mut bytes = Vec::new();
        file.take(5 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| bad(e.to_string()))?;
        if bytes.len() > 5 * 1024 * 1024 {
            return Err(bad("File too large (>5MB)"));
        }
        Ok(api::ok(json!({"content":String::from_utf8_lossy(&bytes),"path":path})).into_response())
    })
    .await
    .unwrap_or_else(failure)
}
async fn write(State(s): State<Server>, Body(v, _): Body<Value, crate::body::FsCaught500>) -> Response {
    let (Some(path), Some(content)) = (
        v["path"].as_str().filter(|p| !p.is_empty()),
        v["content"].as_str(),
    ) else {
        return bad("path and content required").into_response();
    };
    let bytes = content.as_bytes().to_owned();
    with_path(s, path.to_owned(), move |root, path| {
        // A card file's view copy is checked step by step by `write` itself; its folder is in the PPM home.
        if let Some(p) = path.parent().filter(|_| root.card_view(&path.to_string_lossy()).is_none()) {
            root.directory(&p.to_string_lossy())?;
        }
        root.write(&path.to_string_lossy(), &bytes[..])?;
        Ok(api::ok(json!(true)).into_response())
    })
    .await
    .unwrap_or_else(failure)
}
/// The temporary file an upload is written to, made as Bun's writer makes the final file in TS: mode 0o666 less the
/// umask (tempfile's own default is 0600, which the published file would keep).
fn upload_temp(dir: &FsPath) -> std::io::Result<tempfile::NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    builder.tempfile_in(dir)
}
async fn upload(
    State(s): State<Server>,
    Query(q): Query<Params>,
    body: axum::body::Body,
) -> Response {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let input = match query_path(&q) {
        Ok(path) => path,
        Err(e) => return e.into_response(),
    };
    let overwrite = q.get("overwrite").is_some_and(|v| v == "1");
    let stage = with_path(s, input, move |root, path| {
        let name = path.to_string_lossy();
        let (dir, leaf) = root.parent(&name, true)?;
        let target = descriptor_path(&dir).join(leaf);
        match root.entry(&name) {
            Ok((_, _, m)) if m.is_dir() => return Err(bad(format!("{name} is a directory"))),
            Ok(_) if !overwrite => {
                return Err(Failure(
                    StatusCode::CONFLICT,
                    format!("Already exists: {name}"),
                ))
            }
            Err(e) if e.0 != StatusCode::NOT_FOUND => return Err(e),
            _ => {}
        }
        let tmp = upload_temp(&descriptor_path(&dir))
            .map_err(|e| bad(e.to_string()))?;
        Ok((dir, target, path.to_owned(), tmp))
    })
    .await;
    let (_dir, target, path, temp) = match stage {
        Ok(stage) => stage,
        Err(e) => return failure(e),
    };
    let (file, temp_path) = temp.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let mut size = 0u64;
    let mut stream = body.into_data_stream();
    while let Some(frame) = stream.next().await {
        let bytes = match frame {
            Ok(bytes) => bytes,
            Err(e) => return failure(bad(e.to_string())),
        };
        if let Err(e) = file.write_all(&bytes).await {
            return failure(bad(e.to_string()));
        }
        size += bytes.len() as u64;
    }
    if let Err(e) = file.flush().await {
        return failure(bad(e.to_string()));
    }
    let result = if overwrite {
        temp_path.persist(target)
    } else {
        temp_path.persist_noclobber(target)
    };
    match result {
        Ok(()) => (
            StatusCode::CREATED,
            api::ok(json!({"path":path,"size":size})),
        )
            .into_response(),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => failure(Failure(
            StatusCode::CONFLICT,
            format!("Already exists: {}", path.display()),
        )),
        Err(e) => failure(bad(e.error.to_string())),
    }
}
/// TS `saveToDownloads`' publishing half (`console-host-files.ts`, 62d8b6e2b): streams `body` into `dir` under the
/// first of `names` that does not exist (each checked as `uploadFile` checks a target, so a folder of that name is a
/// refusal, not a reason to number), never over anything. The name is settled before the body is read, as in TS. A name
/// taken between that check and the publish moves on to the next name; TS's `uploadFile` would answer EEXIST with the
/// body already read, so its next attempt fails instead.
pub(crate) async fn upload_numbered(s: Server, dir: String, names: Vec<String>, body: axum::body::Body) -> Response {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let full: Vec<String> = names.iter().map(|n| format!("{dir}{sep}{n}")).collect();
    let stage = tokio::task::spawn_blocking(move || {
        let root = Project::system(&s.home, s.protected)?;
        for (i, input) in full.iter().enumerate() {
            let path = resolve(input)?;
            let name = path.to_string_lossy().into_owned();
            match root.entry(&name) {
                Ok((_, _, m)) if m.is_dir() => return Err(Failure(StatusCode::BAD_REQUEST, format!("{name} is a directory"))),
                Ok(_) => continue,
                Err(e) if e.0 != StatusCode::NOT_FOUND => return Err(e),
                Err(_) => {}
            }
            let (dir, _) = root.parent(&name, true)?;
            let tmp = upload_temp(&descriptor_path(&dir)).map_err(|e| bad(e.to_string()))?;
            return Ok((dir, i, path, tmp));
        }
        Err(Failure(StatusCode::CONFLICT, "Too many files with that name in Downloads".into()))
    })
    .await
    .map_err(|e| bad(e.to_string()))
    .and_then(|r| r);
    let (dir, first, path, temp) = match stage {
        Ok(stage) => stage,
        // TS `fsErrorBody` keeps EISDIR, where `/api/fs`'s `failure` answers EINVAL. A guard refusal stays `failure`'s
        // 403 "Access denied" (EDENIED), as on every `/api/fs` door; TS words a credential folder EPROTECTED.
        Err(e) if e.0 == StatusCode::BAD_REQUEST && e.1.ends_with(" is a directory") => {
            return (e.0, Json(json!({"ok":false,"error":e.1,"code":"EISDIR"}))).into_response()
        }
        Err(e) => return failure(e),
    };
    let (file, mut temp_path) = temp.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let mut size = 0u64;
    let mut stream = body.into_data_stream();
    while let Some(frame) = stream.next().await {
        let bytes = match frame {
            Ok(bytes) => bytes,
            Err(e) => return failure(bad(e.to_string())),
        };
        if let Err(e) = file.write_all(&bytes).await {
            return failure(bad(e.to_string()));
        }
        size += bytes.len() as u64;
    }
    if let Err(e) = file.flush().await {
        return failure(bad(e.to_string()));
    }
    drop(file);
    for name in &names[first..] {
        match temp_path.persist_noclobber(descriptor_path(&dir).join(name)) {
            Ok(()) => {
                let saved = path.with_file_name(name);
                return (StatusCode::CREATED, api::ok(json!({"path":saved,"size":size}))).into_response();
            }
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => temp_path = e.path,
            Err(e) => return failure(bad(e.error.to_string())),
        }
    }
    failure(Failure(StatusCode::CONFLICT, "Too many files with that name in Downloads".into()))
}
async fn token(State(s): State<Server>, Body(v, _): Body<Value, AsEmpty>) -> Response {
    let Some(path) = v["path"].as_str().filter(|p| !p.is_empty()) else {
        return bad("path is required").into_response();
    };
    let downloads = s.downloads.clone();
    with_path(s, path.to_owned(), move |root, path| {
        root.relative(&path.to_string_lossy())?;
        if let Err(e) = root.file(&path.to_string_lossy()) {
            if e.0 != StatusCode::NOT_FOUND {
                return Err(e);
            }
        }
        let token = downloads.issue(DownloadScope::File(path.to_owned()))?;
        Ok(api::ok(json!({"token":token})).into_response())
    })
    .await
    .unwrap_or_else(failure)
}
async fn raw(
    State(s): State<Server>,
    Query(q): Query<Params>,
    req: axum::extract::Request,
) -> Response {
    let input = match query_path(&q) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let downloads = s.downloads.clone();
    let dl = q.get("dl_token").cloned();
    let download = q.get("download").is_some_and(|v| v == "true");
    let opened = with_path(s, input, move |root, path| {
        if dl.as_ref().is_some_and(|v| !downloads.consume(v, path)) {
            return Err(Failure(
                StatusCode::FORBIDDEN,
                "Download token invalid for this path".into(),
            ));
        }
        Ok((root.file(&path.to_string_lossy())?, path.to_owned()))
    })
    .await;
    let (file, path) = match opened {
        Ok(value) => value,
        Err(e) if e.1.starts_with("Download token") => return e.into_response(),
        Err(e) if e.0 == StatusCode::NOT_FOUND => {
            return Failure(e.0, "File not found".into()).into_response()
        }
        Err(e) => return failure(e),
    };
    match super::raw_response(file, &path.to_string_lossy(), download, req).await {
        Err(e) => failure(e),
        Ok(mut response) => {
            let h = response.headers_mut();
            h.insert(
                "cache-control",
                if download {
                    "no-store"
                } else {
                    "private, max-age=3600"
                }
                .parse()
                .unwrap(),
            );
            if download {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let mut disposition = String::from("attachment; filename*=UTF-8''");
                for b in name.bytes() {
                    if b.is_ascii_alphanumeric() || b"-_.!~".contains(&b) {
                        disposition.push(b as char);
                    } else {
                        use std::fmt::Write;
                        write!(disposition, "%{b:02X}").unwrap();
                    }
                }
                h.insert("content-disposition", disposition.parse().unwrap());
            }
            response
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn resolve_tilde_falls_back_to_userprofile_on_windows() {
        let up = OsStr::new("/win/users/alice");
        assert_eq!(
            resolve_with_home("~", None, Some(up), true).unwrap(),
            PathBuf::from("/win/users/alice")
        );
        assert_eq!(
            resolve_with_home("~", Some(OsStr::new("")), Some(up), true).unwrap(),
            PathBuf::from("/win/users/alice")
        );
        assert_eq!(
            resolve_with_home("~/docs/../notes.txt", None, Some(up), true).unwrap(),
            PathBuf::from("/win/users/alice/notes.txt")
        );
        assert_eq!(
            resolve_with_home("~\\notes.txt", None, Some(up), true).unwrap(),
            PathBuf::from("/win/users/alice/notes.txt")
        );
        // HOME takes precedence when non-empty.
        assert_eq!(
            resolve_with_home("~", Some(OsStr::new("/custom/home")), Some(up), true).unwrap(),
            PathBuf::from("/custom/home")
        );
        // Non-Windows ignores USERPROFILE when HOME is unset.
        assert!(resolve_with_home("~", None, Some(up), false).is_err());
        // Missing both returns error on Windows too.
        assert!(resolve_with_home("~", None, None, true).is_err());
    }

    /// The process's umask, read without changing it (`umask(2)` can only be read by setting it).
    #[cfg(target_os = "linux")]
    fn umask() -> u32 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find_map(|l| l.strip_prefix("Umask:")).unwrap();
        u32::from_str_radix(line.trim(), 8).unwrap()
    }

    /// Both upload doors publish a file the way Bun's writer creates one in TS: 0o666 less the umask, not tempfile's
    /// 0600 (ppm/89 G1 review).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn uploaded_files_take_the_umask_mode_not_the_temporary_files_0600() {
        use std::os::unix::fs::PermissionsExt;
        use tower::ServiceExt;
        let home = tempfile::tempdir().unwrap();
        let server = crate::test_server(home.path());
        let dest = tempfile::tempdir().unwrap();
        let want = 0o666 & !umask();
        let mode = |p: &FsPath| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;

        let target = dest.path().join("plain.bin");
        let req = axum::http::Request::put(format!("/api/fs/upload?path={}", target.display())).body(axum::body::Body::from("abc")).unwrap();
        let resp = routes().with_state(server.clone()).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        assert_eq!(mode(&target), want, "/api/fs/upload");

        let resp = upload_numbered(server, dest.path().to_string_lossy().into_owned(), vec!["sent.bin".into()], axum::body::Body::from("abc")).await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        assert_eq!(mode(&dest.path().join("sent.bin")), want, "PUT /api/console-host/files");
    }
}
