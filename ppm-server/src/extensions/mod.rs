pub mod host;
pub mod notify;
use crate::{api, Server};
use axum::{
    extract::{
        ws::{Message, WebSocket},
        Query, State, WebSocketUpgrade,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};
use std::{collections::HashMap, io, sync::Arc};
use tokio::sync::Mutex;

pub type Runtime = Arc<Mutex<Option<host::Host>>>;
const ID: &str = "@ppm/ext-git-graph";

fn browser_event(frame: &Value) -> Option<Value> {
    let method = frame["method"].as_str()?.strip_prefix("window:")?;
    let keys: &[&str] = match method {
        "webview:create" => &[
            "panelId",
            "extensionId",
            "viewType",
            "title",
            "projectPath",
            "preferWindow",
        ],
        "webview:html" => &["panelId", "html"],
        "webview:postMessage" => &["panelId", "message"],
        "webview:dispose" => &["panelId"],
        "tree:update" => &["viewId", "items"],
        "tree:refresh" => &["viewId"],
        "statusbar:update" => &["item"],
        "statusbar:remove" => &["itemId"],
        _ => return None,
    };
    let mut event = json!({"type":method});
    for (key, value) in keys.iter().zip(frame["params"].as_array()?) {
        if !value.is_null() {
            event[*key] = value.clone();
        }
    }
    Some(event)
}

fn contributions() -> Value {
    let manifest: Value =
        serde_json::from_str(include_str!("../../../packages/ext-git-graph/package.json"))
            .expect("valid bundled manifest");
    let c = &manifest["contributes"];
    let owned = |list: &Value| -> Vec<Value> {
        list.as_array()
            .into_iter()
            .flatten()
            .cloned()
            .map(|mut item| {
                item["extId"] = json!(ID);
                item
            })
            .collect()
    };
    let mut menus = json!({});
    for (location, items) in c["menus"].as_object().into_iter().flatten() {
        menus[location] = json!(owned(items));
    }
    json!({"commands":owned(&c["commands"]),"keybindings":owned(&c["keybindings"]),"menus":menus,"views":{},
        "deepLinkCommands":[],"configuration":{(ID):c["configuration"]["properties"]}})
}

pub async fn http_contributions() -> axum::Json<Value> {
    api::ok(contributions())
}

async fn ready(s: &Server) -> io::Result<host::Host> {
    let mut slot = s.extensions.lock().await;
    if let Some(host) = slot.as_ref().filter(|h| !h.stopped()) {
        return Ok(host.clone());
    }
    let root = std::env::current_dir()?;
    let host = host::Host::spawn(&root, s.into())?;
    let folder = root.join("packages/ext-git-graph");
    let port = std::env::var("PPM_RS_PORT").unwrap_or_else(|_| "8291".into());
    let result = host
        .call(
            "ext:activate",
            json!([
                ID,
                folder.join("src/extension.ts"),
                folder,
                {},
                format!("http://127.0.0.1:{port}"),
                s.token.as_str(),
                s.home.join("extension-data").join(ID)
            ]),
        )
        .await?;
    if result["ok"] != true {
        return Err(io::Error::other(
            result["error"]
                .as_str()
                .unwrap_or("Activation failed")
                .to_owned(),
        ));
    }
    *slot = Some(host.clone());
    Ok(host)
}

pub async fn upgrade(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    if q.get("token") != Some(&*s.token) {
        return api::Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
    ws.on_upgrade(move |socket| serve(s, socket))
}

async fn serve(s: Server, mut socket: WebSocket) {
    let id = uuid::Uuid::new_v4().to_string();
    let (out, mut outputs) = tokio::sync::mpsc::channel::<Value>(32);
    let mut relay = None;
    let mut generation = None::<host::Host>;
    loop {
        tokio::select! {
            input=socket.recv()=>{
                let Some(Ok(Message::Text(raw)))=input else{break};
                let Ok(msg)=serde_json::from_str::<Value>(&raw) else{continue};
                if msg["type"]=="ready" {
                    if socket.send(Message::Text(json!({"type":"client:hello","clientId":id}).to_string().into())).await.is_err(){break}
                }
                if generation.as_ref().is_none_or(|h|h.stopped()){
                    match ready(&s).await{
                        Ok(host)=>{
                            if let Some(previous)=relay.take(){tokio::task::JoinHandle::abort(&previous);}
                            let mut events=host.events.subscribe();let send=out.clone();
                            relay=Some(tokio::spawn(async move{while let Ok(event)=events.recv().await{if send.send(event).await.is_err(){break}}}));
                            generation=Some(host);
                        }
                        Err(error)=>{
                            let ev=if msg["type"]=="ready"{json!({"type":"contributions:update","contributions":contributions(),"activationErrors":{(ID):error.to_string()}})}else{notice(&error.to_string())};
                            if socket.send(Message::Text(ev.to_string().into())).await.is_err(){break}continue
                        }
                    }
                }
                let host=generation.as_ref().unwrap().clone();
                if msg["type"]=="ready"{
                    let ev=json!({"type":"contributions:update","contributions":contributions()});
                    if socket.send(Message::Text(ev.to_string().into())).await.is_err(){break}
                    continue
                }
                let send=out.clone();
                tokio::spawn(async move{
                    let (method,args)=match msg["type"].as_str(){
                        Some("command:execute")=>{let mut args=vec![msg["command"].clone()];args.extend(msg["args"].as_array().into_iter().flatten().cloned());("ext:command:execute",json!(args))}
                        Some("tree:expand")=>("ext:tree:expand",json!([msg["viewId"],msg["itemId"]])),
                        Some("webview:message")=>("ext:webview:message",json!([msg["panelId"],msg["message"]])),
                        Some("webview:close")=>("ext:webview:close",json!([msg["panelId"]])),_=>return,
                    };
                    let response=match host.call(method,args).await{
                        Ok(v) if v["ok"]==false=>notice(v["error"].as_str().unwrap_or("Extension request failed")),
                        Ok(v) if method=="ext:tree:expand"=>json!({"type":"tree:update","viewId":msg["viewId"],"parentId":msg["itemId"],"items":v["items"]}),
                        Ok(_)=>return,Err(e)=>notice(&e.to_string())
                    };let _=send.send(response).await;
                });
            }
            Some(event)=outputs.recv()=>if socket.send(Message::Text(event.to_string().into())).await.is_err(){break}
        }
    }
    if let Some(relay) = relay {
        relay.abort();
    }
}
fn notice(message: &str) -> Value {
    json!({"type":"notification","level":"error","id":uuid::Uuid::new_v4().to_string(),"message":message})
}
