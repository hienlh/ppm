use super::*;
use axum::response::{IntoResponse, Response};
use std::{path::Path as Directory, process::Stdio};
use tokio::io::AsyncReadExt;
const MAX: usize = 50 * 1024 * 1024;

pub(super) fn safe_rev(rev: &str) -> Result<&str, Failure> {
    if rev.starts_with('-')
        || rev.contains("..")
        || rev
            .bytes()
            .any(|b| b.is_ascii_control() || br":?*[]\ ".contains(&b))
    {
        return Err(bad(format!("Invalid revision: \"{rev}\"")));
    }
    Ok(rev)
}
fn cap() -> Failure {
    Failure(
        StatusCode::PAYLOAD_TOO_LARGE,
        "File too large (>50MB)".into(),
    )
}
fn internal(e: std::io::Error) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}
async fn read_git(repo: &Directory, args: &[&str]) -> Result<Option<Vec<u8>>, Failure> {
    let cwd = subprocess_cwd(repo)?;
    let mut child = tokio::process::Command::new("git")
        .args(args)
        .current_dir(&cwd)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(internal)?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .take(MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(internal)?;
    if bytes.len() > MAX {
        let _ = child.kill().await;
        return Err(cap());
    }
    Ok(child
        .wait()
        .await
        .map_err(internal)?
        .success()
        .then_some(bytes))
}
async fn object(repo: &Directory, file: &str, rev: &str) -> Result<Option<Vec<u8>>, Failure> {
    read_git(repo, &["show", &format!("{}:{file}", safe_rev(rev)?)]).await
}
pub(super) async fn raw(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Result<Response, Failure> {
    let path = repo(s, name, &q).await?;
    let file = q
        .get("file")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Missing query: file"))?;
    let bytes = object(
        &path,
        file,
        q.get("ref")
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .unwrap_or("HEAD"),
    )
    .await?
    .ok_or_else(|| {
        Failure(
            StatusCode::NOT_FOUND,
            "File does not exist at that revision".into(),
        )
    })?;
    let mime = match file
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        _ => "application/octet-stream",
    };
    Ok((
        [
            ("content-type", mime),
            ("x-content-type-options", "nosniff"),
        ],
        bytes,
    )
        .into_response())
}
pub(super) async fn full(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s.clone(), name, &q).await?;
    let file = q
        .get("file")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Missing query: file"))?;
    let orig = object(
        &path,
        file,
        q.get("ref")
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .unwrap_or("HEAD"),
    )
    .await?;
    let modified = if let Some(rev) = q.get("ref2").filter(|s| !s.is_empty()) {
        object(&path, file, rev).await?
    } else {
        let resolved = crate::files::system::resolve(&path.join(file).to_string_lossy())?;
        if Directory::new(file).is_absolute() || file.contains('\0') || !resolved.starts_with(&path)
        {
            None
        } else {
            crate::files::system::with_path(
                s,
                resolved.to_string_lossy().into_owned(),
                |root, path| match root.bytes(&path.to_string_lossy()) {
                    Ok(bytes) => Ok(Some(bytes)),
                    Err(e)
                        if matches!(e.0, StatusCode::FORBIDDEN | StatusCode::PAYLOAD_TOO_LARGE) =>
                    {
                        Err(e)
                    }
                    Err(_) => Ok(None),
                },
            )
            .await?
        }
    };
    let binary = [&orig, &modified]
        .into_iter()
        .flatten()
        .any(|bytes| bytes.iter().take(8000).any(|&b| b == 0));
    let decode = |side: &Option<Vec<u8>>| {
        if binary && !q.get("text").is_some_and(|s| s == "1") {
            return String::new();
        }
        let bytes = side.as_deref().unwrap_or_default();
        String::from_utf8_lossy(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
            .into_owned()
    };
    Ok(api::ok(
        json!({"original":decode(&orig),"modified":decode(&modified),"binary":binary,"originalSize":orig.as_ref().map(Vec::len),"modifiedSize":modified.as_ref().map(Vec::len)}),
    ))
}

pub(super) async fn index_base(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s, name, &q).await?;
    let file = q
        .get("path")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Missing: path"))?;
    // A leading `-` is a file name; the `--` before `file` below keeps it from being an option.
    if file.starts_with('/') || file.bytes().any(|b| b.is_ascii_control()) {
        return Err(bad(format!("Invalid file path: \"{file}\"")));
    }
    let mut normalized = Vec::new();
    for part in file.split(['/', '\\']) {
        match part {
            "." | "" => {}
            ".." => {
                if normalized.pop().is_none() {
                    return Err(bad(format!("File path escapes the repository: \"{file}\"")));
                }
            }
            v => normalized.push(v),
        }
    }
    let normalized = normalized.join("/");
    let raw = git(
        &path,
        &[
            "--no-optional-locks",
            "--literal-pathspecs",
            "ls-files",
            "-z",
            "--stage",
            "--",
            file,
        ],
    )
    .await?;
    let entries = raw
        .split_terminator('\0')
        .filter_map(|r| r.split_once('\t'))
        .filter(|(_, name)| *name == normalized)
        .map(|(info, _)| info.split_whitespace().collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let none = |reason: &str| Ok(api::ok(json!({"state":"none","reason":reason})));
    if entries.is_empty() {
        return none("untracked");
    }
    if entries.len() != 1 || entries[0].get(2) != Some(&"0") {
        return none("conflict");
    }
    if !matches!(entries[0][0], "100644" | "100755") {
        return none("not-a-file");
    }
    let oid = entries[0][1];
    if q.get("known").is_some_and(|k| k == oid) {
        return Ok(api::ok(json!({"state":"same","oid":oid})));
    }
    let filtered = read_git(
        &path,
        &[
            "cat-file",
            "--filters",
            &format!("--path={normalized}"),
            oid,
        ],
    )
    .await;
    let data = match filtered {
        Ok(None) => read_git(&path, &["cat-file", "blob", oid]).await,
        v => v,
    };
    match data {
        Err(e) if e.0 == StatusCode::PAYLOAD_TOO_LARGE => Ok(api::ok(
            json!({"state":"none","reason":"too-large","oid":oid}),
        )),
        Err(e) => Err(e),
        Ok(None) => Err(Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read Git index blob".into(),
        )),
        Ok(Some(bytes)) if bytes.iter().take(8000).any(|b| *b == 0) => {
            Ok(api::ok(json!({"state":"none","reason":"binary","oid":oid})))
        }
        Ok(Some(bytes)) => Ok(api::ok(
            json!({"state":"ok","oid":oid,"content":String::from_utf8_lossy(&bytes)}),
        )),
    }
}

pub(super) async fn file_diff(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let repo = repo(s, name, &q).await?;
    let file = q
        .get("file")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Missing query: file"))?;
    let mut args = vec!["diff"];
    if let Some(rev) = q.get("ref").filter(|s| !s.is_empty()) {
        args.push(safe_rev(rev)?)
    }
    args.extend(["--", file]);
    let mut text = git(&repo, &args).await?;
    if text.trim().is_empty() {
        text = git(&repo, &["diff", "--cached", "--", file]).await?
    }
    if text.trim().is_empty() {
        let cwd = subprocess_cwd(&repo)?;
        let output = tokio::process::Command::new("git")
            .current_dir(&cwd)
            .args(["diff", "--no-index", "--", "/dev/null", file])
            .kill_on_drop(true)
            .output()
            .await
            .map_err(internal)?;
        if output.status.code() == Some(1) {
            text = String::from_utf8_lossy(&output.stdout).into_owned()
        }
    }
    Ok(api::ok(json!({"diff":text})))
}
