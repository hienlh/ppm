pub mod catalog;
pub mod chat_tab;
mod command;
pub(crate) mod worker_api;
pub mod binding;
pub mod mcp;
pub mod host;
pub mod notify;
pub mod vscode_api;
use crate::{api, Server};
use axum::{
    extract::{
        ws::{Message, WebSocket},
        State,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};
use std::{io, sync::Arc};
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

async fn contributions(s:&Server)->Result<Value,api::Failure>{
    let mut result=json!({"commands":[],"keybindings":[],"menus":{},"views":{},"deepLinkCommands":[],"configuration":{}});
    for e in catalog::entries(s).await?.into_iter().filter(|e|e.enabled){
        let id=e.manifest["id"].as_str().unwrap();let c=&e.manifest["contributes"];
        let owned=|items:&Value|items.as_array().into_iter().flatten().cloned().map(|mut item|{item["extId"]=json!(id);item}).collect::<Vec<_>>();
        for key in ["commands","keybindings"]{result[key].as_array_mut().unwrap().extend(owned(&c[key]));}
        for key in ["menus","views"]{for (place,items) in c[key].as_object().into_iter().flatten(){
            let group=result[key].as_object_mut().unwrap().entry(place).or_insert_with(||json!([]));
            group.as_array_mut().unwrap().extend(owned(items));
        }}
        if let Some(props)=c["configuration"].get("properties"){result["configuration"][id]=props.clone();}
        for cmd in c["deepLinkCommands"].as_array().into_iter().flatten(){
            if c["commands"].as_array().into_iter().flatten().any(|v|&v["command"]==cmd){
                result["deepLinkCommands"].as_array_mut().unwrap().push(cmd.clone());
            }
        }
    }
    Ok(result)
}
pub async fn http_contributions(State(s):State<Server>)->api::Reply{Ok(api::ok(contributions(&s).await?))}

/// The host if one is running, never starting one: what the catalog's reads and removals need
/// (the reference answers them from its database and its set of activated ids).
pub(crate) async fn running(s: &Server) -> Option<host::Host> {
    s.extensions.lock().await.as_ref().filter(|h| !h.stopped()).cloned()
}

pub(crate) async fn ready(s: &Server) -> io::Result<host::Host> {
    let mut slot = s.extensions.lock().await;
    if let Some(host) = slot.as_ref().filter(|h| !h.stopped()) {
        return Ok(host.clone());
    }
    let root = crate::app_files::root()?;
    let host = host::Host::spawn(&root, s.into())?;
    for entry in catalog::entries(s).await.map_err(|e|io::Error::other(e.1))?.iter().filter(|e|e.enabled) {
        catalog::activate(s,&host,entry).await?;
    }
    *slot = Some(host.clone());
    Ok(host)
}

/// Eager background extension discovery + activation at server boot (`extensionService.startup()`
/// in TS `src/server/index.ts:1447`). Skips in minimal mode or when the extension host script
/// is absent in the working directory; a single failing extension is logged without failing
/// the host or other extensions.
pub(crate) async fn startup(s: Server) {
    if s.minimal_mode {
        return;
    }
    let _ = tokio::fs::create_dir_all(s.home.join("extensions")).await;
    let Ok(root) = crate::app_files::root() else {
        return;
    };
    if !root.join(crate::app_files::script("scripts/extension-host/main.ts")).is_file() {
        return;
    }
    let entries = match catalog::entries(&s).await {
        Ok(list) => list,
        Err(e) => {
            eprintln!("[ExtService] startup failed reading catalog: {}", e.1);
            return;
        }
    };
    let enabled: Vec<_> = entries.into_iter().filter(|e| e.enabled).collect();
    if enabled.is_empty() {
        return;
    }
    let mut slot = s.extensions.lock().await;
    if slot.as_ref().is_some_and(|h| !h.stopped()) {
        return;
    }
    let host = match host::Host::spawn(&root, (&s).into()) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("[ExtService] startup failed to spawn host: {e}");
            return;
        }
    };
    let mut activated = 0usize;
    let mut failed = 0usize;
    for entry in &enabled {
        let id = entry.manifest["id"].as_str().unwrap_or("unknown");
        match catalog::activate(&s, &host, entry).await {
            Ok(()) => activated += 1,
            Err(e) => {
                failed += 1;
                eprintln!("[ExtService] Failed to activate {id} on startup: {e}");
            }
        }
    }
    *slot = Some(host);
    eprintln!(
        "[ExtService] startup: enabled={} activated={} failed={}",
        enabled.len(),
        activated,
        failed
    );
}

