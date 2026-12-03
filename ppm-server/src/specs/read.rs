use super::*;
use std::{io::Read, process::Stdio};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
const LIMIT: u64 = 50 * 1024 * 1024;
fn load_file(dir: &File, name: &str, s: &Server) -> Result<Option<String>, Failure> {
    let fd = match crate::platform::openat_file_nofollow(dir, name) {
        Ok(fd) => fd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(Failure(
                StatusCode::FORBIDDEN,
                format!("{name} must be a regular file"),
            ))
        }
    };
    let m = fd.metadata().map_err(internal)?;
    if !m.is_file() || s.protected.refuses(&m).map_err(internal)? {
        return Err(Failure(
            StatusCode::FORBIDDEN,
            format!("{name} must be a regular file"),
        ));
    }
    let mut text = Vec::new();
    fd.take(LIMIT + 1)
        .read_to_end(&mut text)
        .map_err(internal)?;
    if text.len() as u64 > LIMIT {
        return Err(api::bad("Spec document exceeds 50 MiB"));
    }
    Ok(Some(String::from_utf8_lossy(&text).into_owned()))
}
fn folder(parent: &File, name: &str, missing: &str, invalid: &str) -> Result<File, Failure> {
    crate::platform::openat_dir_nofollow(parent, name).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Failure(StatusCode::NOT_FOUND, missing.to_owned())
        } else {
            Failure(StatusCode::FORBIDDEN, invalid.to_owned())
        }
    })
}
pub(super) fn load(s: &Server, name: &str, path: &str, slug: &str) -> Result<Value, Failure> {
    if !valid(slug) {
        return Err(api::bad("Invalid spec name"));
    }
    let missing = format!("Spec not found: {slug}");
    let project = Project::open(path.into(), &s.home, name, s.protected.clone())?;
    let root = folder(
        &project.directory(".")?,
        "specs",
        &missing,
        "specs/ must be a real directory",
    )?;
    let dir = folder(
        &root,
        slug,
        &missing,
        "A spec folder must be a real directory",
    )?;
    let stored = state_dir(s, path).join(format!("{slug}.json"));
    let mut state = match File::open(stored) {
        Ok(f) => serde_json::from_reader(f.take(LIMIT)).unwrap_or(Value::Null),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(e) => return Err(internal(e)),
    };
    if state["version"] != 1 {
        let now = format!("{:.3}", jiff::Timestamp::now());
        let bugfix = load_file(&dir, "bugfix.md", s)?.is_some();
        state = json!({"slug":slug,"title":slug,"kind":if bugfix{"bugfix"}else{"feature"},"workflow":"requirements-first","checks":"standard","version":1,"createdAt":now,"updatedAt":now});
    }
    for field in ["approvals", "tasks"] {
        if state[field].is_null() {
            state[field] = json!({});
        }
    }
    let mut docs = json!({});
    for phase in ["requirements", "design", "tasks"] {
        let base = if phase == "requirements" && state["kind"] == "bugfix" {
            "bugfix"
        } else {
            phase
        };
        docs[phase] = json!(load_file(&dir, &format!("{base}.md"), s)?);
    }
    let drawing_hash = state["designSlug"]
        .as_str()
        .filter(|v| !v.is_empty())
        .and_then(|dslug| drawing_hash(s, path, dslug));
    Ok(json!({
        "state": state,
        "docs": docs,
        "runs": s.spec_runs.active(name, slug),
        "taskRuns": s.spec_runs.tasks(name, slug),
        "runLive": s.spec_schedulers.live(name, slug),
        "drawingHash": drawing_hash
    }))
}

