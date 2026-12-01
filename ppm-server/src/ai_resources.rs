use crate::{
    api::{self, bad, Failure},
    chat::definitions,
    Server,
};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/ai-resources", get(list).post(create).delete(remove))
        .route("/api/ai-resources/content", get(read).put(write))
        .route("/api/ai-resources/duplicate", post(duplicate))
}
fn absolute(path: &str) -> Result<PathBuf, Failure> {
    let mut out = PathBuf::new();
    for c in std::env::current_dir().map_err(io)?.join(path).components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            _ => out.push(c),
        }
    }
    Ok(out)
}
fn io(e: std::io::Error) -> Failure {
    bad(e.to_string())
}
fn field<'a>(body: &'a Value, k: &str) -> &'a str {
    body[k].as_str().unwrap_or("")
}
fn managed(s: &Server, b: &Value, edit: bool) -> Result<(PathBuf, PathBuf), Failure> {
    let path = absolute(field(b, "path"))?;
    let project = absolute(field(b, "project"))?;
    let root = definitions::managed_paths(&project, &s.home, &s.protected)
        .into_iter()
        .filter_map(|r| absolute(r.to_str()?).ok())
        .filter(|r| path.starts_with(r))
        .max_by_key(|r| r.components().count())
        .ok_or_else(|| bad("Path is outside managed resource roots"))?;
    if edit
        && path
            .to_string_lossy()
            .replace('\\', "/")
            .contains("/assets/skills/")
    {
        return Err(bad("Bundled resources are read-only — duplicate to edit"));
    }
    Ok((path, root))
}
fn checked(s: &Server, path: &Path, write: bool, missing: &str) -> Result<File, Failure> {
    let f = OpenOptions::new()
        .read(!write)
        .write(write)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                bad(missing)
            } else {
                io(e)
            }
        })?;
    let m = f.metadata().map_err(io)?;
    if !m.is_file() || s.protected.refuses(&m).map_err(io)? {
        return Err(bad("Resource unavailable"));
    }
    Ok(f)
}
fn content(s: &Server, path: &Path, missing: &str) -> Result<String, Failure> {
    let mut body = String::new();
    checked(s, path, false, missing)?
        .take(50 * 1024 * 1024 + 1)
        .read_to_string(&mut body)
        .map_err(io)?;
    if body.len() > 50 * 1024 * 1024 {
        return Err(bad("Resource exceeds 50 MiB"));
    }
    Ok(body)
}
#[derive(Clone, Copy, PartialEq)]
enum Op {
    Read,
    Write,
    Create,
    Duplicate,
    Delete,
}
async fn run(s: Server, b: Value, op: Op) -> Result<Response, Failure> {
    tokio::task::spawn_blocking(move || {
        let kind = field(&b, "type");
        let scope = field(&b, "scope");
        let name = field(&b, "name");
        if op != Op::Create && field(&b, "path").is_empty() {
            return Err(bad(if op == Op::Write {
                "path and content are required"
            } else {
                "path is required"
            }));
        }
        if op == Op::Write && !b["content"].is_string() {
            return Err(bad("path and content are required"));
        }
        if matches!(op, Op::Delete | Op::Create | Op::Duplicate)
            && !matches!(kind, "skill" | "agent" | "command")
        {
            return Err(bad("valid type is required"));
        }
        if matches!(op, Op::Create | Op::Duplicate) {
            if !matches!(scope, "user" | "project") {
                return Err(bad("valid scope is required"));
            }
            if name.is_empty() {
                return Err(bad("name is required"));
            }
            let source = if op == Op::Duplicate {
                Some(content(
                    &s,
                    &managed(&s, &b, false)?.0,
                    "Source resource not found",
                )?)
            } else {
                None
            };
            if !name.as_bytes()[0].is_ascii_alphanumeric()
                || name.contains("..")
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            {
                return Err(bad("Invalid resource name"));
            }
            let base = if scope == "user" {
                PathBuf::from(std::env::var_os("HOME").ok_or_else(|| bad("HOME missing"))?)
            } else {
                if field(&b, "project").is_empty() {
                    return Err(bad("project scope requires an active project"));
                }
                absolute(field(&b, "project"))?
            };
            let dir = base.join(".claude").join(format!("{kind}s"));
            let path = if kind == "skill" {
                dir.join(name).join("SKILL.md")
            } else {
                dir.join(format!("{name}.md"))
            };
            let data = match source {
                Some(v) => regex::Regex::new(r"(?m)^(---\r?\n[\s\S]*?\bname:\s*).*$")
                    .unwrap()
                    .replace(&v, format!("${{1}}{name}"))
                    .into_owned(),
                None => match kind {
                    "skill" => format!("---\nname: {name}\ndescription: \n---\n\n# {name}\n\n"),
                    "agent" => format!("---\nname: {name}\ndescription: \nmodel: inherit\n---\n\n"),
                    _ => "---\ndescription: \nargument-hint: \n---\n\n".into(),
                },
            };
            let parent = path.parent().unwrap();
            fs::create_dir_all(parent).map_err(io)?;
            let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(io)?;
            tmp.write_all(data.as_bytes()).map_err(io)?;
            tmp.persist_noclobber(&path).map_err(|e| {
                if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                    bad(format!(
                        "A {kind} named \"{name}\" already exists in this scope"
                    ))
                } else {
                    io(e.error)
                }
            })?;
            return Ok((StatusCode::CREATED, api::ok(json!({"filePath":path}))).into_response());
        }
        let (path, root) = managed(&s, &b, op != Op::Read)?;
        match op {
            Op::Read => {
                return Ok(
                    api::ok(json!({"content":content(&s,&path,"Resource not found")?}))
                        .into_response(),
                )
            }
            Op::Write => {
                let mut f = checked(&s, &path, true, "Resource not found")?;
                f.set_len(0).map_err(io)?;
                f.write_all(field(&b, "content").as_bytes()).map_err(io)?;
            }
            Op::Delete => delete(&root, &path, kind)?,
            _ => unreachable!(),
        }
        Ok(api::ok(json!(true)).into_response())
    })
    .await
    .map_err(|e| bad(e.to_string()))?
}
fn delete(root: &Path, path: &Path, kind: &str) -> Result<(), Failure> {
    let subtree = kind == "skill" && path.ends_with("SKILL.md");
    let target = if subtree {
        path.parent().unwrap()
    } else {
        path
    };
    if !target.starts_with(root) || target == root {
        return Err(bad("Cannot delete a managed resource root"));
    }
    let mut parent = File::open(root).map_err(io)?;
    let relative = target.strip_prefix(root).unwrap();
    for part in relative.parent().unwrap().iter() {
        let fd = rustix::fs::openat(
            &parent,
            part,
            rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|_| bad("Cannot delete through a symbolic link or missing directory"))?;
        parent = File::from(fd);
    }
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()))
        .join(relative.file_name().unwrap());
    let meta = fs::symlink_metadata(&pinned).map_err(|_| bad("Resource not found"))?;
    if subtree && !pinned.join("SKILL.md").is_file() {
        return Err(bad("Resource not found"));
    }
    if subtree && meta.is_dir() {
        fs::remove_dir_all(pinned)
    } else {
        fs::remove_file(pinned)
    }
    .map_err(io)
}
async fn read(
    State(s): State<Server>,
    Query(b): Query<std::collections::HashMap<String, String>>,
) -> Result<Response, Failure> {
    run(s, json!(b), Op::Read).await
}
async fn write(State(s): State<Server>, Json(b): Json<Value>) -> Result<Response, Failure> {
    run(s, b, Op::Write).await
}
async fn create(State(s): State<Server>, Json(b): Json<Value>) -> Result<Response, Failure> {
    run(s, b, Op::Create).await
}
async fn duplicate(State(s): State<Server>, Json(b): Json<Value>) -> Result<Response, Failure> {
    run(s, b, Op::Duplicate).await
}
async fn remove(State(s): State<Server>, Json(b): Json<Value>) -> Result<Response, Failure> {
    run(s, b, Op::Delete).await
}

async fn list(
    State(s): State<Server>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> api::Reply {
    let project = absolute(q.get("project").map(String::as_str).unwrap_or(""))?;
    tokio::task::spawn_blocking(move || {
        api::ok(definitions::managed_list(&project, &s.home, &s.protected))
    })
    .await
    .map_err(|e| bad(e.to_string()))
}
