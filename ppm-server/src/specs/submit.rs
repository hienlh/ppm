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
    Ok(api::ok(approve_and_tell(s, name, slug, phase, tell, None).await?))
}

pub(super) async fn approve_and_tell(
    s: Server,
    name: String,
    slug: String,
    phase: String,
    tell: bool,
    by: Option<Value>,
) -> Result<Value, Failure> {
    let server = s.clone();
    let project = name.clone();
    let stage = phase.clone();
    let result = api::db(server.clone(), move |db| {
        apply_with_by(db, &server, &project, &slug, &stage, true, by)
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
    Ok(result)
}

/// ppm-rs improvement (docs/deviations.md): the spec chat says its UI drawing is ready. PPM holds
/// it for the project's approving manager chat and wakes it, as for a submitted document, or tells
/// the user when there is none. `Err` carries a refusal for the chat.
pub(super) fn submit_drawing(
    s: &Server,
    name: &str,
    path: &str,
    slug: &str,
) -> Result<Result<String, String>, Failure> {
    let input = read::load(s, name, path, slug)?;
    let view = tokio::runtime::Handle::current().block_on(read::view(input))?;
    match view["drawing"].as_str() {
        Some("not-needed") => {
            return Ok(Err(
                "The requirements do not say \"UI: yes\", so this spec has no drawing.".into(),
            ))
        }
        Some("missing") => {
            return Ok(Err(
                "The drawing has no files yet: call spec_open_design and draw the screens first.".into(),
            ))
        }
        Some("approved") => return Ok(Ok("The drawing is already approved.".into())),
        _ => {}
    }
    super::manager_hold::on_spec_submitted(
        s.clone(),
        name.to_owned(),
        path.to_owned(),
        slug.to_owned(),
        "drawing".to_owned(),
        view,
    );
    Ok(Ok("The drawing is submitted: PPM shows it for approval. Write design.md meanwhile; it can be approved only after the drawing.".into()))
}

pub(super) fn apply(
    db: &mut rusqlite::Connection,
    s: &Server,
    name: &str,
    slug: &str,
    phase: &str,
    approve: bool,
) -> Result<Value, Failure> {
    apply_with_by(db, s, name, slug, phase, approve, None)
}

pub(super) fn apply_with_by(
    db: &mut rusqlite::Connection,
    s: &Server,
    name: &str,
    slug: &str,
    phase: &str,
    approve: bool,
    by: Option<Value>,
) -> Result<Value, Failure> {
    let path = api::project_path(db, name)?;
    if approve && phase == "drawing" {
        let state_lock = super::lock_state();
        let mut input = read::load(s, name, &path, slug)?;
        if input["state"]["designSlug"]
            .as_str()
            .filter(|v| !v.is_empty())
            .is_none()
        {
            return Err(Failure(
                StatusCode::CONFLICT,
                "This spec has no drawing yet.".into(),
            ));
        }
        let Some(hash) = input["drawingHash"].as_str().map(str::to_owned) else {
            return Err(Failure(
                StatusCode::CONFLICT,
                "The drawing has no files yet.".into(),
            ));
        };
        let now = format!("{:.3}", jiff::Timestamp::now());
        input["state"]["approvals"]["drawing"] = json!({"hash": hash, "at": now});
        input["state"]["updatedAt"] = json!(now);
        let state = input["state"].clone();
        let handle = tokio::runtime::Handle::current();
        let spec = handle.block_on(read::view(input))?;
        tasks::persist(s, &path, slug, &state)?;
        drop(state_lock);
        let _ = s
            .events
            .send(json!({"type":"spec:changed","projectName":name,"slug":slug}).to_string());
        return Ok(json!({"message":"Drawing approved.","spec":spec}));
    }
    if !matches!(phase, "requirements" | "design" | "tasks") {
        return Err(api::bad("Unknown phase"));
    }
    let state_lock = super::lock_state();
    let mut input = read::load(s, name, &path, slug)?;
    input["format"] = json!(if approve { "approve" } else { "submit" });
    input["phase"] = json!(phase);
    if let Some(by) = by {
        input["by"] = by;
    }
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
        match crate::platform::create_new_file_at(&dir, filename.as_str(), 0o644) {
            Ok(mut f) => {
                let text =
                    template.replace("${title}", state["title"].as_str().unwrap_or_default());
                f.write_all(text.as_bytes()).map_err(internal)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(internal(e)),
        }
        input = read::load(s, name, &path, slug)?;
    }
    input["state"] = state.clone();
    input["format"] = Value::Null;
    let spec = handle.block_on(read::view(input))?;
    tasks::persist(s, &path, slug, &state)?;
    drop(state_lock);
    let _ = s
        .events
        .send(json!({"type":"spec:changed","projectName":name,"slug":slug}).to_string());
    if !approve && !approved {
        super::manager_hold::on_spec_submitted(
            s.clone(),
            name.to_owned(),
            path.clone(),
            slug.to_owned(),
            phase.to_owned(),
            spec.clone(),
        );
    }
    if approved && phase == "tasks" {
        testing::baseline(s, name, slug, &path, &spec);
    }
    let message = if approved {
        format!("{phase} approved.")
    } else {
        format!("{phase} is submitted: PPM shows it to the user. Stop here and wait — the approval or the requested changes arrive as the user's next message.")
    };
    Ok(json!({"message":message,"spec":spec}))
}

pub(super) async fn undo_manager(
    State(s): State<Server>,
    Path((name, slug, phase)): Path<(String, String, String)>,
) -> api::Reply {
    ensure_project(&s, &name).await?;
    if !matches!(phase.as_str(), "requirements" | "design" | "tasks") {
        return Err(api::bad("Unknown phase"));
    }
    undo(s, name, UndoTarget::Phase { slug, phase }).await
}

enum UndoTarget {
    Phase { slug: String, phase: String },
    Record(i64),
}

pub(super) async fn undo_action(
    State(s): State<Server>,
    Path((name, raw)): Path<(String, String)>,
) -> api::Reply {
    let id = raw
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && v.fract() == 0.0 && *v > 0.0)
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "Unknown action".into()))?;
    undo(s, name, UndoTarget::Record(id as i64)).await
}

