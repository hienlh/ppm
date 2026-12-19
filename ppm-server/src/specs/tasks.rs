use super::*;

pub(super) async fn run(
    State(s): State<Server>,
    Path((name, slug, id)): Path<(String, String, String)>,
) -> api::Reply {
    ensure_project(&s, &name).await?;
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(api::bad("Unknown task"));
    }
    let (message, view) = run_in_spec_chat_with_view(s, name, slug, id).await?;
    Ok(api::ok(json!({"message": message, "spec": view})))
}

pub(super) async fn run_in_spec_chat(
    s: Server,
    name: String,
    slug: String,
    id: String,
) -> Result<String, Failure> {
    Ok(run_in_spec_chat_with_view(s, name, slug, id).await?.0)
}

async fn run_in_spec_chat_with_view(
    s: Server,
    name: String,
    slug: String,
    id: String,
) -> Result<(String, Value), Failure> {
    let view = read::detail(s.clone(), name.clone(), slug).await?;
    let task = view["tasks"]
        .as_array()
        .and_then(|rows| rows.iter().find(|t| t["id"] == id))
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "Unknown task".into()))?;
    if task["next"] != "start" {
        let message = task["blockedReason"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Task {id} cannot start now."));
        return Err(Failure(StatusCode::CONFLICT, message));
    }
    let session = view["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Failure(
                StatusCode::CONFLICT,
                "This spec has no chat to run the task in; use Run all.".into(),
            )
        })?;
    let message = format!(
        "Run task {id}: {}.",
        task["title"].as_str().unwrap_or_default()
    );
    let accepted =
        crate::chat::socket::send_project_turn(s, name, session.to_owned(), message).await;
    if accepted.is_err() {
        return Err(Failure(
            StatusCode::CONFLICT,
            "The spec's chat could not take the task.".into(),
        ));
    }
    Ok((format!("Task {id} was handed to the spec's chat."), view))
}

pub(super) async fn reset(
    State(s): State<Server>,
    Path((name, slug, id)): Path<(String, String, String)>,
) -> api::Reply {
    ensure_project(&s, &name).await?;
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(api::bad("Unknown task"));
    }
    Ok(api::ok(reset_task(s, name, slug, id).await?))
}

pub(super) async fn reset_task(
    s: Server,
    name: String,
    slug: String,
    id: String,
) -> Result<Value, Failure> {
    update(s, name, slug, move |state| {
        state["tasks"]
            .as_object_mut()
            .and_then(|tasks| tasks.remove(&id))
            .is_some()
    })
    .await
}

pub(super) async fn stop(
    State(s): State<Server>,
    Path((name, slug)): Path<(String, String)>,
) -> api::Reply {
    let (message, view) = stop_run_with_view(s, name, slug).await?;
    Ok(api::ok(json!({"message": message, "spec": view})))
}

pub(super) async fn stop_run(
    s: Server,
    name: String,
    slug: String,
) -> Result<String, Failure> {
    Ok(stop_run_with_view(s, name, slug).await?.0)
}

async fn stop_run_with_view(
    s: Server,
    name: String,
    slug: String,
) -> Result<(String, Value), Failure> {
    if scheduler::stop(&s, &name, &slug).await {
        let view = read::detail(s, name, slug).await?;
        return Ok((
            "Stopped. Tasks that were running are back to not started.".to_owned(),
            view,
        ));
    }
    let view = update(s, name, slug, |state| {
        state.as_object_mut().unwrap().remove("run");
        true
    })
    .await?;
    Ok(("Stopped.".to_owned(), view))
}

pub(super) async fn update(
    s: Server,
    name: String,
    slug: String,
    apply: impl FnOnce(&mut Value) -> bool + Send + 'static,
) -> Result<Value, Failure> {
    api::db(s.clone(), move |db| {
        let path = api::project_path(db, &name)?;
        let state_lock = super::lock_state();
        let mut input = read::load(&s, &name, &path, &slug)?;
        let state = &mut input["state"];
        let changed = apply(state);
        if changed {
            state["updatedAt"] = json!(format!("{:.3}", jiff::Timestamp::now()));
        }
        let handle = tokio::runtime::Handle::current();
        let pending = if changed { Some(state.clone()) } else { None };
        let view = handle.block_on(read::view(input))?;
        if let Some(state) = pending {
            persist(&s, &path, &slug, &state)?;
        }
        drop(state_lock);
        if changed {
            let _ = s
                .events
                .send(json!({"type":"spec:changed","projectName":name,"slug":slug}).to_string());
        }
        Ok(view)
    })
    .await
}