pub async fn upgrade(
    State(s): State<Server>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
    ws: api::MaybeUpgrade,
) -> Response {
    if !api::ws_authorized(&s, raw.as_deref()).await {
        return api::Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
    let ws = match api::upgrade_of(ws) { Ok(w) => w, Err(r) => return r };
    ws.on_upgrade(move |socket| serve(s, socket))
}

async fn serve(s: Server, mut socket: WebSocket) {
    let id = uuid::Uuid::new_v4().to_string();
    // Counted while open: `showComposer` answers at once when no tab could show it (TS `getExtClientCount`).
    let _client = s.ext_bridge.connect();
    let (out, mut outputs) = tokio::sync::mpsc::channel::<Value>(32);
    let mut relay = None;
    let mut generation = None::<host::Host>;
    loop {
        tokio::select! {
            input=socket.recv()=>{
                let Some(Ok(Message::Text(raw)))=input else{break};
                let Ok(msg)=serde_json::from_str::<Value>(&raw) else{continue};
                // A browser's answer to a prompt an extension raised; a key left out is TS's `undefined`.
                let answer=|key:&str|msg.get(key).cloned();
                match msg["type"].as_str(){
                    Some("quickpick:resolve")=>{s.ext_bridge.resolve(msg["requestId"].as_str().unwrap_or(""),answer("selected"));continue}
                    Some("inputbox:resolve")=>{s.ext_bridge.resolve(msg["requestId"].as_str().unwrap_or(""),answer("value"));continue}
                    Some("composer:resolve")=>{s.ext_bridge.resolve(msg["requestId"].as_str().unwrap_or(""),answer("result"));continue}
                    Some("notification:action")=>{s.ext_bridge.resolve(msg["id"].as_str().unwrap_or(""),answer("action"));continue}
                    Some("client:timezone")=>{
                        if let Some(report)=s.ext_bridge.record_time_zone(&msg["timeZone"],&msg["deviceId"]){
                            if let Some(host)=s.extensions.lock().await.as_ref(){host.notify("client:timezone",report);}
                        }
                        continue
                    }
                    _=>{}
                }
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
                            let ev=if msg["type"]=="ready"{json!({"type":"contributions:update","contributions":contributions(&s).await.unwrap_or(Value::Null),"activationErrors":{(ID):error.to_string()}})}else{notice(&error.to_string())};
                            if socket.send(Message::Text(ev.to_string().into())).await.is_err(){break}continue
                        }
                    }
                }
                let host=generation.as_ref().unwrap().clone();
                if msg["type"]=="ready"{
                    let ev=json!({"type":"contributions:update","contributions":contributions(&s).await.unwrap_or(Value::Null)});
                    if socket.send(Message::Text(ev.to_string().into())).await.is_err(){break}
                    continue
                }
                if msg["type"]=="command:execute" {
                    if let Ok(rows)=catalog::entries(&s).await{
                        if let Some(owner)=rows.iter().find(|row|row.enabled && row.manifest["contributes"]["commands"].as_array().into_iter().flatten().any(|c|c["command"]==msg["command"])){
                            s.extension_browser.remember(owner.manifest["id"].as_str().unwrap(),&id,&out);
                        }
                    }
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
    s.extension_browser.disconnect(&id);
    if let Some(relay) = relay {
        relay.abort();
    }
}
fn notice(message: &str) -> Value {
    json!({"type":"notification","level":"error","id":uuid::Uuid::new_v4().to_string(),"message":message})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn startup_skips_in_minimal_mode_without_creating_extensions_dir() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = crate::test_server(dir.path());
        s.minimal_mode = true;
        startup(s).await;
        assert!(!dir.path().join("extensions").exists());
    }
}
