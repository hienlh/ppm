use super::*;
use axum::extract::Query;
use std::collections::HashMap;

pub(super) fn routes() -> Router<Server> {
    Router::new().route("/api/assistant/managers/{project}/check", get(check))
        .route("/api/assistant/managers/{project}/spec-actions",get(actions))
}
fn missing(msg: String) -> Failure {
    Failure(StatusCode::NOT_FOUND, msg)
}
fn project_path(db: &Connection, name: &str) -> Result<String, Failure> {
    db.query_row("SELECT path FROM projects WHERE name=?", [name], |r| {
        r.get(0)
    })
    .optional()?
    .ok_or_else(|| missing(format!("No project named \"{name}\"")))
}
fn validate_chat(db: &Connection, project: &str, id: &str) -> Result<(), Failure> {
    let info:Option<(String,bool,bool)>=db.query_row("SELECT s.project,c.id IS NOT NULL,EXISTS(SELECT 1 FROM session_designs WHERE session_id=s.id) FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id WHERE s.id=?1 OR c.thread_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    match info {
        Some((owner, _, _)) if owner == "__assistant__" => {
            Err(api::bad("A PPM Assistant session cannot be a manager chat"))
        }
        Some((_, _, true)) => Err(api::bad("A design chat cannot be a manager chat")),
        Some((_, true, _)) => Err(api::bad("Manager chats run on Claude for now")),
        Some((owner, _, _)) if owner != project => Err(api::bad(format!(
            "That chat belongs to another project, not {project}"
        ))),
        Some(_) => Ok(()),
        None => Err(missing(format!("No Claude chat with that id in {project}"))),
    }
}
pub(super) fn valid_id(raw: Option<&str>) -> Result<&str, Failure> {
    raw.filter(|id| {
        !id.is_empty()
            && id.len() <= 256
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    })
    .ok_or_else(|| api::bad("sessionId is required"))
}
async fn check(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    let id = valid_id(q.get("sessionId").map(String::as_str))?.to_owned();
    api::db(s,move|db|{
        let key=project_path(db,&project)?;
        validate_chat(db,&project,&id)?;
        let mode:Option<String>=db.query_row("SELECT mode FROM chat_permission_modes WHERE id=?",[&id],|r|r.get(0)).optional()?;
        let previous:Option<(String,Option<String>)>=db.query_row("SELECT m.session_id,coalesce(t.title,s.title) FROM manager_chats m LEFT JOIN session_titles t ON t.session_id=m.session_id LEFT JOIN chat_sessions s ON s.id=m.session_id WHERE project_key=?",[key],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let already=previous.as_ref().is_some_and(|(sid,_)|sid==&id);
        let replaces=previous.filter(|(sid,_)|sid!=&id).map(|(sid,title)|json!({"sessionId":sid,"title":title}));
        let config=crate::chat::prepare::config(db)?;
        Ok(api::ok(json!({"permissionMode":mode.as_deref().unwrap_or_else(||config["providers"]["claude"]["permission_mode"].as_str().unwrap_or("bypassPermissions")),"replaces":replaces,"already":already})))
    }).await
}

async fn actions(State(s): State<Server>, Path(project): Path<String>) -> Reply {
    api::db(s,move |db| {
        let key=match project_path(db,&project) {
            Ok(path)=>path,
            Err(Failure(StatusCode::NOT_FOUND,_))=>{
                let mut query=db.prepare("SELECT m.project_key,m.project_path FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key WHERE p.path IS NULL ORDER BY m.rowid")?;
                let mut rows=query.query([])?;
                let mut key=None;
                while let Some(row)=rows.next()? {
                    let path:String=row.get(1)?;
                    if std::path::Path::new(&path).file_name().and_then(|v|v.to_str())==Some(project.as_str()){
                        key=Some(row.get(0)?);
                        break;
                    }
                }
                key.ok_or_else(||missing(format!("No project named \"{project}\"")))?
            }
            Err(e)=>return Err(e),
        };
        let approves=db.query_row("SELECT approves FROM manager_chats WHERE project_key=?", [&key], |r|r.get::<_,bool>(0)).optional()?.unwrap_or(false);
        let mut stmt=db.prepare("SELECT id,manager_session_id,spec_slug,action,phase,task_id,detail,summary,reason,at,undone_at FROM manager_approvals WHERE project_key=? ORDER BY at DESC,id DESC LIMIT 100")?;
        let actions=stmt.query_map([&key],|r|{
            let action:String=r.get(3)?;
            let known=matches!(action.as_str(),"approve"|"request_changes"|"leave_to_user"|"run_task"|"reset_task"|"run_all"|"stop"|"check_suite"|"set_checks"|"attach"|"create"|"grant"|"revoke");
            let detail=r.get::<_,Option<String>>(6)?.and_then(|s|serde_json::from_str::<Value>(&s).ok()).filter(Value::is_object);
            Ok(json!({"id":r.get::<_,i64>(0)?,"projectKey":key,"managerSessionId":r.get::<_,String>(1)?,"specSlug":r.get::<_,String>(2)?,"action":if known{action.as_str()}else{"approve"},"phase":r.get::<_,Option<String>>(4)?,"taskId":r.get::<_,Option<String>>(5)?,"detail":detail,"summary":r.get::<_,String>(7)?,"reason":r.get::<_,String>(8)?,"at":r.get::<_,i64>(9)?,"undoneAt":r.get::<_,Option<i64>>(10)?}))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(api::ok(json!({"approves":approves,"actions":actions})))
    }).await
}
