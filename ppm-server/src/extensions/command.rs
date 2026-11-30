use super::{catalog, ready};
use crate::{api, Server};
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
fn error(status: StatusCode, code: &str, message: impl AsRef<str>) -> Response {
    (
        status,
        Json(json!({"ok":false,"code":code,"error":message.as_ref()})),
    )
        .into_response()
}
pub async fn execute(State(s): State<Server>, req: Request) -> Response {
    if req.headers().get("origin").is_some_and(|v| !v.is_empty()) {
        return error(
            StatusCode::FORBIDDEN,
            "ORIGIN_REFUSED",
            "Extension commands cannot be run from a browser page",
        );
    }
    let bad = |message| error(StatusCode::BAD_REQUEST, "BAD_REQUEST", message);
    let Ok(bytes) = to_bytes(req.into_body(), 256 * 1024).await else {
        return bad("Request body is too large");
    };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        return bad("Request body is not valid JSON");
    };
    if !v.is_object() {
        return bad("Request body must be a JSON object");
    }
    let Some(cmd) = v["command"]
        .as_str()
        .filter(|c| (1..=200).contains(&c.encode_utf16().count()))
    else {
        return bad("\"command\" must be a string of 1 to 200 characters");
    };
    if v.get("args").is_some_and(|a| !a.is_array()) {
        return bad("\"args\" must be an array");
    }
    let timeout = v["timeoutMs"].as_i64().unwrap_or(60000).clamp(1000, 600000) as u64;
    let started = Instant::now();
    let rows = match catalog::entries(&s).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let Some(owner) = rows.iter().find(|e| {
        e.manifest["contributes"]["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["command"] == cmd)
    }) else {
        return error(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            format!("No installed extension declares the command {cmd}"),
        );
    };
    let id = owner.manifest["id"].as_str().unwrap();
    if !owner.enabled {
        return error(
            StatusCode::FORBIDDEN,
            "NOT_ACTIVE",
            format!("Extension {id} declares {cmd} but is disabled"),
        );
    }
    let Ok(h) = ready(&s).await else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "HOST_NOT_READY",
            "The extension host is not ready yet",
        );
    };
    let mut args = vec![json!(cmd)];
    args.extend(v["args"].as_array().into_iter().flatten().cloned());
    match h.call_with_timeout("ext:command:execute",json!(args),Duration::from_millis(timeout)).await{
        Ok(reply) if reply["ok"]==true=>api::ok(json!({"command":cmd,"extensionId":id,"result":reply["result"],"durationMs":started.elapsed().as_millis() as u64})).into_response(),
        Ok(reply) if reply["code"]=="NOT_FOUND"=>error(StatusCode::NOT_FOUND,"NOT_FOUND",format!("{cmd} is declared by {id} but no handler is registered")),
        Ok(reply)=>error(StatusCode::INTERNAL_SERVER_ERROR,"COMMAND_FAILED",reply["error"].as_str().unwrap_or("The extension host gave no answer")),
        Err(e) if e.kind()==std::io::ErrorKind::TimedOut=>error(StatusCode::GATEWAY_TIMEOUT,"TIMEOUT",format!("{cmd} did not answer within {timeout} ms (it may still be running)")),
        Err(e)=>error(StatusCode::INTERNAL_SERVER_ERROR,"COMMAND_FAILED",e.to_string()),
    }
}
