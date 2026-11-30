use crate::{api, Server};
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, Write},
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default, Clone)]
pub struct Tokens(Arc<Mutex<HashMap<String, (String, String, String)>>>);
pub struct Access {
    tokens: Tokens,
    token: String,
    file: tempfile::NamedTempFile,
}
impl Access {
    pub fn new(s: &Server, session: &str, owner: &str, origin:&str) -> io::Result<Self> {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let port = std::env::var("PPM_RS_PORT").unwrap_or_else(|_| "8303".into());
        let mut file = tempfile::NamedTempFile::new_in(&*s.home)?;
        write!(
            file,
            "{}",
            json!({"mcpServers":{"ppm-ext":{"type":"http","url":format!("http://127.0.0.1:{port}/api/ext-mcp"),"headers":{"Authorization":format!("Bearer {token}")}}}})
        )?;
        let mut tokens = s.ext_tokens.0.lock().unwrap();
        if tokens.len() >= 256 {
            return Err(io::Error::other("Too many active extension MCP sessions"));
        }
        tokens.insert(token.clone(), (session.into(), owner.into(), origin.into()));
        Ok(Self {
            tokens: s.ext_tokens.clone(),
            token,
            file,
        })
    }
    pub fn path(&self) -> &str {
        self.file.path().to_str().unwrap()
    }
}
impl Drop for Access {
    fn drop(&mut self) {
        self.tokens.0.lock().unwrap().remove(&self.token);
    }
}
fn err(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
fn text_result(text: &str, failed: bool) -> Value {
    let mut v = json!({"content":[{"type":"text","text":text}]});
    if failed {
        v["isError"] = json!(true);
    }
    v
}
pub async fn handle(State(s): State<Server>, req: Request) -> Response {
    if req.headers().get("origin").is_some_and(|v| !v.is_empty()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"Browser requests are not accepted"})),
        )
            .into_response();
    }
    let token = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(k, _)| k.eq_ignore_ascii_case("bearer"))
        .map(|(_, v)| v);
    let binding = token.and_then(|v| s.ext_tokens.0.lock().unwrap().get(v).cloned());
    let Some((session, owner, origin)) = binding else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"A chat session token is required"})),
        )
            .into_response();
    };
    if req.method() == Method::DELETE {
        return StatusCode::NO_CONTENT.into_response();
    }
    if req.method() != Method::POST {
        return (StatusCode::METHOD_NOT_ALLOWED, [("allow", "POST, DELETE")]).into_response();
    }
    let Ok(bytes) = to_bytes(req.into_body(), 65536).await else {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(err(&Value::Null, -32600, "Request too large")),
        )
            .into_response();
    };
    let Ok(msg) = serde_json::from_slice::<Value>(&bytes) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(err(&Value::Null, -32700, "Parse error")),
        )
            .into_response();
    };
    if msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
        return (
            StatusCode::BAD_REQUEST,
            Json(err(
                &Value::Null,
                -32600,
                "Expected one JSON-RPC 2.0 message",
            )),
        )
            .into_response();
    }
    let id = &msg["id"];
    if id.is_null() {
        return StatusCode::ACCEPTED.into_response();
    }
    let p = &msg["params"];
    let result = match msg["method"].as_str().unwrap() {
        "initialize" => {
            json!({"protocolVersion":match p["protocolVersion"].as_str(){Some(v@("2025-03-26"|"2024-11-05"))=>v,_=>"2025-06-18"},"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"ppm-ext","version":"1.0.0"}})
        }
        "ping" => json!({}),
        method @ ("tools/list" | "tools/call") => {
            let oid = owner.clone();
            let sid = session.clone();
            let db=api::db(s.clone(),move|db|{
                let row:Option<(String,bool)>=db.query_row("SELECT binding,closed FROM extension_sessions WHERE id=? AND owner=? AND bindable",rusqlite::params![sid,oid],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
                let mut tools=Vec::new();
                let Some((raw,false))=row else{return Ok((Value::Null,tools));};
                let b:Value=serde_json::from_str(&raw)?;
                for set in b["toolsets"].as_array().into_iter().flatten().filter_map(Value::as_str){
                    let row:Option<(String,bool,Option<String>)>=db.query_row("SELECT t.definition,e.enabled,t.handle FROM extension_toolsets t JOIN extension_catalog e ON e.id=t.owner WHERE t.owner=? AND t.id=?",rusqlite::params![oid,set],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
                    if let Some((raw,enabled,handle))=row{
                        let def:Value=serde_json::from_str(&raw)?;
                        for tool in def["tools"].as_array().into_iter().flatten(){
                            let mut listing=tool.clone();let name=tool["name"].as_str().unwrap_or("");
                            listing["name"]=json!(format!("{set}_{name}"));
                            tools.push((listing,set.to_owned(),name.to_owned(),enabled,handle.is_some()));
                        }
                    }
                } Ok((b,tools))
            }).await;
            let Ok((binding, list)) = db else {
                return Json(err(id, -32603, "Internal error")).into_response();
            };
            if method == "tools/list" {
                json!({"tools":list.into_iter().map(|v|v.0).collect::<Vec<_>>()})
            } else {
                let exposed = p["name"].as_str().unwrap_or("undefined");
                match list.into_iter().find(|v| v.0["name"] == exposed) {
                    Some((_, _, _, false, _)) => {
                        text_result("Tiện ích cung cấp công cụ này đã bị tắt", true)
                    }
                    Some((_, _, _, _, false)) => {
                        text_result("Tiện ích đang khởi động, thử lại sau 30 giây", true)
                    }
                    Some((_, set, name, true, true)) => {
                        let h = match super::ready(&s).await {
                            Ok(h) => h,
                            Err(_) => {
                                return Json(err(id, -32603, "Internal error")).into_response()
                            }
                        };
                        let call_id = uuid::Uuid::new_v4().to_string();
                        let request = json!([{"extensionId":owner,"toolsetId":set,"name":name,"args":p["arguments"],"ctx":{"sessionId":session,"turnOrigin":origin},"callId":call_id}]);
                        match h
                            .call_with_timeout("ext:mcp:call", request, Duration::from_secs(600))
                            .await
                        {
                            Ok(v) => {
                                text_result(v["text"].as_str().unwrap_or(""), v["isError"] == true)
                            }
                            Err(e) => {
                                let _ = h
                                    .call(
                                        "ext:mcp:cancel",
                                        json!([{"extensionId":owner,"callId":call_id}]),
                                    )
                                    .await;
                                text_result(&e.to_string(), true)
                            }
                        }
                    }
                    None if binding.is_null() => text_result(
                        "The extension that provided this tool was removed, so the chat is closed.",
                        true,
                    ),
                    None if exposed.split_once('_').is_some_and(|(set, _)| {
                        !binding["toolsets"]
                            .as_array()
                            .is_some_and(|a| a.iter().any(|v| v == set))
                    }) =>
                    {
                        text_result(
                            &format!(
                                "This chat is no longer bound to the toolset \"{}\".",
                                exposed.split('_').next().unwrap()
                            ),
                            true,
                        )
                    }
                    None => {
                        return Json(err(
                            id,
                            -32602,
                            &format!(
                                "Unknown tool: {}",
                                exposed.chars().take(60).collect::<String>()
                            ),
                        ))
                        .into_response()
                    }
                }
            }
        }
        _ => return Json(err(id, -32601, "Method not found")).into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}
