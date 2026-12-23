use super::*;
use axum::body::Bytes;
use rusqlite::params;
type R<T> = Result<T, api::Failure>;
type Reply = R<(StatusCode, Json<Value>)>;
type Values = Vec<(String, Value)>;

fn decision(d: &Value) -> R<Option<Value>> {
    if !d.is_object() {
        return Ok(None);
    }
    let options = d["options"]
        .as_array()
        .filter(|a| (2..=10).contains(&a.len()))
        .ok_or_else(|| api::bad("A decision needs 2 to 10 options"))?;
    let mut labels = Vec::new();
    for (i, v) in options.iter().enumerate() {
        let label = v
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 300)
            .ok_or_else(|| api::bad(format!("Option {} must be 1 to 300 characters", i + 1)))?;
        labels.push(json!({"id":char::from(b'a'+i as u8),"label":label}));
    }
    Ok(Some(
        json!({"question":d["question"].as_str().map(str::trim).filter(|s|!s.is_empty()).map(|s|s.chars().take(300).collect::<String>()),"options":labels,"chosen":null}),
    ))
}

pub(super) fn apply(
    db: &Connection,
    key: &str,
    id: &str,
    values: &Values,
    current: &Value,
    now: i64,
) -> R<Vec<Value>> {
    let mut changes = Vec::new();
    for (k, v) in values {
        let before = if let Some(field) = k.strip_prefix("fields.") {
            &current["fields"][field]
        } else {
            &current[k]
        };
        if let Some(due) = match k.as_str() { "dueAt" => Some(true), "milestones" => Some(false), _ => None } {
            if super::milestones::comparable(v, due) == super::milestones::comparable(before, due) {
                continue;
            }
            changes.push(json!({"field":k,"before":before,"after":v}));
            super::milestones::write(db, id, v, due, now)?;
            continue;
        }
        if v == before {
            continue;
        }
        changes.push(json!({"field":k,"before":before,"after":v}));
        let column = match k.as_str() {
            "deletedAt" => "deleted_at",
            "title" => "title",
            "type" => "type",
            "urgency" => "urgency",
            "importance" => "importance",
            "rank" => "rank",
            "statusId" => "status_id",
            "why" => "why",
            "nextStep" => "next_step",
            "notes" => "notes",
            "dueDate" => "due_date",
            "snoozedUntil" => "snoozed_until",
            "snoozeUntilChange" => "snooze_until_change",
            "resurfacedAt" => "resurfaced_at",
            "tags" => "tags_json",
            "assigneeMemberId" => "assignee_member_id",
            "waitingOnMemberId" => "waiting_on_member_id",
            "parentId" => "parent_id",
            "workingSessionId" => "working_session_id",
            "decision" => "decision_json",
            "result" => {
                db.execute(
                    "UPDATE tasks SET result_text=?,result_at=?,result_by=? WHERE id=?",
                    params![v["text"].as_str(), v["at"].as_i64(), v["by"].as_str(), id],
                )?;
                continue;
            }
            "links" => {
                db.execute("DELETE FROM task_links WHERE task_id=?1 AND NOT EXISTS(SELECT 1 FROM json_each(?2) WHERE json_extract(value,'$.kind')=kind AND json_extract(value,'$.ref')=ref)",params![id,v.to_string()])?;
                for (pos, l) in v.as_array().into_iter().flatten().enumerate() {
                    db.execute("INSERT INTO task_links(id,task_id,kind,ref,label,position,added_at) VALUES(?,?,?,?,?,?,?) ON CONFLICT(task_id,kind,ref) DO UPDATE SET label=excluded.label,position=excluded.position",params![uuid::Uuid::new_v4().to_string(),id,l["kind"].as_str(),l["ref"].as_str(),l["label"].as_str(),pos as i64,now])?;
                }
                continue;
            }
            _ if k.starts_with("fields.") => {
                let path = format!("$.\"{}\"", &k[7..]);
                db.execute("UPDATE tasks SET fields_json=CASE WHEN ?2='null' THEN json_remove(coalesce(fields_json,'{}'),?1) ELSE json_set(coalesce(fields_json,'{}'),?1,json(?2)) END WHERE id=?3",params![path,v.to_string(),id])?;
                continue;
            }
            _ => return Err(api::bad("Unknown change field")),
        };
        let value: rusqlite::types::Value = match v {
            Value::Null => rusqlite::types::Value::Null,
            Value::Bool(b) => (*b as i64).into(),
            Value::String(s) => s.clone().into(),
            Value::Number(n) => n
                .as_i64()
                .map(Into::into)
                .unwrap_or_else(|| n.as_f64().unwrap().into()),
            _ => v.to_string().into(),
        };
        db.execute(
            &format!("UPDATE tasks SET {column}=? WHERE id=?"),
            params![value, id],
        )?;
        match k.as_str() {
            "waitingOnMemberId" => {
                db.execute("UPDATE tasks SET waiting_since=CASE WHEN waiting_on_member_id IS NOT NULL THEN ? END WHERE id=?",params![now,id])?;
            }
            "workingSessionId" => {
                let mgr = db
                    .query_row(
                        "SELECT session_id FROM manager_chats WHERE project_key=?",
                        [key],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?;
                let mgr_live = match mgr {
                    Some(ref m) => Some(
                        resolve_chat_session(db, m)?
                            .map(|i| i.live_id)
                            .unwrap_or_else(|| m.clone()),
                    ),
                    None => None,
                };
                let is_mgr = v
                    .as_str()
                    .is_some_and(|ws| mgr.as_deref() == Some(ws) || mgr_live.as_deref() == Some(ws));
                let handed_off: Option<i64> =
                    if v.as_str().is_some() && !is_mgr { Some(now) } else { None };
                db.execute("UPDATE tasks SET handed_off_at=?1 WHERE id=?2", params![handed_off, id])?;
            }
            "statusId" => {
                db.execute("UPDATE tasks SET closed_at=CASE WHEN EXISTS(SELECT 1 FROM task_statuses WHERE id=tasks.status_id AND base_group='closed') THEN coalesce(closed_at,?) END WHERE id=?",params![now,id])?;
            }
            _ => {}
        }
    }
    if changes
        .iter()
        .any(|c| c["field"] == "snoozedUntil" || c["field"] == "snoozeUntilChange")
    {
        db.execute("UPDATE tasks SET snoozed_at=CASE WHEN snoozed_until IS NOT NULL OR snooze_until_change THEN ? END,
          resurfaced_at=CASE WHEN snoozed_until IS NULL AND NOT snooze_until_change THEN resurfaced_at END WHERE id=?",params![now,id])?;
    }
    Ok(changes)
}

fn get<'a>(values: &'a Values, current: &'a Value, k: &str) -> &'a Value {
    values
        .iter()
        .find(|(field, _)| field == k)
        .map(|(_, v)| v)
        .unwrap_or(&current[k])
}
fn snooze(values: &mut Values, current: &Value, closed: bool) -> R<()> {
    let asked = values.iter().any(|(k, v)| {
        (k == "snoozedUntil" && !v.is_null()) || (k == "snoozeUntilChange" && v == true)
    });
    if closed {
        if asked {
            return Err(api::bad(
                "A closed task is already out of the daily lists: it needs no snooze",
            ));
        }
        if !get(values, current, "snoozedUntil").is_null() {
            values.push(("snoozedUntil".into(), Value::Null));
        }
        if get(values, current, "snoozeUntilChange") == true {
            values.push(("snoozeUntilChange".into(), json!(false)));
        }
    } else if get(values, current, "snoozeUntilChange") == true
        && !get(values, current, "links")
            .as_array()
            .into_iter()
            .flatten()
            .any(|l| matches!(l["kind"].as_str(), Some("jira" | "pr")))
    {
        if values
            .iter()
            .any(|(k, v)| k == "snoozeUntilChange" && v == true)
        {
            return Err(api::bad(
                "Snoozing until a link changes needs a Jira or PR link on the task to watch",
            ));
        }
        values.push(("snoozeUntilChange".into(), json!(false)));
    }
    Ok(())
}
pub(crate) struct WriteActor<'a> {
    pub kind: &'a str,
    pub session_id: Option<&'a str>,
    pub label: &'a str,
    pub via: &'a str,
    pub unattended: bool,
    pub reason: Option<&'a str>,
}

impl<'a> WriteActor<'a> {
    pub fn ppm_user() -> Self {
        Self {
            kind: "user",
            session_id: None,
            label: "You",
            via: "ppm",
            unattended: false,
            reason: None,
        }
    }

    pub fn telegram_user(reason: Option<&'a str>) -> Self {
        Self {
            kind: "user",
            session_id: None,
            label: "You",
            via: "telegram",
            unattended: false,
            reason,
        }
    }
}

fn rank(db: &Connection, key: &str, urgency: &str, importance: &str, id: &str) -> R<f64> {
    let top:f64=db.query_row("SELECT coalesce(max(rank),0) FROM tasks WHERE project_key=? AND urgency=? AND importance=? AND id<>? AND deleted_at IS NULL",params![key,urgency,importance,id],|r|r.get(0))?;
    Ok(top.floor() + 1.)
}
/// Takes the project's next task number.
pub(super) fn next_number(db: &Connection, key: &str) -> R<i64> {
    Ok(db.query_row("UPDATE task_projects SET next_number=next_number+1 WHERE project_key=? RETURNING next_number-1", [key], |r| r.get(0))?)
}
pub(super) fn record_with(
    db: &Connection,
    id: &str,
    key: &str,
    kind: &str,
    changes: &[Value],
    now: i64,
    actor: &WriteActor<'_>,
) -> R<i64> {
    db.execute(
        "INSERT INTO task_history(task_id,project_key,at,actor_kind,actor_session_id,actor_label,via,unattended,kind,changes_json,reason) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
        params![
            id,
            key,
            now,
            actor.kind,
            actor.session_id,
            actor.label,
            actor.via,
            actor.unattended as i64,
            kind,
            json!(changes).to_string(),
            actor.reason
        ],
    )?;
    Ok(db.last_insert_rowid())
}
pub(crate) fn create_row_with(
    db: &Connection,
    key: &str,
    b: &Value,
    now: i64,
    actor: &WriteActor<'_>,
) -> R<(String, i64)> {
    let mut values = super::input::normalize_with_actor(db, key, b, &Value::Null, now, actor.label)?;
    let title = get(&values, &Value::Null, "title")
        .as_str()
        .ok_or_else(|| api::bad("title is required"))?;
    let dec = decision(&b["decision"])?;
    let kind = b["type"]
        .as_str()
        .unwrap_or(if dec.is_some() { "decision" } else { "task" });
    let urgency = b["urgency"].as_str().unwrap_or("later");
    let importance = b["importance"].as_str().unwrap_or("should");
    config::seed(db, key)?;
    let (status,closed)=db.query_row("SELECT id,base_group='closed' FROM task_statuses WHERE project_key=? AND CASE WHEN ?2 IS NULL THEN base_group='not_started' ELSE id=?2 END ORDER BY position,name LIMIT 1",params![key,b["statusId"].as_str()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?))).optional()?.ok_or_else(||api::bad("The project has no not-started status"))?;
    let id = uuid::Uuid::new_v4().to_string();
    let number=next_number(db,key)?;
    db.execute("INSERT INTO tasks(id,project_key,number,title,type,status_id,urgency,importance,rank,created_at,updated_at,closed_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",params![id,key,number,title,kind,status,urgency,importance,rank(db,key,urgency,importance,&id)?,now,now,closed.then_some(now)])?;
    let mut snapshot = vec![
        ("title".into(), json!(title)),
        ("statusId".into(), json!(status)),
        ("urgency".into(), json!(urgency)),
        ("importance".into(), json!(importance)),
    ];
    values.retain(|(k, _)| {
        !matches!(
            k.as_str(),
            "title" | "statusId" | "urgency" | "importance" | "type"
        )
    });
    snooze(&mut values, &Value::Null, closed)?;
    if let Some(dec) = dec {
        values.push(("decision".into(), dec));
    }
    apply(db, key, &id, &values, &Value::Null, now)?;
    snapshot.extend(values);
    let changes = snapshot
        .into_iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| json!({"field":k,"before":null,"after":v}))
        .collect::<Vec<_>>();
    let history_id = record_with(db, &id, key, "created", &changes, now, actor)?;
    Ok((id, history_id))
}

