use super::*;
use axum::extract::Query;
use std::collections::{HashMap, HashSet};
type Reply = Result<(StatusCode, Json<Value>), api::Failure>;

pub(super) fn missing(
    db: &Connection,
    id: &str,
) -> Result<(StatusCode, Json<Value>), api::Failure> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=? AND deleted_at IS NULL)",
        [id],
        |r| r.get(0),
    )?;
    Ok(if exists {
        config::fail(
            StatusCode::NOT_FOUND,
            "tasks_off",
            "Tasks are switched off for this project",
        )
    } else {
        config::fail(StatusCode::NOT_FOUND, "not_found", "Task not found")
    })
}

pub(crate) fn jira_site(db: &Connection, project_name: &str) -> Result<Option<String>, api::Failure> {
    let pasted = db
        .query_row(
            "SELECT json_extract(extra,'$.taskJiraSite') FROM project_settings WHERE name=?",
            [project_name],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    Ok(pasted.and_then(|s| {
        let uri = s
            .trim()
            .split(['?', '#'])
            .next()?
            .parse::<axum::http::Uri>()
            .ok()?;
        let auth = uri.authority()?;
        if !matches!(uri.scheme_str(), Some("https" | "http")) || auth.as_str().contains('@') {
            return None;
        }
        Some(format!(
            "{}://{}{}",
            uri.scheme_str()?,
            auth,
            uri.path().trim_end_matches('/')
        ))
    }))
}

pub(super) async fn read(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let chats = s.chats.clone();
    api::db(s, move |db| {
        let tx = db.transaction()?;
        let Some(task) = list::one(&tx, &chats, &id)? else {
            return missing(&tx, &id);
        };
        let children = list::related(&tx, &chats, None, Some(&id), false)?;
        let states = link_states(&tx, &chats, &task)?;
        let site = jira_site(&tx, task["project"].as_str().unwrap_or_default())?;
        let warnings = super::milestones::warnings(&tx, &id, jiff::Timestamp::now().as_millisecond())?;
        Ok((
            StatusCode::OK,
            api::ok(json!({"task":task,"children":children,"linkStates":states,"jiraSite":site,"wakeWarnings":warnings})),
        ))
    })
    .await
}

pub(crate) fn link_states(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    task: &Value,
) -> Result<Vec<Value>, api::Failure> {
    let mut states = Vec::new();
    for link in task["links"].as_array().into_iter().flatten() {
        let kind = link["kind"].as_str().unwrap_or("");
        let reference = link["ref"].as_str().unwrap_or("");
        let mut state = json!({"kind":kind,"ref":reference,"state":null,"error":null,"checkedAt":null,"changedAt":null});
        if kind == "session" {
            let info = resolve_chat_session(db, reference)?;
            state["state"] = match info.as_ref().and_then(|i| i.project.as_deref().map(|p| (i, p))) {
                Some((info, project)) => {
                    let phase = session_phase(chats, project, &info.row_id, &info.live_id);
                    json!({
                        "sessionId": info.live_id,
                        "title": info.title,
                        "providerId": info.provider_id,
                        "check": null,
                        "state": session_state_label(&phase),
                    })
                }
                None => json!({"sessionId":reference,"title":null,"providerId":null,"state":"gone","check":null}),
            };
            state["checkedAt"] = json!(jiff::Timestamp::now().as_millisecond());
        } else if matches!(kind, "jira" | "pr") {
            if let Some((data,error,checked,changed))=db.query_row("SELECT state_json,error,checked_at,changed_at FROM task_link_state WHERE project_key=? AND kind=? AND ref=?",rusqlite::params![task["projectKey"].as_str(),kind,reference],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<i64>>(2)?,r.get::<_,Option<i64>>(3)?))).optional()?{
                state["state"]=data.and_then(|s|serde_json::from_str::<Value>(&s).ok()).filter(Value::is_object).unwrap_or(Value::Null);
                state["error"]=json!(error);state["checkedAt"]=json!(checked);state["changedAt"]=json!(changed);
            }
        }
        states.push(state);
    }
    Ok(states)
}

pub(super) async fn links(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    let chats = s.chats.clone();
    api::db(s,move|db|{
        let mut tasks=json!({});let mut seen=HashSet::new();
        for id in q.get("ids").into_iter().flat_map(|v|v.split(',')).map(str::trim).filter(|id|!id.is_empty()&&seen.insert(*id)).take(100){
            if let Some(task)=list::one(db,&chats,id)?{tasks[id]=json!({"linkStates":link_states(db,&chats,&task)?,"workingSession":task["workingSession"]});}
        }
        Ok(api::ok(json!({"tasks":tasks})))
    }).await
}
