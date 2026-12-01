use super::*;
use crate::mcp_http::{bearer,err,message,text_result};
use axum::{extract::Request,response::{IntoResponse,Response},Json};
use std::{collections::HashMap,io,sync::{Arc,Mutex}};

#[derive(Clone,Default)]
pub(crate) struct Tokens(Arc<Mutex<HashMap<String,String>>>);

pub(crate) struct Access {
    store:Tokens,
    token:String,
    url:String,
    file:tempfile::NamedTempFile,
}
impl Access{
    pub(crate) fn new(server:&Server,session:&str)->io::Result<Self>{
        let token=uuid::Uuid::new_v4().simple().to_string();
        let port=std::env::var("PPM_RS_PORT").unwrap_or_else(|_|"8303".into());
        let url=format!("http://127.0.0.1:{port}/api/assistant-mcp");
        let file=tempfile::NamedTempFile::new_in(&*server.home)?;
        serde_json::to_writer(file.as_file(),&json!({"mcpServers":{"ppm-assistant":{"type":"http","url":url,"headers":{"Authorization":format!("Bearer {token}")}}}}))?;
        server.assistant_tokens.0.lock().unwrap().insert(token.clone(),session.to_owned());
        Ok(Self{store:server.assistant_tokens.clone(),token,url,file})
    }
    pub(crate) fn path(&self)->&str{self.file.path().to_str().unwrap()}
    pub(crate) fn configure(&self,cmd:&mut tokio::process::Command){cmd.env("PPM_ASSISTANT_MCP_TOKEN",&self.token);}
    pub(crate) fn config(&self)->Value{json!({"url":self.url,"bearer_token_env_var":"PPM_ASSISTANT_MCP_TOKEN","enabled_tools":["projects_list","project_add","git_status","git_log","git_diff","git_branches","git_stage","git_discard","git_undo","git_commit","git_sync","git_branch","git_stash","git_history","schedules_list","schedule_get","schedule_save","schedule_delete","schedule_run_now","project_update","project_remove","ui_get_state","ui_open_tab","ui_focus_tab","ui_switch_project","ui_move_tab","settings_get","settings_set","settings_history","settings_undo"],"default_tools_approval_mode":"approve","startup_timeout_sec":10,"tool_timeout_sec":1800})}
}
impl Drop for Access{fn drop(&mut self){self.store.0.lock().unwrap().remove(&self.token);}}