pub(super) async fn create(State(s): State<Server>, bytes: Bytes) -> Reply {
    let Ok(b) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(config::fail(
            StatusCode::BAD_REQUEST,
            "invalid",
            "Send the task as a JSON object",
        ));
    };
    if !b.is_object() {
        return Ok(config::fail(
            StatusCode::BAD_REQUEST,
            "invalid",
            "Send the task as a JSON object",
        ));
    }
    let chats = s.chats.clone();
    let events = s.events.clone();
    api::db(s,move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let name=b["project"].as_str().unwrap_or("");
        let project=tx.query_row("SELECT p.path,coalesce(t.enabled,0) FROM projects p LEFT JOIN task_projects t ON t.project_key=p.path WHERE p.name=?",[name],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?))).optional()?;
        let Some((key,enabled))=project else{return Ok(config::fail(StatusCode::NOT_FOUND,"project_not_found",if name.is_empty(){"Name a project".into()}else{format!("No PPM project named {name}")}));};
        if !enabled{return Ok(config::fail(StatusCode::NOT_FOUND,"tasks_off",format!("Tasks are switched off for {name}")));}
        let (id, history_id)=match create_row_with(&tx,&key,&b,jiff::Timestamp::now().as_millisecond(),&WriteActor::ppm_user()){
            Err(e) if e.0==StatusCode::BAD_REQUEST=>return Ok(config::fail(e.0,"invalid",e.1)),rest=>rest?
        };
        let task=list::one(&tx,&chats,&id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        let manager:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)",[&key],|r|r.get(0))?;
        tx.commit()?;
        let _=events.send(json!({"type":"tasks:changed","project":name,"taskIds":[id]}).to_string());
        super::store::emit_task_created(super::store::TaskCreatedEvent {
            task_id: id,
            history_id: Some(history_id),
            actor_kind: "user".into(),
            actor_session_id: None,
            via: "ppm".into(),
            unattended: false,
        });
        Ok((StatusCode::OK,api::ok(json!({"task":task,"managerPrompt":manager}))))
    }).await
}

