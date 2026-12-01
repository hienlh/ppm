use super::*;

pub(super) async fn route(
    State(s): State<Server>,
    Path((name, slug, phase)): Path<(String, String, String)>,
) -> api::Reply {
    let result = api::db(s.clone(), move |db| {
        apply(db, &s, &name, &slug, &phase, false)
    })
    .await?;
    Ok(api::ok(result))
}

pub(super) async fn approve(
    State(s): State<Server>,
    Path((name, slug, phase)): Path<(String, String, String)>,
    raw: Bytes,
) -> api::Reply {
    let tell = serde_json::from_slice::<Value>(&raw).unwrap_or(Value::Null)["continue"] == true;
    let server = s.clone();
    let project = name.clone();
    let stage = phase.clone();
    let result = api::db(server.clone(), move |db| {
        apply(db, &server, &project, &slug, &stage, true)
    })
    .await?;
    if tell {
        let view = &result["spec"];
        if let Some(session) = view["sessionId"].as_str() {
            let session = session.to_owned();
            let message =
                read::view(json!({"format":"approvalMessage","view":view,"phase":phase})).await?;
            if let Some(text) = message.as_str().map(str::to_owned) {
                tokio::spawn(crate::chat::socket::send_project_turn(
                    s, name, session, text,
                ));
            }
        }
    }
    Ok(api::ok(result))
}

pub(super) fn apply(
    db: &mut rusqlite::Connection,
    s: &Server,
    name: &str,
    slug: &str,
    phase: &str,
    approve: bool,
) -> Result<Value, Failure> {
    if !matches!(phase, "requirements" | "design" | "tasks") {
        return Err(api::bad("Unknown phase"));
    }
    let path = api::project_path(db, &name)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut input = read::load(&s, &name, &path, &slug)?;
    input["format"] = json!(if approve { "approve" } else { "submit" });
    input["phase"] = json!(phase);
    let handle = tokio::runtime::Handle::current();
    let mut decision = handle.block_on(read::view(input.clone()))?;
    if let Some(reason) = decision["error"].as_str() {
        return Err(Failure(StatusCode::CONFLICT, reason.to_owned()));
    }
    let mut state = decision["state"].take();
    state["updatedAt"] = json!(format!("{:.3}", jiff::Timestamp::now()));
    let approved = decision["approved"] == true;
    if let Some(next) = decision["next"].as_str() {
        let project = Project::open(path.clone().into(), &s.home, name, s.protected.clone())?;
        let dir = directory(&directory(&project.directory(".")?, "specs")?, slug)?;
        let template = match next {
            "requirements" => include_str!("requirements.md"),
            "design" => include_str!("design.md"),
            "tasks" => include_str!("tasks.md"),
            _ => return Err(internal("Invalid next spec phase")),
        };
        let filename = format!("{next}.md");
        match openat(
            &dir,
            filename.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o644),
        ) {
            Ok(fd) => {
                let text =
                    template.replace("${title}", state["title"].as_str().unwrap_or_default());
                File::from(fd)
                    .write_all(text.as_bytes())
                    .map_err(internal)?;
            }
            Err(rustix::io::Errno::EXIST) => {}
            Err(e) => return Err(internal(e)),
        }
        input = read::load(s, name, &path, slug)?;
    }
    input["state"] = state.clone();
    input["format"] = Value::Null;
    let spec = handle.block_on(read::view(input))?;
    let dir = state_dir(&s, &path);
    fs::create_dir_all(&dir).map_err(internal)?;
    let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(internal)?;
    serde_json::to_writer(&mut temp, &state).map_err(internal)?;
    temp.persist(dir.join(format!("{slug}.json")))
        .map_err(internal)?;
    tx.commit()?;
    let _ = s
        .events
        .send(json!({"type":"spec:changed","projectName":name,"slug":slug}).to_string());
    let message = if approved {
        format!("{phase} approved.")
    } else {
        format!("{phase} is submitted: PPM shows it to the user. Stop here and wait — the approval or the requested changes arrive as the user's next message.")
    };
    Ok(json!({"message":message,"spec":spec}))
}
