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
/// The first line of a tool answer's text, cut to 200 characters, for a log line.
pub(crate) fn outcome_line(result: &Value) -> String {
    let text = result["content"][0]["text"].as_str().unwrap_or("");
    let line = text.lines().next().unwrap_or("");
    if line.chars().count() > 200 { format!("{}…", line.chars().take(199).collect::<String>()) } else { line.to_owned() }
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn req_with(method: Method, headers: &[(&str, &str)], body: impl Into<Body>) -> Request {
        let mut builder = Request::builder().method(method).uri("/api/specs-mcp");
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        builder.body(body.into()).unwrap()
    }

    #[test]
    fn bearer_matches_ts_regex_and_origin_rules() {
        assert_eq!(bearer(&req_with(Method::POST, &[("authorization", "Bearer tok123")], "")).unwrap(), Some("tok123"));
        assert_eq!(bearer(&req_with(Method::POST, &[("authorization", "bearer tok123")], "")).unwrap(), Some("tok123"));
        assert_eq!(bearer(&req_with(Method::POST, &[("authorization", "Bearer   tok123")], "")).unwrap(), Some("tok123"));
        assert_eq!(bearer(&req_with(Method::POST, &[("authorization", "Bearer\ttok123")], "")).unwrap(), Some("tok123"));
        assert_eq!(bearer(&req_with(Method::POST, &[("authorization", "Bearer")], "")).unwrap(), None);
        assert_eq!(bearer(&req_with(Method::POST, &[("authorization", "Bearer   ")], "")).unwrap(), None);
        assert_eq!(bearer(&req_with(Method::POST, &[("authorization", "Bearer a b")], "")).unwrap(), None);
        assert_eq!(bearer(&req_with(Method::POST, &[("authorization", "Bearer  two  words")], "")).unwrap(), None);
        assert_eq!(bearer(&req_with(Method::POST, &[("authorization", "Basic abc")], "")).unwrap(), None);
        assert_eq!(bearer(&req_with(Method::POST, &[], "")).unwrap(), None);
        assert_eq!(
            bearer(&req_with(Method::POST, &[("origin", ""), ("authorization", "Bearer tok123")], "")).unwrap(),
            Some("tok123")
        );
        let browser = bearer(&req_with(Method::POST, &[("origin", "http://localhost:5173"), ("authorization", "Bearer tok123")], "")).unwrap_err();
        assert_eq!(browser.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn message_handles_methods_notifications_and_errors() {
        let del = message(req_with(Method::DELETE, &[], "")).await.unwrap_err();
        assert_eq!(del.status(), StatusCode::NO_CONTENT);
        for m in [Method::GET, Method::HEAD, Method::PUT, Method::PATCH] {
            let res = message(req_with(m.clone(), &[], "")).await.unwrap_err();
            assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED, "{m}");
            assert_eq!(res.headers().get("allow").unwrap(), "POST, DELETE");
        }
        let notif = message(req_with(Method::POST, &[], r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)).await.unwrap_err();
        assert_eq!(notif.status(), StatusCode::ACCEPTED);
        let bad_json = message(req_with(Method::POST, &[], "{")).await.unwrap_err();
        assert_eq!(bad_json.status(), StatusCode::BAD_REQUEST);
        let bad_rpc = message(req_with(Method::POST, &[], r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#)).await.unwrap_err();
        assert_eq!(bad_rpc.status(), StatusCode::BAD_REQUEST);
        let huge = message(req_with(Method::POST, &[], "x".repeat(65537))).await.unwrap_err();
        assert_eq!(huge.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let ok = message(req_with(Method::POST, &[], r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)).await.unwrap();
        assert_eq!(ok["method"], "ping");
    }
}
