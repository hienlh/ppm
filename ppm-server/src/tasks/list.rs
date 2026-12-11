use super::*;
use axum::extract::Query;
use rusqlite::named_params;
use std::collections::HashMap;

pub(super) async fn list(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<(StatusCode, Json<Value>), api::Failure> {
    let chats = s.chats.clone();
    api::db(s,move |db|{
        let param=|k:&str|q.get(k).map(String::as_str).unwrap_or("");
        let scope=q.get("project").map(String::as_str).unwrap_or("all");
        let mut projects=Vec::new();
        let mut query=db.prepare("SELECT p.name,p.path FROM projects p LEFT JOIN task_projects t ON p.path=t.project_key WHERE (?1='all' AND t.enabled=1) OR p.name=?1 ORDER BY p.path")?;
        for row in query.query_map([scope],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?{
            let (name,key)=row?;
            let data=summary(db,&name,&key)?;
            if data["enabled"]==false {return Ok(config::fail(StatusCode::NOT_FOUND,"tasks_off",format!("Tasks are switched off for {name}")));}
            projects.push(data);
        }
        if projects.is_empty() && scope!="all" {return Ok(config::fail(StatusCode::NOT_FOUND,"project_not_found",if scope.is_empty(){"Name a project".into()}else{format!("No PPM project named {scope}")}));}
        let csv=|p:&str|param(p).split(',').map(str::trim).filter(|s|!s.is_empty()).map(String::from).collect::<Vec<_>>();
        let groups=csv("group");
        if groups.iter().any(|g|!["not_started","active","waiting","closed"].contains(&g.as_str())) {return Ok(config::fail(StatusCode::BAD_REQUEST,"invalid","group must be among not_started, active, waiting, closed"));}
        let closed=param("closed")=="1" || groups.iter().any(|g|g=="closed");
        let session_raw: String = param("session").trim().chars().take(200).collect();
        let (session_live, session_alt) = if session_raw.is_empty() {
            (String::new(), String::new())
        } else if let Some(info) = resolve_chat_session(db, &session_raw)? {
            (info.live_id, info.row_id)
        } else {
            (session_raw.clone(), session_raw)
        };
        let mut stmt=db.prepare(include_str!("list.sql"))?;
        let rows=stmt.query_map(named_params!{
            ":today":jiff::Zoned::now().date().to_string(),":deleted":false,":parent":Option::<String>::None,":id":Option::<String>::None,":project":scope,":closed":closed,
            ":groups":json!(groups).to_string(),":types":json!(csv("type")).to_string(),
            ":person":param("person"),":tag":param("tag"),":session":session_live,":session_alt":session_alt,
            ":text":param("q").chars().take(200).collect::<String>().trim().to_lowercase(),":snoozed":param("snoozed")=="1"
        },|r|r.get::<_,String>(0))?;
        let mut tasks=Vec::new();
        for row in rows {
            let mut task:Value=serde_json::from_str(&row?)?;
            decorate(db,&chats,&mut task)?;
            tasks.push(task);
        }
        Ok((StatusCode::OK,api::ok(json!({"projects":projects,"tasks":tasks}))))
    }).await
}

fn decorate(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    t: &mut Value,
) -> Result<(), api::Failure> {
    let key = t["projectKey"].as_str().unwrap_or_default();
    let id = t["id"].as_str().unwrap_or_default();
    let waiting: Option<i64> = if t["baseGroup"] == "waiting" {
        db.query_row("SELECT h.at FROM task_history h,json_each(h.changes_json) c
          JOIN task_statuses st ON st.id=json_extract(c.value,'$.after')
          LEFT JOIN task_statuses old ON old.id=json_extract(c.value,'$.before')
          WHERE h.task_id=? AND json_extract(c.value,'$.field')='statusId' AND st.base_group='waiting'
          AND coalesce(old.base_group,'')<>'waiting' ORDER BY h.id DESC LIMIT 1",[id],|r|r.get(0)).optional()?
    } else {
        None
    };
    let manager = db
        .query_row(
            "SELECT session_id FROM manager_chats WHERE project_key=?",
            [key],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let assigned = t["workingSessionId"].as_str().map(str::to_owned);
    let mut resolved_working_id: Option<String> = None;
    let mut check = Value::Null;
    let working = if let Some(session) = assigned.as_deref().or(manager.as_deref()) {
        let chat = resolve_chat_session(db, session)?;
        let live_id = chat.as_ref().map(|c| c.live_id.as_str()).unwrap_or(session);
        let row_id = chat.as_ref().map(|c| c.row_id.as_str()).unwrap_or(session);
        if assigned.is_some() && live_id != session {
            resolved_working_id = Some(live_id.to_owned());
        }
        let mut state =
            json!({"sessionId":live_id,"title":null,"providerId":null,"state":"gone","check":null});
        if let Some(info) = chat.as_ref() {
            if let Some(project) = info.project.as_deref() {
                let phase = session_phase(chats, project, &info.row_id, &info.live_id);
                state["state"] = json!(session_state_label(&phase));
                state["title"] = json!(info.title);
                state["providerId"] = json!(info.provider_id);
            }
        }
        if assigned.is_some() {
            check=db.query_row("SELECT state,CAST(CASE WHEN state='waiting_card' THEN checked_at ELSE coalesce(last_progress_at,?4,checked_at) END AS INTEGER),CAST(last_progress_at AS INTEGER) FROM task_child_checks WHERE task_id=?1 AND (session_id=?2 OR session_id=?3) ORDER BY checked_at DESC LIMIT 1",rusqlite::params![id,live_id,row_id,t["handedOffAt"].as_i64()],|r|Ok(json!({"state":r.get::<_,String>(0)?,"since":r.get::<_,i64>(1)?,"lastProgressAt":r.get::<_,Option<i64>>(2)?}))).optional()?.unwrap_or(Value::Null);
            state["check"] = check.clone();
            json!({"kind":"session","session":state})
        } else {
            json!({"kind":"manager","label":"Manager","session":state})
        }
    } else {
        json!({"kind":"start_chat"})
    };
    if let Some(live) = resolved_working_id {
        t["workingSessionId"] = json!(live);
    }
    t["waitingStartedAt"] = json!(waiting);
    t["workingSession"] = working;
    t["check"] = check;
    Ok(())
}

pub(crate) fn one_at(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    id: &str,
    today: &str,
) -> Result<Option<Value>, api::Failure> {
    Ok(related_at(db, chats, Some(id), None, false, today)?.pop())
}

pub(super) fn one(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    id: &str,
) -> Result<Option<Value>, api::Failure> {
    one_at(db, chats, id, &jiff::Zoned::now().date().to_string())
}

pub(crate) fn related_at(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    id: Option<&str>,
    parent: Option<&str>,
    deleted: bool,
    today: &str,
) -> Result<Vec<Value>, api::Failure> {
    let mut stmt = db.prepare(include_str!("list.sql"))?;
    let rows=stmt.query_map(named_params!{
        ":today":today,":project":"all",":id":id,":deleted":deleted,":parent":parent,":closed":true,
        ":groups":"[]",":types":"[]",":person":"",":tag":"",":session":"",":session_alt":"",":text":"",":snoozed":true
    },|r|r.get::<_,String>(0))?;
    let mut tasks = Vec::new();
    for row in rows {
        let mut task = serde_json::from_str(&row?)?;
        decorate(db, chats, &mut task)?;
        tasks.push(task);
    }
    Ok(tasks)
}

pub(super) fn related(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    id: Option<&str>,
    parent: Option<&str>,
    deleted: bool,
) -> Result<Vec<Value>, api::Failure> {
    related_at(db, chats, id, parent, deleted, &jiff::Zoned::now().date().to_string())
}
