use super::*;

pub(super) async fn reset(
    State(s): State<Server>,
    Path((name, slug, id)): Path<(String, String, String)>,
) -> api::Reply {
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(api::bad("Unknown task"));
    }
    let view = api::db(s.clone(), move |db| {
        let path = api::project_path(db, &name)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut input = read::load(&s, &name, &path, &slug)?;
        let state = &mut input["state"];
        let changed = state["tasks"]
            .as_object_mut()
            .and_then(|tasks| tasks.remove(&id))
            .is_some();
        if changed {
            state["updatedAt"] = json!(format!("{:.3}", jiff::Timestamp::now()));
        }
        let handle = tokio::runtime::Handle::current();
        let view = handle.block_on(read::view(input.clone()))?;
        if changed {
            let dir = state_dir(&s, &path);
            let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(internal)?;
            serde_json::to_writer(&mut temp, &input["state"]).map_err(internal)?;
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
    .await?;
    Ok(api::ok(view))
}