pub(super) fn persist(s: &Server, path: &str, slug: &str, state: &Value) -> Result<(), Failure> {
    let dir = state_dir(s, path);
    fs::create_dir_all(&dir).map_err(internal)?;
    let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(internal)?;
    serde_json::to_writer(&mut temp, state).map_err(internal)?;
    temp.persist(dir.join(format!("{slug}.json")))
        .map_err(internal)?;
    Ok(())
}

pub(super) async fn start(
    State(s): State<Server>,
    Path((name, slug, id)): Path<(String, String, String)>,
    raw: Bytes,
) -> api::Reply {
    ensure_project(&s, &name).await?;
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(api::bad("Unknown task"));
    }
    let body = serde_json::from_slice::<Value>(&raw).unwrap_or(Value::Null);
    let session = field(&body, "sessionId")
        .chars()
        .take(200)
        .collect::<String>();
    let result = api::db(s.clone(), move |db| {
        start_in_project(db, &s, &name, &slug, &id, &session)
    })
    .await?;
    Ok(api::ok(result))
}

pub(super) fn start_in_project(
    db: &mut rusqlite::Connection,
    s: &Server,
    name: &str,
    slug: &str,
    id: &str,
    session: &str,
) -> Result<Value, Failure> {
    let path = api::project_path(db, name)?;
    let state_lock = super::lock_state();
    let mut input = read::load(s, name, &path, slug)?;
    let handle = tokio::runtime::Handle::current();
    input["format"] = json!("start");
    input["task"] = json!(id);
    let gate = handle.block_on(read::view(input.clone()))?;
    if gate["ok"] != true {
        return Err(Failure(
            StatusCode::CONFLICT,
            gate["reason"]
                .as_str()
                .unwrap_or("Task cannot start")
                .into(),
        ));
    }
    input["format"] = Value::Null;
    let view = handle.block_on(read::view(input.clone()))?;
    let task = view["tasks"]
        .as_array()
        .and_then(|v| v.iter().find(|t| t["id"] == id))
        .ok_or_else(|| internal("Invalid task evaluation"))?;
    let hashes = hash_tests(s, name, &path, task)?;
    let paths = task["tests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let now = format!("{:.3}", jiff::Timestamp::now());
    let state = &mut input["state"];
    let mut run = json!({"status":"running","startedAt":now,"startHashes":hashes});
    let bind = !session.is_empty() && state["sessionId"] != session;
    if !session.is_empty() {
        run["sessionId"] = json!(session);
    }
    state["tasks"][id] = run;
    state["updatedAt"] = json!(now);
    let step = if state["checks"] == "thorough" && task["noTest"].is_null() {
        format!(
            "Write the failing tests first ({}), then call task_red.",
            paths.join(", ")
        )
    } else {
        "Implement it, then call task_done with a short summary.".into()
    };
    let state = state.clone();
    let view = handle.block_on(read::view(input))?;
    // The binding and the state file go together, in a transaction opened once the render is done and only when there
    // is a binding to write: a state file that cannot be written leaves the chat's binding as it was.
    if bind {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO spec_session_bindings(session_id,project,slug,task_id) VALUES(?,?,?,?) ON CONFLICT(session_id) DO UPDATE SET project=excluded.project,slug=excluded.slug,task_id=excluded.task_id",rusqlite::params![session,name,slug,id])?;
        persist(s, &path, slug, &state)?;
        tx.commit()?;
    } else {
        persist(s, &path, slug, &state)?;
    }
    drop(state_lock);
    let _ = s
        .events
        .send(json!({"type":"spec:changed","projectName":name,"slug":slug}).to_string());
    Ok(json!({"message":format!("Task {id} started. {step}"),"spec":view}))
}

pub(super) async fn done(
    State(s): State<Server>,
    Path((name, slug, id)): Path<(String, String, String)>,
    raw: Bytes,
) -> api::Reply {
    ensure_project(&s, &name).await?;
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(api::bad("Unknown task"));
    }
    let body = serde_json::from_slice::<Value>(&raw).unwrap_or(Value::Null);
    let result = api::db(s.clone(), move |db| {
        finish_in_project(db, &s, &name, &slug, &id, field(&body, "summary"))
    })
    .await?;
    Ok(api::ok(result))
}
pub(super) fn finish_in_project(
    db: &mut rusqlite::Connection,
    s: &Server,
    name: &str,
    slug: &str,
    id: &str,
    summary: &str,
) -> Result<Value, Failure> {
    let path = api::project_path(db, name)?;
    let state_lock = super::lock_state();
    let mut input = read::load(s, name, &path, slug)?;
    input["format"] = json!("done");
    input["task"] = json!(id);
    let handle = tokio::runtime::Handle::current();
    let decision = handle.block_on(read::view(input.clone()))?;
    if let Some(error) = decision["error"].as_str() {
        return Err(Failure(StatusCode::CONFLICT, error.into()));
    }
    let now = format!("{:.3}", jiff::Timestamp::now());
    input["state"]["tasks"][id]["status"] = json!("done");
    input["state"]["tasks"][id]["summary"] = json!(summary.chars().take(2000).collect::<String>());
    input["state"]["tasks"][id]["finishedAt"] = json!(now);
    input["state"]["updatedAt"] = json!(now);
    input["format"] = Value::Null;
    let changed = input["docs"]["tasks"] != decision["doc"];
    input["docs"]["tasks"] = decision["doc"].clone();
    let view = handle.block_on(read::view(input.clone()))?;
    if changed {
        write_tasks(s, name, &path, slug, decision["doc"].as_str().unwrap())?;
    }
    persist(s, &path, slug, &input["state"])?;
    drop(state_lock);
    let _ = s
        .events
        .send(json!({"type":"spec:changed","projectName":name,"slug":slug}).to_string());
    Ok(json!({"message":format!("Task {id} done."),"spec":view}))
}

