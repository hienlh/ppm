use crate::{accounts::CliLogin, api, claude::Connection, Server};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::{broadcast, mpsc};

#[derive(Clone, Default)]
pub struct Chats(Arc<Mutex<HashMap<String, Handle>>>);
#[derive(Clone)]
struct Handle {
    commands: mpsc::Sender<Value>,
    events: broadcast::Sender<Value>,
    state: Arc<Mutex<Value>>,
}

pub async fn upgrade(
    State(s): State<Server>,
    Path((project, id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    if q.get("token") != Some(s.token.as_ref()) {
        return api::Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
    let session = id.clone();
    let info = api::db(s.clone(), move |db| {
        use rusqlite::OptionalExtension;
        let path = api::project_path(db, &project)?;
        let title = db
            .query_row(
                "SELECT title FROM chat_sessions WHERE project=? AND id=?",
                rusqlite::params![project, session],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or(api::Failure(
                StatusCode::NOT_FOUND,
                "Session not found".into(),
            ))?;
        let started = db.query_row("SELECT EXISTS(SELECT 1 FROM claude_started_sessions WHERE id=?)",[session],|r| r.get::<_,bool>(0))?;
        Ok((path, title, started))
    })
    .await;
    let (path, title, started) = match info {
        Ok(x) => x,
        Err(e) => return e.into_response(),
    };
    let handle=s.chats.0.lock().unwrap().entry(id.clone()).or_insert_with(||{
        let (commands,rx)=mpsc::channel(64);let(events,_)=broadcast::channel(512);
        let h=Handle{commands,events,state:Arc::new(Mutex::new(json!({"type":"session_state","sessionId":id,"phase":"idle","streamSeq":0,"pendingApproval":null,"sessionTitle":title,"compactStatus":null,"turnStop":null,"permissionMode":null,"boundPermissionMode":null})))};
        tokio::spawn(run(s.clone(),started,id,PathBuf::from(path),rx,h.events.clone(),h.state.clone())); h
    }).clone();
    ws.on_upgrade(move |socket| attach(socket, handle))
}
async fn attach(mut ws: WebSocket, h: Handle) {
    let mut rx = h.events.subscribe();
    let initial = h.state.lock().unwrap().clone();
    if ws
        .send(Message::Text(initial.to_string().into()))
        .await
        .is_err()
    {
        return;
    }
    loop {
        tokio::select! {
            input=ws.recv()=>match input{
                Some(Ok(Message::Text(t)))=>if let Ok(v)=serde_json::from_str(&t){if h.commands.send(v).await.is_err(){return}},
                Some(Ok(Message::Close(_)))|None|Some(Err(_))=>return,_=>{}
            },
            output=rx.recv()=>match output{Ok(v)=>if ws.send(Message::Text(v.to_string().into())).await.is_err(){return},Err(_)=>return}
        }
    }
}
struct Turn {
    server: Server,
    id: String,
    cwd: PathBuf,
    events: broadcast::Sender<Value>,
    state: Arc<Mutex<Value>>,
    seen: std::collections::HashSet<String>,
    started: bool,
}
impl Turn {
    fn emit(&self, mut event: Value) {
        let mut s = self.state.lock().unwrap();
        match event["type"].as_str() {
            Some("phase_changed") => {
                if s["phase"] == event["phase"] { return; }
                s["phase"] = event["phase"].clone();
            }
            Some("approval_request") => s["pendingApproval"] = event.clone(),
            Some("done") => {
                s["phase"] = json!("idle");
                s["pendingApproval"] = Value::Null;
            }
            _ => {}
        }
        if matches!(
            event["type"].as_str(),
            Some("text" | "done" | "tool_use" | "tool_result")
        ) {
            let seq = s["streamSeq"].as_u64().unwrap_or(0) + 1;
            s["streamSeq"] = json!(seq);
            event["streamSeq"] = json!(seq);
        }
        let _ = self.events.send(event);
    }
    async fn execute(&mut self, msg: Value, rx: &mut mpsc::Receiver<Value>) -> io::Result<()> {
        let client = msg["clientMessageId"].as_str().unwrap_or("");
        if !client.is_empty() && !self.seen.insert(client.into()) {
            return Ok(());
        }
        self.emit(
            json!({"type":"message_accepted","clientMessageId":client,"content":msg["content"]}),
        );
        self.emit(json!({"type":"phase_changed","phase":"initializing"}));
        let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
        let mode = match msg["permissionMode"].as_str() {
            Some("plan") => "plan",
            _ => "default",
        };
        let args = [
            "--include-partial-messages",
            if self.started {
                "--resume"
            } else {
                "--session-id"
            },
            &self.id,
            "--permission-mode",
            mode,
            "--model",
            msg["model"].as_str().unwrap_or("haiku"),
        ];
        let mut conn = Connection::spawn(cli.as_ref(), &self.cwd, &CliLogin::default(), &args)?;
        if mode == "plan" {
            conn.initialize().await?;
        } else {
            conn.initialize_with(json!({"subtype":"initialize","hooks":{"PreToolUse":[{"matcher":"Bash|Write|Edit|MultiEdit|NotebookEdit","hookCallbackIds":["approve-write"]}]}})).await?;
        }
        let turn = uuid::Uuid::new_v4().to_string();
        conn.send(&json!({"type":"user","uuid":turn,"session_id":self.id,"parent_tool_use_id":null,"message":{"role":"user","content":msg["content"]}})).await?;
        self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":client}));
        self.emit(json!({"type":"phase_changed","phase":"thinking"}));
        let mut pending = HashMap::new();
        loop {
            tokio::select! {
                input=rx.recv()=>{let Some(v)=input else{return Ok(())};match v["type"].as_str(){
                    Some("cancel")=>{conn.send(&json!({"type":"control_request","request_id":uuid::Uuid::new_v4().to_string(),"request":{"subtype":"interrupt"}})).await?;}
                    Some("approval_response")=>{if let Some(id)=v["requestId"].as_str(){if let Some((hook,input))=pending.remove(id){
                        let answer=if hook {json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":if v["approved"]==true{"allow"}else{"deny"},"permissionDecisionReason":"User decision"}})}else if v["approved"]==true{json!({"behavior":"allow","updatedInput":input})}else{json!({"behavior":"deny","message":"Denied by user"})};
                        conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":answer}})).await?;
                        self.state.lock().unwrap()["pendingApproval"]=Value::Null;
                    }}}
                    Some("message")=>self.emit(json!({"type":"error","message":"Another turn is running"})),_=>{}
                }},
                frame=conn.receive()=>{let f=frame?;match f["type"].as_str(){
                    Some("system") if f["subtype"]=="init"=>{
                        let needs_auth:Vec<_>=f["mcp_servers"].as_array().into_iter().flatten()
                            .filter(|entry|entry["status"]=="needs-auth")
                            .filter_map(|entry|entry["name"].as_str()).collect();
                        self.emit(json!({"type":"mcp_status","needsAuth":needs_auth}));
                        if self.started {continue;}

                        let id=self.id.clone();
                        api::db(self.server.clone(),move|db|{
                            db.execute("INSERT OR IGNORE INTO claude_started_sessions(id) VALUES (?)",[id])?;
                            Ok(())
                        }).await.map_err(|e|io::Error::other(e.1))?;
                        self.started=true;
                    }
                    Some("stream_event") if f["event"]["delta"]["type"]=="text_delta"=>{self.emit(json!({"type":"phase_changed","phase":"streaming"}));self.emit(json!({"type":"text","content":f["event"]["delta"]["text"]}));}
                    Some("control_request")=>{
                        let id=f["request_id"].as_str().unwrap_or("");
                        if f["request"]["subtype"]=="can_use_tool"{
                            pending.insert(id.to_owned(),(false,f["request"]["input"].clone()));
                            self.emit(json!({"type":"approval_request","requestId":id,"tool":f["request"]["tool_name"],"input":f["request"]["input"],"origin":"ppm"}));
                        }else if f["request"]["subtype"]=="hook_callback" && f["request"]["callback_id"]=="approve-write" && f["request"]["input"]["hook_event_name"]=="PreToolUse"{
                            let tool=&f["request"]["input"];
                            pending.insert(id.to_owned(),(true,tool["tool_input"].clone()));
                            self.emit(json!({"type":"approval_request","requestId":id,"tool":tool["tool_name"],"input":tool["tool_input"],"origin":"ppm"}));
                        }else{conn.send(&json!({"type":"control_response","response":{"request_id":id,"subtype":"error","error":"Unsupported control request"}})).await?;}
                    }
                    Some("assistant"|"user")=>for block in f["message"]["content"].as_array().into_iter().flatten(){match block["type"].as_str(){
                        Some("tool_use")=>self.emit(json!({"type":"tool_use","tool":block["name"],"input":block["input"],"toolUseId":block["id"]})),
                        Some("tool_result")=>self.emit(json!({"type":"tool_result","output":block["content"],"toolUseId":block["tool_use_id"]})),_=>{}
                    }},
                    Some("result")=>{self.emit(json!({"type":"done","sessionId":self.id,"resultSubtype":f["subtype"],"numTurns":f["num_turns"],"costUsd":f["total_cost_usd"]}));let _=conn.finish().await;return Ok(())},
                    _=>{}
                }}
            }
        }
    }
}
async fn run(
    server:Server,
    started:bool,
    id: String,
    cwd: PathBuf,
    mut rx: mpsc::Receiver<Value>,
    events: broadcast::Sender<Value>,
    state: Arc<Mutex<Value>>,
) {
    let mut turn = Turn {
        id,
        cwd,
        events,
        state,
        server,
        started,
        seen: Default::default(),
    };
    while let Some(msg) = rx.recv().await {
        if msg["type"] == "message" {
            if let Err(e) = turn.execute(msg, &mut rx).await {
                turn.emit(json!({"type":"error","message":e.to_string()}));
                turn.emit(json!({"type":"done","sessionId":turn.id,"resultSubtype":"error"}));
            }
        }
    }
}