pub(crate) async fn handle(State(s):State<Server>,req:Request)->Response{
    if req.method()==axum::http::Method::OPTIONS{return StatusCode::NO_CONTENT.into_response();}
    let token=match bearer(&req){Ok(t)=>t,Err(r)=>return r};
    let session=token.and_then(|t|s.assistant_tokens.0.lock().unwrap().get(t).cloned());
    let caller=session.clone().unwrap_or_default();
    let allowed=if let Some(id)=session{
        api::db(s.clone(),move|db|Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM assistant_sessions WHERE id=?1 OR id IN (SELECT id FROM codex_sessions WHERE thread_id=?1))",[id],|r|r.get::<_,bool>(0))?)).await.unwrap_or(false)
    }else{false};
    if !allowed{return (StatusCode::UNAUTHORIZED,Json(json!({"error":"A PPM Assistant session token is required"}))).into_response();}
    let msg=match message(req).await{Ok(v)=>v,Err(r)=>return r};
    let id=&msg["id"];
    let p=&msg["params"];
    let result=match msg["method"].as_str(){
        Some("initialize")=>json!({"protocolVersion":match p["protocolVersion"].as_str(){Some(v@("2025-03-26"|"2024-11-05"))=>v,_=>"2025-06-18"},"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"ppm-assistant","version":"1.0.0"}}),
        Some("ping")=>json!({}),
        Some("tools/list")=>{
            // The reference's order: projects_list and project_add first, the families, then project_update/remove, then the settings tools.
            let mut tools=vec![json!({"name":"projects_list","title":"List PPM projects","description":"List the projects registered in PPM, with their folders. Every other tool takes one of these names.","inputSchema":{"type":"object","properties":{},"required":[],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}})];
            tools.push(serde_json::from_str(include_str!("project-add-tool.json")).expect("project_add definition"));
            let git: Vec<Value> = serde_json::from_str(include_str!("git-tools.json")).expect("git tool definitions");
            tools.extend(git);
            let schedules: Vec<Value> = serde_json::from_str(include_str!("schedule-tools.json")).expect("schedule tool definitions");
            tools.extend(schedules);
            let projects: Vec<Value> = serde_json::from_str(include_str!("project-tools.json")).expect("project tool definitions");
            tools.extend(projects);
            let ui: Vec<Value> = serde_json::from_str(include_str!("ui-tools.json")).expect("ui tool definitions");
            tools.extend(ui);
            if api::db(s, |db| Ok(settings_tools::tools_on(db))).await.unwrap_or(false) {
                let settings: Vec<Value> = serde_json::from_str(include_str!("settings-tools.json")).expect("settings tool definitions");
                tools.extend(settings);
            }
            json!({"tools":tools})
        }
        Some("tools/call") if matches!(p["name"].as_str(),Some("settings_get"|"settings_history"))=>{
            let args=p["arguments"].clone();
            let history=p["name"]=="settings_history";
            match api::db(s,move|db|Ok(if !settings_tools::tools_on(db){Err(settings_tools::OFF.to_owned())}
                else if history{settings_tools::history(db,&args)}else{settings_tools::get(db,&args)})).await {
                Ok(Ok(value))=>text_result(&bounded_json(value,history.then_some("changes")),false),
                Ok(Err(error))=>text_result(&error,true),
                Err(_)=>return Json(err(id,-32603,"Internal error")).into_response(),
            }
        }
        Some("tools/call") if matches!(p["name"].as_str(),Some("settings_set"|"settings_undo"))=>{
            // Held open until the user answers the card (or Full mode answers it), however long that takes.
            match super::settings_write::call(&s,&caller,p["name"]=="settings_undo",p["arguments"].clone()).await{
                Ok(value)=>text_result(&bounded_json(value,None),false),
                Err(super::settings_write::Refusal::Text(error))=>text_result(&error,true),
                Err(super::settings_write::Refusal::NotApproved(value))=>text_result(&bounded_json(value,None),true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n|super::ui_tools::UI_TOOLS.contains(&n))=>{
            // A round trip to the device chatting in this session; it answers `no-device` at once when there is none.
            super::ui_tools::call(&s,&super::ui_env::LiveEnv{s:s.clone()},&caller,p["name"].as_str().unwrap_or_default(),&p["arguments"]).await
        }
        Some("tools/call") if matches!(p["name"].as_str(),Some("project_add"|"project_update"|"project_remove"))=>{
            // Held open until the user answers the card (or Full mode answers it), however long that takes.
            match super::project_tools::call(&s,&caller,p["name"].as_str().unwrap_or_default(),p["arguments"].clone()).await{
                Ok(value)=>text_result(&bounded_json(value,None),false),
                Err(super::settings_write::Refusal::Text(error))=>text_result(&error,true),
                Err(super::settings_write::Refusal::NotApproved(value))=>text_result(&bounded_json(value,None),true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n|super::git_tools::TOOLS.contains(&n))=>{
            // Reads answer at once; every write is held open until the user answers its card (or Full mode answers it).
            let name=p["name"].as_str().unwrap_or_default();
            let list_key=match name{"git_status"|"git_log"=>Some(if name=="git_log"{"commits"}else{"files"}),_=>None};
            match super::git_tools::call(&s,&caller,name,p["arguments"].clone()).await{
                Ok(value)=>text_result(&bounded_json(value,list_key),false),
                Err(super::settings_write::Refusal::Text(error))=>text_result(&error,true),
                Err(super::settings_write::Refusal::NotApproved(value))=>text_result(&bounded_json(value,None),true),
            }
        }
        Some("tools/call") if matches!(p["name"].as_str(),Some("schedules_list"|"schedule_get"|"schedule_save"|"schedule_delete"|"schedule_run_now"))=>{
            // Reads answer at once; every write is held open until the user answers its card (or Full mode answers it).
            match super::schedule_tools::call(&s,&caller,p["name"].as_str().unwrap_or_default(),p["arguments"].clone()).await{
                Ok(value)=>text_result(&bounded_json(value,Some("schedules")),false),
                Err(super::settings_write::Refusal::Text(error))=>text_result(&error,true),
                Err(super::settings_write::Refusal::NotApproved(value))=>text_result(&bounded_json(value,None),true),
            }
        }
        Some("tools/call") if p["name"]=="projects_list"=>{
            match api::db(s,|db|{
                let mut st=db.prepare("SELECT name,path FROM projects WHERE name!='__assistant__' ORDER BY sort_order,rowid")?;
                let projects=st.query_map([],|r|Ok(json!({"name":r.get::<_,String>(0)?,"path":r.get::<_,String>(1)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(projects)
            }).await{Ok(projects)=>text_result(&bounded_json(json!({"projects":projects}),Some("projects")),false),Err(_)=>return Json(err(id,-32603,"Internal error")).into_response()}
        }
        Some("tools/call")=>return Json(err(id,-32602,&format!("Unknown tool: {}",p["name"].as_str().unwrap_or("undefined").chars().take(60).collect::<String>()))).into_response(),
        _=>return Json(err(id,-32601,"Method not found")).into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

pub(super) fn bounded_json(mut value:Value, list_key:Option<&str>)->String{
    use serde::Serialize;
    const MAX:usize=48*1024;
    let total=list_key.and_then(|key|value[key].as_array()).map_or(0,Vec::len);
    loop {
        let mut buffer=Vec::new();
        let formatter=serde_json::ser::PrettyFormatter::with_indent(b" ");
        value.serialize(&mut serde_json::Serializer::with_formatter(&mut buffer,formatter)).expect("serializing JSON into a vector");
        if buffer.len()<=MAX{return String::from_utf8(buffer).expect("JSON is UTF-8");}
        if let Some(items)=list_key.and_then(|key|value.get_mut(key)).and_then(Value::as_array_mut).filter(|items|!items.is_empty()){
            items.truncate(items.len()*4/5);
            let omitted=total-items.len();
            value["omitted"]=json!(format!("{omitted} more left out to keep this answer small; narrow the request to see them"));
        }else{
            return format!("{}\n… [answer cut at {MAX} bytes; narrow the request]",String::from_utf8_lossy(&buffer[..MAX-120]));
        }
    }
}
