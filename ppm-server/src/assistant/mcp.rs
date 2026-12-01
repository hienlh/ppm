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
    pub(crate) fn config(&self)->Value{json!({"url":self.url,"bearer_token_env_var":"PPM_ASSISTANT_MCP_TOKEN","enabled_tools":["projects_list"],"default_tools_approval_mode":"approve","startup_timeout_sec":10,"tool_timeout_sec":1800})}
}
impl Drop for Access{fn drop(&mut self){self.store.0.lock().unwrap().remove(&self.token);}}

pub(crate) async fn handle(State(s):State<Server>,req:Request)->Response{
    if req.method()==axum::http::Method::OPTIONS{return StatusCode::NO_CONTENT.into_response();}
    let token=match bearer(&req){Ok(t)=>t,Err(r)=>return r};
    let session=token.and_then(|t|s.assistant_tokens.0.lock().unwrap().get(t).cloned());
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
        Some("tools/list")=>json!({"tools":[{"name":"projects_list","title":"List PPM projects","description":"List the projects registered in PPM, with their folders. Every other tool takes one of these names.","inputSchema":{"type":"object","properties":{},"required":[],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}}]}),
        Some("tools/call") if p["name"]=="projects_list"=>{
            match api::db(s,|db|{
                let mut st=db.prepare("SELECT name,path FROM projects WHERE name!='__assistant__' ORDER BY sort_order,rowid")?;
                let projects=st.query_map([],|r|Ok(json!({"name":r.get::<_,String>(0)?,"path":r.get::<_,String>(1)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(projects)
            }).await{Ok(projects)=>text_result(&project_text(projects),false),Err(_)=>return Json(err(id,-32603,"Internal error")).into_response()}
        }
        Some("tools/call")=>return Json(err(id,-32602,&format!("Unknown tool: {}",p["name"].as_str().unwrap_or("undefined").chars().take(60).collect::<String>()))).into_response(),
        _=>return Json(err(id,-32601,"Method not found")).into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

fn project_text(mut projects:Vec<Value>)->String{
    use serde::Serialize;
    let total=projects.len();
    loop {
        let mut value=json!({"projects":projects});
        if total!=projects.len(){value["omitted"]=json!(format!("{} more left out to keep this answer small; narrow the request to see them",total-projects.len()));}
        let mut buffer=Vec::new();
        let formatter=serde_json::ser::PrettyFormatter::with_indent(b" ");
        value.serialize(&mut serde_json::Serializer::with_formatter(&mut buffer,formatter)).expect("serializing JSON into a vector");
        if buffer.len()<=48*1024{return String::from_utf8(buffer).expect("JSON is UTF-8");}
        projects.truncate(projects.len()*4/5);
    }
}
