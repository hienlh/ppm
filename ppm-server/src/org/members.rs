use super::*;
pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/org/agents", post(agent))
        .route("/api/org/members", post(add))
        .route("/api/org/members/{id}", patch(update).delete(remove))
        .route("/api/org/members/{id}/archive", post(archive))
        .route("/api/org/members/{id}/restore", post(restore))
}
const TITLE: &str = "A title is required, one line of at most 60 characters";
fn icon(v: &Value) -> Result<&str, Failure> {
    if v.is_null() {
        return Ok("bot");
    }
    let v = v.as_str().unwrap_or("");
    if ICONS.contains(&v) {
        Ok(v)
    } else {
        Err(api::bad("That icon is not one an agent can carry"))
    }
}
pub(crate) fn canonical(db: &Connection, id: &str) -> Result<String, Failure> {
    Ok(db.query_row(
        "SELECT coalesce((SELECT thread_id FROM codex_sessions WHERE id=?1),?1)",
        [id],
        |r| r.get(0),
    )?)
}
pub(crate) fn row_optional(db: &Connection, id: &str) -> Result<Option<Value>, Failure> {
    Ok(db.query_row("SELECT * FROM org_members WHERE session_id IN (?1,(SELECT id FROM codex_sessions WHERE thread_id=?1),(SELECT thread_id FROM codex_sessions WHERE id=?1))",[id],|r|Ok(json!({
        "sessionId":r.get::<_,String>("session_id")?,"projectKey":r.get::<_,String>("project_key")?,
        "providerId":r.get::<_,String>("provider_id")?,"title":r.get::<_,String>("title")?,"icon":r.get::<_,String>("icon")?,
        "superiorSessionId":r.get::<_,Option<String>>("superior_session_id")?,"departmentId":r.get::<_,Option<String>>("department_id")?,
        "createdByKind":r.get::<_,String>("created_by_kind")?,"createdBySession":r.get::<_,Option<String>>("created_by_session")?,
        "createdAt":r.get::<_,i64>("created_at")?,"updatedAt":r.get::<_,i64>("updated_at")?,"archivedAt":r.get::<_,Option<i64>>("archived_at")?
    }))).optional()?)
}
pub(super) fn row(db: &Connection, id: &str) -> Result<Value, Failure> {
    row_optional(db, id)?.ok_or_else(|| missing("That chat is not an agent"))
}
pub(super) fn capacity(db: &Connection, key: &str, name: &str) -> Result<(), Failure> {
    if db.query_row(
        "SELECT COUNT(*) FROM org_members WHERE project_key=? AND archived_at IS NULL",
        [key],
        |r| r.get::<_, i64>(0),
    )? >= 20
    {
        return Err(conflict(format!("{name} already has 20 agents")));
    }
    Ok(())
}
pub(super) fn department(db: &Connection, key: &str, req: Option<String>) -> Result<Option<String>, Failure> {
    if let Some(id) = &req {
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM org_departments WHERE id=? AND project_key=? AND archived_at IS NULL)",params![id,key],|r|r.get::<_,bool>(0))?{return Err(missing("No such department in this project"));}
    }
    Ok(req)
}
pub(super) fn superior(
    db: &Connection,
    key: &str,
    id: &str,
    req: Option<String>,
) -> Result<Option<String>, Failure> {
    let Some(req) = req.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let target = canonical(db, &req)?;
    if target == id {
        return Err(api::bad("An agent cannot report to itself"));
    }
    if crate::collab::is_assistant_session(db, &target)? {
        return Ok(Some(target));
    }
    let manager: Option<String> = db
        .query_row(
            "SELECT session_id FROM manager_chats WHERE project_key=?",
            [key],
            |r| r.get(0),
        )
        .optional()?
        .map(|s: String| canonical(db, &s))
        .transpose()?;
    if manager.as_deref() == Some(id) {
        return Err(api::bad(
            "A project's manager chat reports only to the PPM Assistant",
        ));
    }
    if manager.as_ref() == Some(&target) {
        return Ok(Some(target));
    }
    let error = || {
        api::bad("A superior must be an agent of the same project, its manager chat or the PPM Assistant")
    };
    let mut member = row(db, &target).map_err(|_| error())?;
    if member["projectKey"] != key || !member["archivedAt"].is_null() {
        return Err(error());
    }
    let mut seen = std::collections::HashSet::new();
    while let Some(up) = member["superiorSessionId"].as_str() {
        let up = canonical(db, up)?;
        if up == id || !seen.insert(up.clone()) {
            return Err(api::bad(
                "That would make the agent report to one of its own reports",
            ));
        }
        if manager.as_ref() == Some(&up) {
            break;
        }
        let Ok(next) = row(db, &up) else { break };
        member = next;
    }
    Ok(Some(target))
}