/// Port of TS `drawingHash` (`src/services/specs/spec-design-link.ts` + `safeWalkDesignTree`).
pub(super) fn drawing_hash(s: &Server, project_path: &str, design_slug: &str) -> Option<String> {
    let real_root = crate::design_comments::store::resolve_design_dir(s, project_path, design_slug).ok()?;
    let mut hasher = Sha256::new();
    let mut files = 0usize;
    fn walk(
        s: &Server,
        real_root: &std::path::Path,
        dir_abs: &std::path::Path,
        rel_dir: &str,
        depth: usize,
        hasher: &mut Sha256,
        files: &mut usize,
    ) -> Result<(), ()> {
        if depth > 32 {
            return Err(());
        }
        let entries = fs::read_dir(dir_abs).map_err(|_| ())?;
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        let dir_fd = crate::platform::open_dir_readonly(dir_abs).map_err(|_| ())?;
        for name in names {
            if depth == 0 && name == ".design" {
                continue;
            }
            let abs = dir_abs.join(&name);
            let rel = if rel_dir.is_empty() {
                name.clone()
            } else {
                format!("{rel_dir}/{name}")
            };
            let Ok(meta) = fs::symlink_metadata(&abs) else {
                continue;
            };
            if crate::storage::platform_win::is_symlink_or_reparse(&meta) {
                continue;
            }
            if meta.is_dir() {
                let real = fs::canonicalize(&abs).map_err(|_| ())?;
                if !crate::storage::platform_win::path_starts_with(&real, real_root)
                    || s.protected.refuses(&meta).unwrap_or(true)
                {
                    return Err(());
                }
                walk(s, real_root, &real, &rel, depth + 1, hasher, files)?;
            } else if meta.is_file() {
                if rel == "design.json" {
                    continue;
                }
                let real = fs::canonicalize(&abs).map_err(|_| ())?;
                if !crate::storage::platform_win::path_starts_with(&real, real_root) {
                    return Err(());
                }
                let fd = crate::platform::openat_file_nofollow(&dir_fd, &name).map_err(|_| ())?;
                let st = fd.metadata().map_err(|_| ())?;
                if !st.is_file() || s.protected.refuses(&st).unwrap_or(true) {
                    return Err(());
                }
                let mut bytes = Vec::new();
                fd.take(LIMIT + 1).read_to_end(&mut bytes).map_err(|_| ())?;
                if bytes.len() as u64 > LIMIT {
                    return Err(());
                }
                hasher.update(rel.as_bytes());
                hasher.update(b"\0");
                hasher.update(&bytes);
                hasher.update(b"\0");
                *files += 1;
            }
        }
        Ok(())
    }
    walk(s, &real_root, &real_root, "", 0, &mut hasher, &mut files).ok()?;
    (files > 0).then(|| format!("{:x}", hasher.finalize()))
}
pub(super) async fn view(input: Value) -> Result<Value, Failure> {
    let bytes = serde_json::to_vec(&input).map_err(internal)?;
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut child = tokio::process::Command::new("bun")
            .args(["--no-install", "scripts/converters/spec-view.ts"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        child.stdin.take().unwrap().write_all(&bytes).await?;
        let mut out = Vec::new();
        child
            .stdout
            .take()
            .unwrap()
            .take(4 * LIMIT + 1)
            .read_to_end(&mut out)
            .await?;
        if out.len() as u64 > 4 * LIMIT || !child.wait().await?.success() {
            return Err(std::io::Error::other("Spec evaluation failed"));
        }
        Ok(out)
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    serde_json::from_slice(&output).map_err(internal)
}
pub(super) async fn get(
    State(s): State<Server>,
    Path((name, slug)): Path<(String, String)>,
) -> api::Reply {
    Ok(api::ok(detail(s, name, slug).await?))
}

pub(crate) async fn detail(s: Server, name: String, slug: String) -> Result<Value, Failure> {
    let input = api::db(s.clone(), move |db| {
        load(&s, &name, &api::project_path(db, &name)?, &slug)
    })
    .await?;
    view(input).await
}

pub(super) fn slugs(s: &Server, name: &str, path: &str) -> Result<Vec<String>, Failure> {
    let project = Project::open(path.into(), &s.home, name, s.protected.clone())?;
    let root = match folder(
        &project.directory(".")?,
        "specs",
        "Spec folder missing",
        "specs/ must be a real directory",
    ) {
        Err(Failure(StatusCode::NOT_FOUND, _)) => return Ok(Vec::new()),
        other => other?,
    };
    let mut names: Vec<String> = crate::platform::read_dir_names_of_dirs(&root)
        .map_err(internal)?
        .into_iter()
        .filter(|slug| valid(slug))
        .collect();
    names.sort();
    Ok(names)
}

pub(super) async fn list_summaries(s: Server, name: String) -> Result<Value, Failure> {
    let rows = api::db(s.clone(), move |db| {
        let path = api::project_path(db, &name)?;
        let names = slugs(&s, &name, &path)?;
        Ok(names
            .iter()
            .filter_map(|slug| load(&s, &name, &path, slug).ok())
            .collect::<Vec<_>>())
    })
    .await?;
    if rows.is_empty() {
        return Ok(json!([]));
    }
    view(Value::Array(rows)).await
}

pub(super) async fn list(State(s): State<Server>, Path(name): Path<String>) -> api::Reply {
    Ok(api::ok(list_summaries(s, name).await?))
}
