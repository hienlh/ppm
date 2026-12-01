use super::*;

pub(super) async fn reset(
    State(s): State<Server>,
    Path((name, slug, id)): Path<(String, String, String)>,
) -> api::Reply {
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(api::bad("Unknown task"));
    }
    let view = update(s, name, slug, move |state| {
        state["tasks"]
            .as_object_mut()
            .and_then(|tasks| tasks.remove(&id))
            .is_some()
    })
    .await?;
    Ok(api::ok(view))
}

pub(super) async fn stop(
    State(s): State<Server>,
    Path((name, slug)): Path<(String, String)>,
) -> api::Reply {
    let view = update(s, name, slug, |state| {
        state.as_object_mut().unwrap().remove("run");
        true
    })
    .await?;
    Ok(api::ok(json!({"message":"Stopped.","spec":view})))
}

pub(super) async fn update(
    s: Server,
    name: String,
    slug: String,
    apply: impl FnOnce(&mut Value) -> bool + Send + 'static,
) -> Result<Value, Failure> {
    api::db(s.clone(), move |db| {
        let path = api::project_path(db, &name)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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
            let dir = state_dir(&s, &path);
            fs::create_dir_all(&dir).map_err(internal)?;
            let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(internal)?;
            serde_json::to_writer(&mut temp, &state).map_err(internal)?;
            temp.persist(dir.join(format!("{slug}.json")))
                .map_err(internal)?;
        }
        tx.commit()?;
        if changed {
            let _ = s
                .events
                .send(json!({"type":"spec:changed","projectName":name,"slug":slug}).to_string());
        }
        Ok(view)
    })
    .await
}