async fn undo(s: Server, name: String, target: UndoTarget) -> api::Reply {
    api::db(s.clone(), move |db| {
        let state_lock = super::lock_state();
        let path = db.query_row("SELECT path FROM projects WHERE name=?",[&name],|r|r.get::<_,String>(0))
            .optional()?.ok_or_else(||Failure(StatusCode::NOT_FOUND,match target {
                UndoTarget::Record(_)=>format!("No project named \"{name}\""),
                _=>format!("Project not found: {name}"),
            }))?;
        let (slug,phase,record)=match target {
            UndoTarget::Phase{slug,phase}=>(slug,phase,None),
            UndoTarget::Record(id)=>{
                let (slug,action,phase,undone)=db.query_row("SELECT spec_slug,action,phase,undone_at FROM manager_approvals WHERE id=? AND project_key=?",rusqlite::params![id,path],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<i64>>(3)?))).optional()?.ok_or_else(||Failure(StatusCode::NOT_FOUND,"Unknown action".into()))?;
                let phase=phase.filter(|s|!s.is_empty() && action=="approve").ok_or_else(||Failure(StatusCode::CONFLICT,"Only an approval can be taken back; the rest is done in the Spec pane.".into()))?;
                if undone.is_some() {return Err(Failure(StatusCode::CONFLICT,"That approval was already taken back.".into()));}
                if phase=="drawing" {return Err(Failure(StatusCode::CONFLICT,"A drawing's approval is taken back by changing the drawing or approving it again in the Spec pane.".into()));}
                (slug,phase,Some(id))
            }
        };
        let mut input = read::load(&s, &name, &path, &slug)?;
        let handle = tokio::runtime::Handle::current();
        let view = handle.block_on(read::view(input.clone()))?;
        let state = &mut input["state"];
        let approval = &state["approvals"][&phase];
        let conflict = |text: String| Failure(StatusCode::CONFLICT, text);
        if approval.is_null() { return Err(conflict(format!("{phase} is not approved."))); }
        if approval["by"]["kind"] != "manager" {
            return Err(conflict(format!("{phase} was approved by you, not by the manager.")));
        }
        if view["phases"][&phase]["status"] != "approved" {
            return Err(conflict(format!("{phase} changed after it was approved; it already waits for a new approval.")));
        }
        let later: Vec<_> = view["order"].as_array().into_iter().flatten().filter_map(Value::as_str)
            .skip_while(|p| *p != phase).skip(1).filter(|p| !state["approvals"][p].is_null()).collect();
        if !later.is_empty() {
            let (verb, pronoun) = if later.len()==1 { ("was","that") } else { ("were","those") };
            return Err(conflict(format!("{} {verb} approved after it; take {pronoun} back first.", later.join(" and "))));
        }
        let hash = approval["hash"].clone();
        if phase == "tasks" {
            if state["tasks"].as_object().is_some_and(|v| !v.is_empty()) || state["run"]["active"] == true {
                return Err(conflict("Tasks have already run; this approval can no longer be taken back.".into()));
            }
            if s.spec_runs.active(&name,&slug).iter().any(|k| k=="baseline") {
                return Err(conflict("The suite's baseline is running; try again when it has finished.".into()));
            }
            if let Some(fields) = state.as_object_mut() { fields.remove("baseline"); fields.remove("suite"); }
        }
        state["approvals"].as_object_mut().unwrap().remove(&phase);
        state["submitted"][&phase] = hash;
        state["updatedAt"] = json!(format!("{:.3}",jiff::Timestamp::now()));
        let saved = state.clone();
        let spec = handle.block_on(read::view(input))?;
        // The record and the state file go together, in a transaction that holds no render.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let recorded = tx.execute(
            "UPDATE manager_approvals SET undone_at=?4 WHERE id=(SELECT id FROM manager_approvals
             WHERE project_key=?1 AND spec_slug=?2 AND phase=?3 AND (?5 IS NULL OR id=?5) AND action='approve' AND undone_at IS NULL
             ORDER BY at DESC,id DESC LIMIT 1)",
            rusqlite::params![path, slug, phase, jiff::Timestamp::now().as_millisecond(),record],
        )? != 0;
        tasks::persist(&s,&path,&slug,&saved)?;
        tx.commit()?;
        drop(state_lock);
        let _ = s.events.send(json!({"type":"spec:changed","projectName":name,"slug":slug}).to_string());
        if recorded {
            let _ = s.events.send(json!({"type":"assistant:manager_spec_actions_changed","projectName":name}).to_string());
            if let (Some(id), Some(file)) = (spec["sessionId"].as_str(), spec["phases"][&phase]["file"].as_str()) {
                let text = format!("The user took back the manager's approval of {file}: it waits for the user's review again. Stop work that depends on it and wait.");
                tokio::spawn(crate::chat::socket::send_project_turn(s, name, id.to_owned(), text));
            }
        }
        let mut response=json!({"message":format!("{phase} is waiting for your approval again.")});
        if record.is_none(){response["spec"]=spec;}
        Ok(api::ok(response))
    }).await
}
