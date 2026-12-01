use axum::{
    body::to_bytes,
    extract::Request,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};

pub(crate) fn err(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
pub(crate) fn text_result(text: &str, failed: bool) -> Value {
    let mut v = json!({"content":[{"type":"text","text":text}]});
    if failed {
        v["isError"] = json!(true);
    }
    v
}
pub(crate) fn bearer(req: &Request) -> Result<Option<&str>, Response> {
    if req.headers().get("origin").is_some_and(|v| !v.is_empty()) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error":"Browser requests are not accepted"})),
        )
            .into_response());
    }
    // Match pinned TS `mcp-http-endpoint.ts:95`: `/^Bearer\s+(\S+)$/i`.
    let token = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|value| {
            let (scheme, rest) = value.split_at_checked(6)?;
            if !scheme.eq_ignore_ascii_case("bearer") || !rest.starts_with(char::is_whitespace) {
                return None;
            }
            let token = rest.trim_start();
            (!token.is_empty() && !token.contains(char::is_whitespace)).then_some(token)
        });
    Ok(token)
}

pub(crate) async fn message(req: Request) -> Result<Value, Response> {
    if req.method() == Method::DELETE {
        return Err(StatusCode::NO_CONTENT.into_response());
    }
    if req.method() != Method::POST {
        return Err((StatusCode::METHOD_NOT_ALLOWED, [("allow", "POST, DELETE")]).into_response());
    }
    let Ok(bytes) = to_bytes(req.into_body(), 65536).await else {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(err(&Value::Null, -32600, "Request too large")),
        )
            .into_response());
    };
    let Ok(msg) = serde_json::from_slice::<Value>(&bytes) else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(err(&Value::Null, -32700, "Parse error")),
        )
            .into_response());
    };
    if msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(err(
                &Value::Null,
                -32600,
                "Expected one JSON-RPC 2.0 message",
            )),
        )
            .into_response());
    }
    if msg["id"].is_null() {
        return Err(StatusCode::ACCEPTED.into_response());
    }
    Ok(msg)
}