pub(super) fn apply_revision_with(
    db: &Connection,
    key: &str,
    id: &str,
    values: &Values,
    current: &Value,
    now: i64,
    kind: Option<&str>,
    actor: &WriteActor<'_>,
) -> R<Option<i64>> {
    let changes = apply(db, key, id, values, current, now)?;
    if changes.is_empty() {
        return Ok(None);
    }
    let kind = if let Some(kind) = kind {
        kind
    } else if let Some(change) = changes.iter().find(|c| c["field"] == "statusId") {
        let closed: bool = db.query_row(
            "SELECT base_group='closed' FROM task_statuses WHERE id=?",
            [change["after"].as_str()],
            |r| r.get(0),
        )?;
        match (current["baseGroup"] == "closed", closed) {
            (true, false) => "reopened",
            (false, true) => "closed",
            _ => "status",
        }
    } else if changes.iter().all(|c| c["field"] == "result") {
        "result"
    } else if changes.iter().all(|c| {
        matches!(
            c["field"].as_str(),
            Some("snoozedUntil" | "snoozeUntilChange" | "resurfacedAt")
        )
    }) {
        "snoozed"
    } else {
        "updated"
    };
    db.execute(
        "UPDATE tasks SET revision=revision+1,updated_at=? WHERE id=?",
        params![now, id],
    )?;
    let history_id = record_with(db, id, key, kind, &changes, now, actor)?;
    Ok(Some(history_id))
}