/// Where TS `join(projectPath, file)` lands: an absolute `file` nests inside the project and `..`
/// collapses lexically, so a task may name a sibling repository (`../ppm-gpui/src/x.rs`).
fn test_file_path(project: &std::path::Path, file: &str) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = project.to_path_buf();
    for part in std::path::Path::new(file).components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    out
}

/// TS `hashFile(join(projectPath, f))`: the file is followed wherever it lives, and anything that
/// cannot be read (missing, a directory, no permission) is `null`. TS has no further guard; ppm-rs
/// keeps one: PPM's own folders and its credential files are refused, never hashed.
fn hash_test_file(
    s: &Server,
    project: &std::path::Path,
    file: &str,
) -> Result<Value, Failure> {
    let forbidden = || Failure(StatusCode::FORBIDDEN, format!("Access denied: {file}"));
    let path = test_file_path(project, file);
    let Ok(real) = std::fs::canonicalize(&path) else {
        return Ok(Value::Null);
    };
    let private: &std::path::Path = &s.home;
    let private_real = std::fs::canonicalize(private).unwrap_or_else(|_| private.to_path_buf());
    if path.starts_with(private)
        || real.starts_with(private)
        || real.starts_with(&private_real)
        || real
            .components()
            .any(|c| crate::files::project::denied_part(c.as_os_str()))
    {
        return Err(forbidden());
    }
    let Ok(mut source) = std::fs::File::open(&real) else {
        return Ok(Value::Null);
    };
    if !source.metadata().is_ok_and(|m| m.is_file()) {
        return Ok(Value::Null);
    }
    if s.protected.refuses_file(&source).map_err(|_| forbidden())? {
        return Err(forbidden());
    }
    let mut hash = Sha256::new();
    std::io::copy(&mut source, &mut hash).map_err(internal)?;
    Ok(json!(format!("{:x}", hash.finalize())))
}

