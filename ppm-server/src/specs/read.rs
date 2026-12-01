use super::*;
use std::{io::Read, process::Stdio};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
const LIMIT: u64 = 50 * 1024 * 1024;
fn load_file(dir: &File, name: &str, s: &Server) -> Result<Option<String>, Failure> {
    let fd = match openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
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
    openat(
        parent,
        name,
        OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(|e| {
        if e == rustix::io::Errno::NOENT {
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
    Ok(json!({"state":state,"docs":docs,"runs":s.spec_runs.active(name,slug),"taskRuns":s.spec_runs.tasks(name,slug),"runLive":s.spec_schedulers.live(name,slug)}))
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

pub(super) async fn detail(s: Server, name: String, slug: String) -> Result<Value, Failure> {
    let input = api::db(s.clone(), move |db| {
        load(&s, &name, &api::project_path(db, &name)?, &slug)
    })
    .await?;
    view(input).await
}

pub(super) async fn list(State(s): State<Server>, Path(name): Path<String>) -> api::Reply {
    use std::os::fd::AsRawFd;
    let rows = api::db(s.clone(), move |db| {
        let path = api::project_path(db, &name)?;
        let project = Project::open(path.clone().into(), &s.home, &name, s.protected.clone())?;
        let root = match folder(
            &project.directory(".")?,
            "specs",
            "Spec folder missing",
            "specs/ must be a real directory",
        ) {
            Err(Failure(StatusCode::NOT_FOUND, _)) => return Ok(Vec::new()),
            other => other?,
        };
        let mut names = Vec::new();
        for entry in
            fs::read_dir(format!("/proc/self/fd/{}", root.as_raw_fd())).map_err(internal)?
        {
            let entry = entry.map_err(internal)?;
            if entry.file_type().map_err(internal)?.is_dir() {
                if let Some(slug) = entry.file_name().to_str().filter(|slug| valid(slug)) {
                    names.push(slug.to_owned());
                }
            }
        }
        names.sort();
        Ok(names
            .iter()
            .filter_map(|slug| load(&s, &name, &path, slug).ok())
            .collect::<Vec<_>>())
    })
    .await?;
    if rows.is_empty() {
        return Ok(api::ok(json!([])));
    }
    Ok(api::ok(view(Value::Array(rows)).await?))
}