#[derive(Clone, Debug, Default)]
pub(crate) struct MemberUpdateInput {
    pub title: Option<Value>,
    pub icon: Option<Value>,
    pub superior_session_id: Option<Option<String>>,
    pub department_id: Option<Option<String>>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct MemberUpdatePatch {
    pub title: Option<String>,
    pub icon: Option<String>,
    pub superior_session_id: Option<Option<String>>,
    pub department_id: Option<Option<String>>,
}

/// Validates and normalizes every field of a member update without writing (`org.planMemberUpdate`).
pub(crate) fn plan_update(
    db: &Connection,
    session_id: &str,
    input: &MemberUpdateInput,
) -> Result<(Value, MemberUpdatePatch), Failure> {
    require(db)?;
    let member = row(db, session_id)?;
    let key = member["projectKey"].as_str().unwrap_or("");
    let id = canonical(db, member["sessionId"].as_str().unwrap_or(""))?;
    let mut patch = MemberUpdatePatch::default();
    if let Some(ref v) = input.title {
        patch.title = Some(label(v, 60, TITLE)?);
    }
    if let Some(ref v) = input.icon {
        patch.icon = Some(icon(v)?.to_owned());
    }
    if let Some(ref sup) = input.superior_session_id {
        patch.superior_session_id = Some(superior(db, key, &id, sup.clone())?);
    }
    if let Some(ref dep) = input.department_id {
        patch.department_id = Some(department(db, key, dep.clone())?);
    }
    Ok((member, patch))
}

/// Applies a validated patch in the caller's transaction (`org.updateMember`), returning whether anything changed.
pub(crate) fn apply_patch_in_tx(
    tx: &rusqlite::Transaction<'_>,
    stored_session_id: &str,
    patch: &MemberUpdatePatch,
) -> Result<bool, Failure> {
    let mut sets: Vec<&'static str> = Vec::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(ref t) = patch.title {
        sets.push("title=?");
        values.push(t.clone().into());
    }
    if let Some(ref ic) = patch.icon {
        sets.push("icon=?");
        values.push(ic.clone().into());
    }
    if let Some(ref sup) = patch.superior_session_id {
        sets.push("superior_session_id=?");
        values.push(match sup {
            Some(s) => s.clone().into(),
            None => rusqlite::types::Value::Null,
        });
    }
    if let Some(ref dep) = patch.department_id {
        sets.push("department_id=?");
        values.push(match dep {
            Some(d) => d.clone().into(),
            None => rusqlite::types::Value::Null,
        });
    }
    if sets.is_empty() {
        return Ok(false);
    }
    sets.push("updated_at=?");
    values.push(jiff::Timestamp::now().as_millisecond().into());
    values.push(stored_session_id.to_owned().into());
    let sql = format!("UPDATE org_members SET {} WHERE session_id=?", sets.join(","));
    tx.execute(&sql, rusqlite::params_from_iter(values))?;
    Ok(true)
}
fn links(b: &Value) -> Result<(Option<String>, Option<String>), Failure> {
    Ok((
        optional_id(
            b,
            "superiorSessionId",
            "superiorSessionId is not a session id",
        )?,
        optional_id(b, "departmentId", "departmentId is not an id")?,
    ))
}
async fn agent(State(s): State<Server>, raw: Bytes) -> Result<(StatusCode, Json<Value>), Failure> {
    create(s, body(&raw)?, true).await
}
async fn add(State(s): State<Server>, raw: Bytes) -> Result<(StatusCode, Json<Value>), Failure> {
    create(s, body(&raw)?, false).await
}
async fn create(s: Server, b: Value, new_chat: bool) -> Result<(StatusCode, Json<Value>), Failure> {
    let name = b["project"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| api::bad("project is required"))?
        .to_owned();
    if new_chat && b["providerId"].as_str().unwrap_or("").is_empty() {
        return Err(api::bad("providerId is required"));
    }
    if !new_chat && !id_ok(b["sessionId"].as_str().unwrap_or("")) {
        return Err(api::bad("sessionId is required"));
    }
    let (up, dept) = links(&b)?;
    if new_chat && b.get("firstMessage").is_some() && !b["firstMessage"].is_string() {
        return Err(api::bad("firstMessage must be text"));
    }
    if b.get("providerId").is_some()
        && !matches!(b["providerId"].as_str(), Some("claude" | "codex" | "antigravity" | "cursor"))
    {
        return Err(api::bad("providerId is not a provider PPM knows"));
    }
    let first = b["firstMessage"].as_str().unwrap_or("").trim().to_owned();
    if new_chat && first.encode_utf16().count() > 20000 {
        return Err(api::bad(
            "The first message may be at most 20000 characters",
        ));
    }
    let project_name = name.clone();
    let member=api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;require(&tx)?;
        let key=project(&tx,&name)?;
        let (id,provider)=if new_chat{
            let title=label(&b["title"],60,TITLE)?;
            let provider=b["providerId"].as_str().unwrap();
            (crate::schedules::insert_provider_session(&tx,&name,&title,provider)?.0,provider.to_string())
        }else{
            let sid=b["sessionId"].as_str().unwrap();
            let facts:Option<(String,bool)>=tx.query_row("SELECT s.project,EXISTS(SELECT 1 FROM session_designs WHERE session_id=s.id) FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id WHERE (s.id=?1 OR c.thread_id=?1) AND s.id NOT IN (SELECT id FROM internal_chats)",[sid],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            let (owner,design)=facts.ok_or_else(||missing(format!("No chat with that id in {name}")))?;
            if owner=="__assistant__"{return Err(api::bad("A PPM Assistant session cannot be an agent"));}
            if design{return Err(api::bad("A design chat cannot be an agent"));}
            if owner!=name{return Err(api::bad(format!("That chat belongs to another project, not {name}")));}
            let id=canonical(&tx,sid)?;let provider=crate::basic::sessions::row_provider(&tx,&id).to_string();(id,provider)
        };
        if row(&tx,&id).is_ok(){return Err(conflict("That chat is already an agent"));}
        capacity(&tx,&key,&name)?;
        let now=jiff::Timestamp::now().as_millisecond();
        tx.execute("INSERT INTO org_members VALUES(?,?,?,?,?,?,?,'user',NULL,?,?,NULL)",params![id,provider,key,label(&b["title"],60,TITLE)?,icon(&b["icon"])?,superior(&tx,&key,&id,up)?,department(&tx,&key,dept)?,now,now])?;
        if new_chat{tx.execute("INSERT OR REPLACE INTO session_titles(session_id,title) VALUES(?,?)",params![id,label(&b["title"],60,TITLE)?])?;}
        let member=row(&tx,&id)?;tx.commit()?;Ok(member)
    }).await?;
    changed(&s, std::slice::from_ref(&project_name));
    let id = member["sessionId"].clone();
    let result = if new_chat {
        let _=s.events.send(json!({"type":"session:created","sessionId":id,"providerId":member["providerId"],"projectName":project_name,"title":member["title"],"spawnedBy":null,"depth":0,"createdAt":format!("{:.3}",jiff::Timestamp::now())}).to_string());
        let sent = if first.is_empty() {
            Value::Null
        } else {
            match crate::chat::socket::send_project_turn(
                s,
                project_name,
                id.as_str().unwrap().into(),
                first,
            )
            .await
            {
                Ok(_) => json!({"sent":true}),
                Err(e) => json!({"sent":false,"error":e.1}),
            }
        };
        json!({"member":member,"sessionId":id,"firstMessage":sent})
    } else {
        json!({"member":member})
    };
    Ok((StatusCode::CREATED, api::ok(result)))
}
async fn update(State(s): State<Server>, Path(id): Path<String>, raw: Bytes) -> Reply {
    if !id_ok(&id) {
        return Err(api::bad("Invalid session id"));
    }
    let b = body(&raw)?;
    let (up, dept) = links(&b)?;
    api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        require(&tx)?;
        let m = row(&tx, &id)?;
        let key = m["projectKey"].as_str().unwrap();
        let id = m["sessionId"].as_str().unwrap();
        let name = project_name(&tx, key)?;
        let mut edit = false;
        for (field, column) in [
            ("title", "title"),
            ("icon", "icon"),
            ("superiorSessionId", "superior_session_id"),
            ("departmentId", "department_id"),
        ] {
            if let Some(v) = b.get(field) {
                let val = match field {
                    "title" => Some(label(v, 60, TITLE)?),
                    "icon" => Some(icon(v)?.into()),
                    "superiorSessionId" => superior(&tx, key, id, up.clone())?,
                    _ => department(&tx, key, dept.clone())?,
                };
                tx.execute(
                    &format!("UPDATE org_members SET {column}=?,updated_at=? WHERE session_id=?"),
                    params![val, jiff::Timestamp::now().as_millisecond(), id],
                )?;
                edit = true;
            }
        }
        let result = row(&tx, id)?;
        tx.commit()?;
        if edit {
            changed(&s, &[name]);
        }
        Ok(api::ok(json!({"member":result})))
    })
    .await
}
async fn archive(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    lifecycle(s, id, "archive").await
}
async fn restore(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    lifecycle(s, id, "restore").await
}
async fn remove(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    lifecycle(s, id, "remove").await
}
async fn lifecycle(s: Server, id: String, action: &'static str) -> Reply {
    if !id_ok(&id) {
        return Err(api::bad("Invalid session id"));
    }
    api::db(s.clone(), move |db| {
        let (data, name) = lifecycle_tx(db, &id, action)?;
        changed(&s, &[name]);
        Ok(api::ok(data))
    })
    .await
}
/// Archive, restore or remove one member in one transaction; answers the reply data and the
/// project's name. Archiving moves those who reported to it up to its superior.
pub(crate) fn lifecycle_tx(db: &mut Connection, id: &str, action: &str) -> Result<(Value, String), Failure> {
    let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;require(&tx)?;
    let m=row(&tx,id)?;let key=m["projectKey"].as_str().unwrap();let name=project_name(&tx,key)?;
    let id=m["sessionId"].as_str().unwrap();let now=jiff::Timestamp::now().as_millisecond();
    let archived=!m["archivedAt"].is_null();
    if (archived && action=="archive") || (!archived && action=="restore"){return Ok((json!({"member":m}),name));}
    let up=m["superiorSessionId"].as_str().map(str::to_owned);
    if action=="restore"{
        capacity(&tx,key,&name)?;
        let up=superior(&tx,key,id,up).ok().flatten();let dept=department(&tx,key,m["departmentId"].as_str().map(str::to_owned)).ok().flatten();
        tx.execute("UPDATE org_members SET archived_at=NULL,updated_at=?,superior_session_id=?,department_id=? WHERE session_id=?",params![now,up,dept,id])?;
    }else{
        if !tx.query_row("SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=? AND session_id=?)",params![key,id],|r|r.get::<_,bool>(0))?{
            let parent=up.filter(|up|row(&tx,up).is_ok_and(|p|p["archivedAt"].is_null() && p["projectKey"]==key));
            tx.execute("UPDATE org_members SET superior_session_id=?,updated_at=? WHERE superior_session_id=?",params![parent,now,id])?;
            tx.execute("UPDATE org_departments SET head_session_id=NULL WHERE head_session_id=?",[id])?;
        }
        if action=="remove"{tx.execute("DELETE FROM org_members WHERE session_id=?",[id])?;}else{tx.execute("UPDATE org_members SET archived_at=?,updated_at=? WHERE session_id=?",params![now,now,id])?;}
    }
    let data=if action=="remove"{json!({"removed":true})}else{json!({"member":row(&tx,id)?})};
    tx.commit()?;
    Ok((data,name))
}

pub(super) const ICONS: &[&str] = &[
    "bot",
    "users",
    "user-round",
    "brain",
    "sparkles",
    "zap",
    "git-pull-request",
    "git-branch",
    "git-merge",
    "arrow-up-circle",
    "cloud-upload",
    "bug",
    "flask-conical",
    "code",
    "terminal",
    "database",
    "wrench",
    "send",
    "message-circle",
    "hash",
    "bell",
    "calendar-clock",
    "list-todo",
    "clipboard-list",
    "file-text",
    "search",
    "shield-check",
    "globe",
    "palette",
    "monitor-smartphone",
    "ticket",
    "lightbulb",
    "gauge",
];