pub(super) fn hash_tests(
    s: &Server,
    _name: &str,
    path: &str,
    task: &Value,
) -> Result<Value, Failure> {
    let project = std::path::Path::new(path);
    let mut hashes = json!({});
    for file in task["tests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        hashes[file] = hash_test_file(s, project, file)?;
    }
    Ok(hashes)
}

pub(super) fn write_tasks(
    s: &Server,
    name: &str,
    path: &str,
    slug: &str,
    doc: &str,
) -> Result<(), Failure> {
    let project = Project::open(path.into(), &s.home, name, s.protected.clone())?;
    let dir = directory(&directory(&project.directory(".")?, "specs")?, slug)?;
    crate::platform::atomic_replace_file_at(&dir, "tasks.md", doc.as_bytes(), None, true)
        .map_err(internal)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn hashed(s: &Server, project: &std::path::Path, files: &[&str]) -> Result<Value, Failure> {
        hash_tests(s, "demo", project.to_str().unwrap(), &json!({"tests": files}))
    }

    /// `<root>/home` is PPM's folder, `<root>/proj` the project and `<root>/sibling` the repo beside it.
    fn layout() -> (tempfile::TempDir, Server, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let s = crate::test_server(root.path().join("home"));
        let proj = root.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(root.path().join("sibling/src")).unwrap();
        (root, s, proj)
    }

    #[tokio::test]
    async fn a_task_file_in_a_sibling_repository_is_hashed_like_ts() {
        let (root, s, proj) = layout();
        std::fs::write(root.path().join("sibling/src/a_tests.rs"), b"sibling").unwrap();
        std::fs::write(proj.join("in.rs"), b"inside").unwrap();
        let got = hashed(&s, &proj, &["../sibling/src/a_tests.rs", "in.rs", "../sibling/src/missing.rs", "../sibling"]).unwrap();
        assert_eq!(got["../sibling/src/a_tests.rs"], sha(b"sibling"));
        assert_eq!(got["in.rs"], sha(b"inside"));
        // TS `hashFile` answers null for anything it cannot read: a missing file or a directory.
        assert!(got["../sibling/src/missing.rs"].is_null());
        assert!(got["../sibling"].is_null());
    }

    #[tokio::test]
    async fn an_absolute_task_file_nests_in_the_project_and_dots_stop_at_the_root_like_ts_join() {
        let (_root, s, proj) = layout();
        std::fs::create_dir_all(proj.join("etc")).unwrap();
        std::fs::write(proj.join("etc/hosts"), b"nested").unwrap();
        let got = hashed(&s, &proj, &["/etc/hosts", "../../../../../../../../../../../../nonexistent-p86"]).unwrap();
        assert_eq!(got["/etc/hosts"], sha(b"nested"));
        assert!(got["../../../../../../../../../../../../nonexistent-p86"].is_null());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlink_out_of_the_project_is_followed_like_ts() {
        let (root, s, proj) = layout();
        std::fs::write(root.path().join("sibling/real.rs"), b"linked").unwrap();
        std::os::unix::fs::symlink(root.path().join("sibling/real.rs"), proj.join("link.rs")).unwrap();
        let got = hashed(&s, &proj, &["link.rs"]).unwrap();
        assert_eq!(got["link.rs"], sha(b"linked"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ppms_own_folder_and_credential_directories_stay_refused() {
        let (root, s, proj) = layout();
        std::fs::write(root.path().join("home/note.txt"), b"private").unwrap();
        std::fs::create_dir_all(root.path().join("sibling/.cloudflared")).unwrap();
        std::fs::write(root.path().join("sibling/.cloudflared/cert.pem"), b"cert").unwrap();
        std::os::unix::fs::symlink(root.path().join("home/note.txt"), proj.join("via-link.txt")).unwrap();
        for file in ["../home/note.txt", "../home/ppm-rs.db", "../sibling/.cloudflared/cert.pem", "via-link.txt"] {
            let err = hashed(&s, &proj, &[file]).unwrap_err();
            assert_eq!(err.0, StatusCode::FORBIDDEN, "{file}");
        }
    }
}
