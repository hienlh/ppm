pub(crate) mod unread;
pub(crate) use create::SpawnSlots;
mod create;
mod send;
pub(crate) mod waits;
pub(crate) mod approvals;
use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::post,
    Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{project}/chat/sessions/{id}/stop-waiting",post(waits::stop)).route("/api/sessions-collab/approvals/{id}",post(approvals::answer)).route(
        "/api/project/{project}/chat/sessions/{id}/stop-children",
        post(stop_children),
    )
}
fn valid(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
pub(crate) fn original(
    db: &Connection,
    project: &str,
    id: &str,
) -> Result<Option<String>, Failure> {
    Ok(db.query_row("SELECT s.id FROM chat_sessions s LEFT JOIN codex_sessions c ON s.id=c.id WHERE s.project=?1 AND (s.id=?2 OR c.thread_id=?2)",params![project,id],|r|r.get(0)).optional()?)
}
pub(crate) fn children(
    db: &Connection,
    project: &str,
    parent: &str,
) -> Result<Vec<(String, String)>, Failure> {
    let mut q=db.prepare("SELECT s.id,coalesce(c.thread_id,s.id) FROM chat_spawns p JOIN chat_sessions s ON s.id=p.child LEFT JOIN codex_sessions c ON c.id=s.id WHERE p.parent=? AND s.project=? ORDER BY p.rowid")?;
    let rows = q
        .query_map(params![parent, project], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}
pub(crate) fn record_spawn(
    db: &Connection,
    child: &str,
    parent: &str,
    project: &str,
) -> Result<(), Failure> {
    let Some(parent) = original(db, project, parent)? else {
        return Err(api::bad("Parent session not found"));
    };
    db.execute(
        "INSERT INTO chat_spawns(child,parent) VALUES(?,?)",
        params![child, parent],
    )?;
    Ok(())
}
async fn stop_children(
    State(s): State<Server>,
    Path((project, id)): Path<(String, String)>,
) -> Reply {
    if !valid(&id) {
        return Err(api::bad("Invalid session id"));
    }
    api::db(s.clone(), move |db| {
        api::project_path(db, &project)?;
        let mut stopped = Vec::new();
        if let Some(parent) = original(db, &project, &id)? {
            for (original, id) in children(db, &project, &parent)? {
                if s.chats.phase(&project, &original)["running"] == true {
                    s.chats
                        .cancel(&project, &original)
                        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                    stopped.push(id);
                }
            }
        }
        Ok(api::ok(json!({"stopped":stopped})))
    })
    .await
}

#[derive(Clone, Default)]
pub(crate) struct Calls(
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<std::time::Instant>>>>,
);
impl Calls {
    fn take(&self, caller: &str) -> bool {
        let now = std::time::Instant::now();
        let mut entries = self.0.lock().unwrap();
        entries.retain(|_, v| {
            v.retain(|t| now.duration_since(*t).as_secs() < 60);
            !v.is_empty()
        });
        let times = entries.entry(caller.to_owned()).or_default();
        if times.len() >= 30 {
            return false;
        }
        times.push(now);
        true
    }
}
#[derive(Clone,Default)]
pub(crate) struct Slots(std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String,usize>>>);
struct Slot(Slots,String);
impl Slots {
    fn acquire(&self,caller:&str)->Option<Slot>{
        let mut counts=self.0.lock().unwrap();
        let count=counts.entry(caller.to_string()).or_default();
        if *count>=3{return None}
        *count+=1;
        Some(Slot(self.clone(),caller.into()))
    }
}
impl Drop for Slot {
    fn drop(&mut self){
        let mut counts=self.0.0.lock().unwrap();
        if let Some(count)=counts.get_mut(&self.1){*count-=1;if *count==0{counts.remove(&self.1);}}
    }
}
pub(crate) async fn call(s:Server, project:String, caller:String, tool:&str, args:serde_json::Value)->Result<serde_json::Value,Failure>{
    use crate::mcp_http::text_result;
    if !s.collab_calls.take(&caller) {
        return Ok(text_result(
            "At most 30 session tool calls a minute; wait a little before the next.",
            true,
        ));
    }
    if tool!="session_status" {let Some(_slot)=s.collab_slots.acquire(&caller) else{return Ok(text_result("At most 3 session tool calls may run at once; wait for one to finish.",true))};if tool=="create_session"{create::call(s,project,caller,args).await}else{send::call(s,project,caller,args).await}} else {status(s,project,caller,args,true).await}
}
pub(crate) async fn status(
    s: Server,
    project: String,
    caller: String,
    args: serde_json::Value,
    consume:bool,
) -> Result<serde_json::Value, Failure> {
    use crate::mcp_http::text_result;
    api::db(s.clone(),move|db|{
        let mut ids=Vec::new();
        if args["session_ids"].is_null(){
            let mut q=db.prepare("SELECT parent FROM chat_spawns WHERE child=?1 UNION ALL SELECT child FROM chat_spawns WHERE parent=?1 UNION ALL SELECT CASE WHEN first=?1 THEN second ELSE first END FROM chat_pairs WHERE first=?1 OR second=?1")?;
            for row in q.query_map([&caller],|r|r.get::<_,String>(0))? {let id=row?; if !ids.contains(&id){ids.push(id)} if ids.len()==20{break}}
        }else if let Some(raw)=args["session_ids"].as_array().filter(|v|v.len()<=20 && v.iter().all(|x|x.is_string())){
            for v in raw{let id=v.as_str().unwrap().to_owned(); if !ids.contains(&id){ids.push(id)}}
        }else{return Ok(text_result("`session_ids` must list at most 20 session ids.",true))}
        let mut sessions=Vec::new();
        let mut errors=Vec::new();
        for raw in ids{
            let session=db.query_row("SELECT s.id,coalesce(c.thread_id,s.id),s.project,c.id IS NOT NULL,t.title FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id LEFT JOIN session_titles t ON t.session_id=coalesce(c.thread_id,s.id) WHERE s.id=?1 OR c.thread_id=?1",[&raw],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,bool>(3)?,r.get::<_,Option<String>>(4)?))).optional()?;
            let reason=match session {
                _ if !valid(&raw)=>"`session_id` is not a session id.",
                None=>"No PPM session with that id is known in this project. Sessions PPM did not open (one running in a terminal, say) cannot be messaged.",
                Some((ref orig,_,_,_,_)) if orig==&caller=>"That is your own session; a session cannot message itself.",
                Some((_,_,ref owner,_,_)) if owner!=&project=>"That session belongs to another project; the session tools reach your own project only.",
                Some((orig,id,_,codex,title))=>{
                    let (parent,depth)=db.query_row("WITH RECURSIVE ancestry(id,n) AS (SELECT ?1,0 UNION ALL SELECT p.parent,n+1 FROM ancestry a JOIN chat_spawns p ON p.child=a.id WHERE n<64) SELECT (SELECT coalesce(c.thread_id,a.id) FROM ancestry a LEFT JOIN codex_sessions c ON c.id=a.id WHERE n=1),max(n) FROM ancestry",[&orig],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,i64>(1)?)))?;
                    let phase=s.chats.collab_status(&project,&orig);
                    sessions.push(json!({"sessionId":id,"title":title.unwrap_or_else(||format!("Session {}",id.chars().take(8).collect::<String>())),"providerId":if codex{"codex"}else{"claude"},"model":phase["model"],"phase":phase["phase"],"waitingFor":phase["waitingFor"],"spawnedBy":parent,"depth":depth,"lastAssistantText":phase["lastAssistantText"],"unreadReplies":s.collab_unread.count(&orig,&caller,consume),"updatedAt":phase["updatedAt"]}));
                    continue
                }
            };
            errors.push(format!("{}: {reason}",raw.chars().take(64).collect::<String>()));
        }
        let failed=sessions.is_empty() && !errors.is_empty();
        let mut result=json!({"sessions":sessions});
        if !errors.is_empty(){result["errors"]=json!(errors);}
        Ok(text_result(&serde_json::to_string_pretty(&result)?,failed))
    }).await
}

pub(crate) fn enabled(ai:&serde_json::Value, name:&str)->bool{
    let switches=&ai["ppm_tools"];
    switches[name].as_bool().unwrap_or_else(||{
        let intros:Vec<serde_json::Value>=serde_json::from_str(include_str!("../bootstrap/intros.json")).unwrap();
        intros.iter().filter_map(|i|i["tools"].as_array()).find(|tools|tools.iter().any(|x|x==name)).is_some_and(|tools|tools.iter().filter_map(|v|v.as_str()).any(|name|switches[name]==true))
    })
}

pub(crate) fn any_enabled(ai:&serde_json::Value)->bool{["session_status","send_to_session","create_session"].iter().any(|name|enabled(ai,name))}
