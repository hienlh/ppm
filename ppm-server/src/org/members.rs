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
    Ok(crate::basic::sessions::resolve_live_id(db, id)?)
}
pub(crate) fn row_optional(db: &Connection, id: &str) -> Result<Option<Value>, Failure> {
    let aliases = json!(crate::basic::sessions::identity_ids(db, id)?).to_string();
    Ok(db.query_row("SELECT * FROM org_members WHERE session_id IN (SELECT value FROM json_each(?1))",[aliases],|r|Ok(json!({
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

/// The most a new agent's own starting rules may hold, in UTF-8 bytes (one layer's size).
pub(crate) const STARTING_RULES_MAX_BYTES: usize = 4096;

/// `rules` as a request gives it: absent, null or blank is no rules; otherwise text of at most
/// `STARTING_RULES_MAX_BYTES`, trimmed as JS `trim` does.
pub(crate) fn starting_rules_arg(v: &Value) -> Result<Option<String>, Failure> {
    if v.is_null() {
        return Ok(None);
    }
    let text = v
        .as_str()
        .ok_or_else(|| api::bad("rules must be text: the agent's own rules, one per line"))?;
    if text.len() > STARTING_RULES_MAX_BYTES {
        return Err(api::bad("rules may be at most 4 KB: a layer of rules holds no more"));
    }
    let trimmed = super::rules::propose::es_trim(text);
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

/// The chat `sid` names, checked as one that may become an agent of project `name`: its canonical
/// id and provider. Refuses Assistant sessions, design chats, PPM's own chats, another project's
/// chats, and chats that already hold a role.
pub(crate) fn promotable_chat(db: &Connection, name: &str, sid: &str) -> Result<(String, String), Failure> {
    let facts: Option<(String, Option<String>, bool)> = db
        .query_row(
            "SELECT s.id,s.project,EXISTS(SELECT 1 FROM session_designs WHERE session_id=s.id)
               FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id
              WHERE (s.id=?1 OR c.thread_id=?1) AND s.id NOT IN (SELECT id FROM internal_chats)",
            [sid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (row_id, owner, design) = facts.ok_or_else(|| missing(format!("No chat with that id in {name}")))?;
    let owner = owner.unwrap_or_else(|| "__assistant__".into());
    if owner == "__assistant__" {
        return Err(api::bad("A PPM Assistant session cannot be an agent"));
    }
    if design {
        return Err(api::bad("A design chat cannot be an agent"));
    }
    if owner != name {
        return Err(api::bad(format!("That chat belongs to another project, not {name}")));
    }
    let id = canonical(db, sid)?;
    if row(db, &id).is_ok() {
        return Err(conflict("That chat is already an agent"));
    }
    Ok((id, crate::basic::sessions::row_provider(db, &row_id).to_owned()))
}

/// The chat that opened `id` (`create_session`), by the id it goes by; None when nobody did.
pub(crate) fn spawner_of(db: &Connection, id: &str) -> Result<Option<String>, Failure> {
    let parent: Option<String> = db
        .query_row(
            "SELECT p.parent FROM chat_spawns p JOIN chat_sessions s ON s.id=p.child LEFT JOIN codex_sessions c ON c.id=s.id
              WHERE s.id=?1 OR c.thread_id=?1 ORDER BY p.rowid DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    parent.map(|p| canonical(db, &p)).transpose()
}

/// The project's manager chat, by the id it goes by.
pub(crate) fn manager_of(db: &Connection, key: &str) -> Result<Option<String>, Failure> {
    db.query_row("SELECT session_id FROM manager_chats WHERE project_key=?", [key], |r| r.get::<_, String>(0))
        .optional()?
        .map(|m| canonical(db, &m))
        .transpose()
}

/// Whom a chat made an agent reports to when nobody said: the org chat that opened it (the
/// project's manager or one of its active agents), else the project's manager, else nobody (the PPM
/// Assistant). Never a choice `superior` would refuse.
pub(crate) fn default_superior(db: &Connection, key: &str, id: &str) -> Result<Option<String>, Failure> {
    let manager = manager_of(db, key)?;
    if let Some(parent) = spawner_of(db, id)? {
        let is_org = manager.as_deref() == Some(parent.as_str())
            || row_optional(db, &parent)?.is_some_and(|m| m["projectKey"] == key && m["archivedAt"].is_null());
        if is_org && superior(db, key, id, Some(parent.clone())).is_ok() {
            return Ok(Some(parent));
        }
    }
    Ok(manager.filter(|m| m != id))
}

/// What a chat becoming an agent is given. `superior`: `None` asks for `default_superior`;
/// `Some(None)` is no superior (the project's manager, read by the chart); `Some(Some(id))` that chat.
pub(crate) struct Promotion {
    pub title: String,
    pub icon: String,
    pub superior: Option<Option<String>>,
    pub department: Option<String>,
    /// `user`, `session` (an AI chat) or `assistant`.
    pub created_by_kind: &'static str,
    pub created_by_session: Option<String>,
}

/// Inserts `id` as an agent of project `key` after the checks every way in makes (capacity,
/// superior, department) and answers its row. The caller owns the transaction.
pub(crate) fn insert_member(
    db: &Connection,
    name: &str,
    key: &str,
    id: &str,
    provider: &str,
    p: &Promotion,
) -> Result<Value, Failure> {
    capacity(db, key, name)?;
    let asked = match &p.superior {
        Some(s) => s.clone(),
        None => default_superior(db, key, id)?,
    };
    let up = superior(db, key, id, asked)?;
    let dept = department(db, key, p.department.clone())?;
    let now = jiff::Timestamp::now().as_millisecond();
    db.execute(
        "INSERT INTO org_members VALUES(?,?,?,?,?,?,?,?,?,?,?,NULL)",
        params![id, provider, key, p.title, p.icon, up, dept, p.created_by_kind, p.created_by_session, now, now],
    )?;
    row(db, id)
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
    let rules = starting_rules_arg(&b["rules"])?;
    let project_name = name.clone();
    let member=api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;require(&tx)?;
        let key=project(&tx,&name)?;
        let (id,provider)=if new_chat{
            let title=label(&b["title"],60,TITLE)?;
            let provider=b["providerId"].as_str().unwrap();
            (crate::schedules::providers::insert_provider_session(&tx,&name,&title,provider)?.0,provider.to_string())
        }else{
            promotable_chat(&tx,&name,b["sessionId"].as_str().unwrap())?
        };
        // A new chat has nobody who opened it: no superior still means the project's manager. An existing chat
        // with none given reports to whoever opened it (`insert_member` resolves `default_superior`).
        let superior_asked=if new_chat{Some(up)}else{up.map(Some)};
        insert_member(&tx,&name,&key,&id,&provider,&Promotion{
            title:label(&b["title"],60,TITLE)?,icon:icon(&b["icon"])?.to_owned(),superior:superior_asked,department:dept,
            created_by_kind:"user",created_by_session:None,
        })?;
        if new_chat{tx.execute("INSERT OR REPLACE INTO session_titles(session_id,title) VALUES(?,?)",params![id,label(&b["title"],60,TITLE)?])?;}
        // The user's own starting rules: in force at once, recorded as the user's edit.
        if let Some(text)=&rules{
            super::rules::write::check_limits(&tx,"self",&id,text,"")?;
            super::rules::write::write_user_layer_tx(&tx,"self",&id,text,"user_edit",jiff::Timestamp::now().as_millisecond())?;
        }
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
        let aliases = json!(crate::basic::sessions::identity_ids(&tx, id)?).to_string();
        if !tx.query_row("SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=? AND session_id IN (SELECT value FROM json_each(?)))",params![key,aliases],|r|r.get::<_,bool>(0))?{
            let parent=up.filter(|up|row(&tx,up).is_ok_and(|p|p["archivedAt"].is_null() && p["projectKey"]==key));
            tx.execute("UPDATE org_members SET superior_session_id=?,updated_at=? WHERE superior_session_id IN (SELECT value FROM json_each(?))",params![parent,now,aliases])?;
            tx.execute("UPDATE org_departments SET head_session_id=NULL WHERE head_session_id IN (SELECT value FROM json_each(?))",[&aliases])?;
        }
        if action=="remove"{tx.execute("DELETE FROM org_members WHERE session_id=?",[id])?;}else{tx.execute("UPDATE org_members SET archived_at=?,updated_at=? WHERE session_id=?",params![now,now,id])?;}
    }
    let data=if action=="remove"{json!({"removed":true})}else{json!({"member":row(&tx,id)?})};
    tx.commit()?;
    Ok((data,name))
}

pub(crate) const ICONS: &[&str] = &[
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    fn seed(server: &Server) {
        let c = crate::storage::open_db_file(&server.home, &server.db_file, Some(server.db_id)).unwrap();
        c.execute_batch(
            "INSERT INTO projects(path,name,sort_order) VALUES('/p/a','a',0);
             INSERT INTO settings(key,value) VALUES('agent_org','{\"enabled\":true}');
             INSERT INTO chat_sessions(id,project,title,created) VALUES
               ('mgr','a','QL a','2026-01-01T00:00:00Z'),('ag','a','Ops','2026-01-01T00:00:00Z'),
               ('c-mgr','a','QL Slack','2026-01-01T00:00:00Z'),('c-ag','a','Sub','2026-01-01T00:00:00Z'),
               ('c-none','a','Plain','2026-01-01T00:00:00Z');
             INSERT INTO chat_spawns(child,parent) VALUES('c-mgr','mgr'),('c-ag','ag');
             INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
               VALUES('/p/a','/p/a','mgr','claude','user',1);
             INSERT INTO org_members(session_id,provider_id,project_key,title,icon,superior_session_id,department_id,created_by_kind,created_by_session,created_at,updated_at,archived_at)
               VALUES('ag','claude','/p/a','Ops','bot','mgr',NULL,'user',NULL,1,1,NULL);",
        )
        .unwrap();
    }

    async fn post(app: &Router, path: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn open(server: &Server) -> crate::storage::Db {
        crate::storage::open_db_file(&server.home, &server.db_file, Some(server.db_id)).unwrap()
    }

    fn superior_of(server: &Server, id: &str) -> Option<String> {
        open(server)
            .query_row("SELECT superior_session_id FROM org_members WHERE session_id=?", [id], |r| r.get(0))
            .unwrap()
    }

    #[tokio::test]
    async fn a_chat_made_an_agent_with_no_superior_reports_to_whoever_opened_it() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        seed(&server);
        let app = routes().with_state(server.clone());
        let (status, _) = post(&app, "/api/org/members", json!({"project":"a","sessionId":"c-ag","title":"Helper","superiorSessionId":null})).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(superior_of(&server, "c-ag").as_deref(), Some("ag"), "opened by the agent: reports to it");
        let (status, _) = post(&app, "/api/org/members", json!({"project":"a","sessionId":"c-mgr","title":"Slack"})).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(superior_of(&server, "c-mgr").as_deref(), Some("mgr"));
        let (status, _) = post(&app, "/api/org/members", json!({"project":"a","sessionId":"c-none","title":"Plain"})).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(superior_of(&server, "c-none").as_deref(), Some("mgr"), "opened by nobody: the manager, said outright");
    }

    #[tokio::test]
    async fn an_explicit_superior_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        seed(&server);
        let app = routes().with_state(server.clone());
        let (status, _) = post(&app, "/api/org/members", json!({"project":"a","sessionId":"c-mgr","title":"Slack","superiorSessionId":"ag"})).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(superior_of(&server, "c-mgr").as_deref(), Some("ag"));
    }

    #[tokio::test]
    async fn post_members_writes_the_users_rules_into_the_agents_own_layer() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        seed(&server);
        let app = routes().with_state(server.clone());
        let (status, _) = post(&app, "/api/org/members", json!({"project":"a","sessionId":"c-mgr","title":"Slack","rules":"  - Answer within a day\n"})).await;
        assert_eq!(status, StatusCode::CREATED);
        let c = open(&server);
        let (accepted, approved): (String, String) = c
            .query_row("SELECT accepted,approved FROM org_rules WHERE scope_kind='self' AND scope_id='c-mgr'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(accepted, "- Answer within a day");
        assert_eq!(approved, accepted);
        let (change, actor): (String, String) = c
            .query_row("SELECT change,actor FROM org_rules_history WHERE scope_kind='self' AND scope_id='c-mgr'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((change.as_str(), actor.as_str()), ("user_edit", "user"));
    }

    #[tokio::test]
    async fn bad_rules_are_refused_and_no_agent_is_made() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        seed(&server);
        let app = routes().with_state(server.clone());
        let (status, _) = post(&app, "/api/org/members", json!({"project":"a","sessionId":"c-mgr","title":"Slack","rules":"x".repeat(4097)})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = post(&app, "/api/org/members", json!({"project":"a","sessionId":"c-mgr","title":"Slack","rules":5})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(row_optional(&open(&server), "c-mgr").unwrap().is_none());
    }

    #[test]
    fn blank_rules_are_no_rules() {
        assert_eq!(starting_rules_arg(&Value::Null).unwrap(), None);
        assert_eq!(starting_rules_arg(&json!("\u{FEFF} \n")).unwrap(), None);
        assert_eq!(starting_rules_arg(&json!(" - Be brief ")).unwrap().as_deref(), Some("- Be brief"));
    }

    #[tokio::test]
    async fn the_chart_lists_the_newest_child_chats_first_with_how_many_are_in_use() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        seed(&server);
        let c = open(&server);
        // 25 more chats opened by the manager, oldest first; the last five were created just now.
        let now = jiff::Timestamp::now();
        for i in 0..25 {
            let created = if i >= 20 { now.to_string() } else { format!("2025-01-{:02}T00:00:00Z", i + 1) };
            c.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'a',?1,?2)", params![format!("old-{i:02}"), created]).unwrap();
            c.execute("INSERT INTO chat_spawns(child,parent) VALUES(?,'mgr')", [format!("old-{i:02}")]).unwrap();
        }
        let view = super::super::view_in_db(&c, &server, None).unwrap();
        let project = &view["projects"][0];
        assert_eq!(project["childCounts"]["mgr"], 26);
        assert_eq!(project["activeChildCounts"]["mgr"], 5, "only the five created this week are in use");
        let children = project["children"].as_array().unwrap();
        let listed: Vec<&str> = children
            .iter()
            .filter(|c| c["parentSessionId"] == "mgr")
            .map(|c| c["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(listed.len(), 20);
        assert_eq!(&listed[..5], ["old-24", "old-23", "old-22", "old-21", "old-20"], "in use first, newest first");
        assert!(!listed.contains(&"old-00"), "the oldest are the ones left out");
        let first = children.iter().find(|c| c["sessionId"] == "old-24").unwrap();
        assert_eq!(first["inUse"], true);
        assert!(first["lastActiveAt"].is_i64());
    }
}