pub(super) fn apply_revision(
    db: &Connection,
    key: &str,
    id: &str,
    values: &Values,
    current: &Value,
    now: i64,
    kind: Option<&str>,
) -> R<bool> {
    Ok(apply_revision_with(db, key, id, values, current, now, kind, &WriteActor::ppm_user())?.is_some())
}

pub(crate) fn patch_row_with(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    id: &str,
    b: &Value,
    current: &Value,
    actor: &WriteActor<'_>,
    now: i64,
) -> R<Option<i64>> {
    let key = current["projectKey"].as_str().unwrap();
    let mut values = super::input::normalize_with_actor(db, key, b, current, now, actor.label)?;
    let urgency = get(&values, current, "urgency").as_str().unwrap();
    let importance = get(&values, current, "importance").as_str().unwrap();
    if current["urgency"] != urgency || current["importance"] != importance {
        let new_rank = rank(db, key, urgency, importance, id)?;
        values.push(("rank".into(), json!(new_rank)));
    }
    let status = get(&values, current, "statusId").as_str();
    let closed: bool = db.query_row(
        "SELECT base_group='closed' FROM task_statuses WHERE id=?",
        [status],
        |r| r.get(0),
    )?;
    snooze(&mut values, current, closed)?;
    let mut history_id = apply_revision_with(db, key, id, &values, current, now, None, actor)?;
    if let Some(d) = decision(&b["decision"])? {
        let current = list::one(db, chats, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        if let Some(hid) = apply_revision_with(
            db,
            key,
            id,
            &vec![("decision".into(), d), ("type".into(), json!("decision"))],
            &current,
            now,
            Some("decision"),
            actor,
        )? {
            history_id = Some(hid);
        }
    }
    Ok(history_id)
}

fn patch_row(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    id: &str,
    b: &Value,
    current: &Value,
) -> R<bool> {
    let now = jiff::Timestamp::now().as_millisecond();
    Ok(patch_row_with(db, chats, id, b, current, &WriteActor::ppm_user(), now)?.is_some())
}

pub(super) async fn patch(State(s): State<Server>, Path(id): Path<String>, bytes: Bytes) -> Reply {
    edit(s, id, bytes, Action::Patch).await
}
pub(super) async fn start_chat(
    State(s): State<Server>,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Reply {
    edit(s, id, bytes, Action::StartChat).await
}
enum Action {
    Patch,
    StartChat,
    AddLink,
    RemoveLink(String),
    Reorder,
}
pub(super) async fn add_link(
    State(s): State<Server>,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Reply {
    edit(s, id, bytes, Action::AddLink).await
}
pub(super) async fn remove_link(
    State(s): State<Server>,
    Path((id, link)): Path<(String, String)>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Reply {
    edit(
        s,
        id,
        Bytes::from(json!({"revision":q.get("revision")}).to_string()),
        Action::RemoveLink(link),
    )
    .await
}
pub(super) async fn reorder(
    State(s): State<Server>,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Reply {
    edit(s, id, bytes, Action::Reorder).await
}
async fn edit(s: Server, id: String, bytes: Bytes, action: Action) -> Reply {
    let start_chat = matches!(action, Action::StartChat);
    let b = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    if matches!(action, Action::Patch) && !b.is_object() {
        return Ok(config::fail(
            StatusCode::BAD_REQUEST,
            "invalid",
            "Send the change as a JSON object",
        ));
    }
    let Some(expected) = super::lifecycle::revision(&b["revision"]) else {
        return Ok(config::fail(
            StatusCode::BAD_REQUEST,
            "invalid",
            "revision is required: the task's revision as last read",
        ));
    };
    if matches!(action, Action::AddLink) {
        if !matches!(b["kind"].as_str(), Some("jira" | "pr" | "session" | "url")) {
            return Ok(config::fail(
                StatusCode::BAD_REQUEST,
                "invalid",
                "kind must be one of jira, pr, session, url",
            ));
        }
        if b["ref"].as_str().unwrap_or("").trim().is_empty() {
            return Ok(config::fail(
                StatusCode::BAD_REQUEST,
                "invalid",
                "ref is required",
            ));
        }
    }
    if matches!(action, Action::Reorder)
        && ["beforeId", "afterId"]
            .iter()
            .all(|k| b[k].as_str().unwrap_or("").is_empty())
    {
        return Ok(config::fail(
            StatusCode::BAD_REQUEST,
            "invalid",
            "Name beforeId or afterId",
        ));
    }
    let chats = s.chats.clone();
    let events = s.events.clone();
    api::db(s,move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(task)=list::one(&tx,&chats,&id)? else{
            let exists=tx.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=? AND deleted_at IS NULL)",[&id],|r|r.get::<_,bool>(0))?;
            return Ok(if exists{config::fail(StatusCode::NOT_FOUND,"tasks_off","Tasks are switched off for this project")}else{config::fail(StatusCode::NOT_FOUND,"not_found","Task not found")});
        };
        if task["revision"]!=expected{
            let revision=&task["revision"];
            return Ok((StatusCode::CONFLICT,Json(json!({"ok":false,"code":"stale","revision":revision,"error":if start_chat {"The task changed since it was read".into()}else{format!("The task changed since it was read: it is now at revision {revision}. Read it again and retry.")}}))));
        }
        let session=if start_chat {
            let title=task["title"].as_str().unwrap_or("").chars().take(120).collect::<String>();
            Some(crate::chat::sessions::insert_claude_session(&tx,task["project"].as_str().unwrap(),&title)?.0)
        }else{None};
        let result=match action {
            Action::StartChat=>patch_row(&tx,&chats,&id,&json!({"workingSessionId":session}),&task),
            Action::Patch=>patch_row(&tx,&chats,&id,&b,&task),
            Action::AddLink=>{
                let mut links=task["links"].as_array().cloned().unwrap_or_default();
                links.push(json!({"kind":b["kind"],"ref":b["ref"],"label":b["label"].as_str()}));
                patch_row(&tx,&chats,&id,&json!({"links":links}),&task)
            }
            Action::RemoveLink(link)=>{
                let mut links=task["links"].as_array().cloned().unwrap_or_default();
                let n=links.len();
                links.retain(|l|format!("{}:{}",l["kind"].as_str().unwrap_or(""),l["ref"].as_str().unwrap_or(""))!=link);
                if links.len()==n{return Ok(config::fail(StatusCode::NOT_FOUND,"not_found","No such link on this task"));}
                patch_row(&tx,&chats,&id,&json!({"links":links}),&task)
            }
            Action::Reorder=>move_rank(&tx,&task,&b),
        };
        let changed=match result{Err(e) if e.0==StatusCode::BAD_REQUEST=>return Ok(config::fail(e.0,"invalid",e.1)),rest=>rest?};
        let task=if changed{list::one(&tx,&chats,&id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?}else{task};
        let manager:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)",[task["projectKey"].as_str()],|r|r.get(0))?;
        tx.commit()?;
        if changed{let _=events.send(json!({"type":"tasks:changed","project":task["project"],"taskIds":[id]}).to_string());}
        let mut answer=json!({"task":task,"managerPrompt":manager});
        if let Some(session)=session{answer["sessionId"]=json!(session);}
        Ok((StatusCode::OK,api::ok(answer)))
    }).await
}

fn move_rank(db: &Connection, t: &Value, b: &Value) -> R<bool> {
    let now = jiff::Timestamp::now().as_millisecond();
    move_rank_with(db, t, b, now, &WriteActor::ppm_user())?;
    Ok(true)
}

pub(crate) fn move_rank_with(
    db: &Connection,
    t: &Value,
    b: &Value,
    now: i64,
    actor: &WriteActor<'_>,
) -> R<i64> {
    let id = t["id"].as_str().unwrap();
    let before = b["beforeId"].as_str().filter(|s| !s.is_empty());
    let after = b["afterId"].as_str().filter(|s| !s.is_empty());
    let anchor = match (before, after) {
        (Some(s), None) | (None, Some(s)) => s,
        _ => return Err(api::bad("Name exactly one of beforeId or afterId")),
    };
    if anchor == id {
        return Err(api::bad("A task cannot be moved next to itself"));
    }
    let mut query=db.prepare("SELECT id,rank FROM tasks WHERE project_key=? AND urgency=? AND importance=? AND deleted_at IS NULL ORDER BY rank,number")?;
    let mut cell = query
        .query_map(
            params![
                t["projectKey"].as_str(),
                t["urgency"].as_str(),
                t["importance"].as_str()
            ],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let neighbours = |cell: &[(String, f64)]| -> R<(Option<f64>, Option<f64>)> {
        let others: Vec<_> = cell.iter().filter(|(k, _)| k != id).collect();
        let index=others.iter().position(|(k,_)|k==anchor).ok_or_else(||api::bad("Tasks can only be reordered within the same urgency and importance; change those instead"))?+usize::from(before.is_none());
        Ok((
            index.checked_sub(1).map(|i| others[i].1),
            others.get(index).map(|r| r.1),
        ))
    };
    let (mut prev, mut next) = neighbours(&cell)?;
    if matches!((prev,next),(Some(a),Some(b)) if b-a<1e-6) {
        for (i, (id, r)) in cell.iter_mut().enumerate() {
            *r = (i + 1) as f64;
            db.execute(
                "UPDATE tasks SET rank=? WHERE id=?",
                params![*r, id.as_str()],
            )?;
        }
        (prev, next) = neighbours(&cell)?;
    }
    let rank = match (prev, next) {
        (Some(a), Some(b)) => (a + b) / 2.,
        (Some(a), None) => a + 1.,
        (None, Some(b)) => b - 1.,
        _ => 1.,
    };
    db.execute(
        "UPDATE tasks SET rank=?,revision=revision+1,updated_at=? WHERE id=?",
        params![rank, now, id],
    )?;
    record_with(
        db,
        id,
        t["projectKey"].as_str().unwrap(),
        "reordered",
        &[json!({"field":"rank","before":t["rank"],"after":rank})],
        now,
        actor,
    )
}
