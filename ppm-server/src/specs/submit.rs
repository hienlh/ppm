use super::*;

pub(super) async fn route(
    State(s): State<Server>,
    Path((name, slug, phase)): Path<(String, String, String)>,
) -> api::Reply {
    let result = api::db(s.clone(), move |db| apply(db, &s, &name, &slug, &phase)).await?;
    Ok(api::ok(result))
}

pub(super) fn apply(
    db: &mut rusqlite::Connection,
    s: &Server,
    name: &str,
    slug: &str,
    phase: &str,
) -> Result<Value, Failure> {
    if !matches!(phase, "requirements" | "design" | "tasks") {
        return Err(api::bad("Unknown phase"));
    }
    let path = api::project_path(db, &name)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut input = read::load(&s, &name, &path, &slug)?;
    input["format"] = json!("submit");
    input["phase"] = json!(phase);
    let handle = tokio::runtime::Handle::current();
    let mut decision = handle.block_on(read::view(input.clone()))?;
    if let Some(reason) = decision["error"].as_str() {
        return Err(Failure(StatusCode::CONFLICT, reason.to_owned()));
    }
    let mut state = decision["state"].take();
    state["updatedAt"] = json!(format!("{:.3}", jiff::Timestamp::now()));
    let quick = decision["quick"] == true;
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
    let message = if quick {
        format!("{phase} approved.")
    } else {
        format!("{phase} is submitted: PPM shows it to the user. Stop here and wait — the approval or the requested changes arrive as the user's next message.")
    };
    Ok(json!({"message":message,"spec":spec}))
}
