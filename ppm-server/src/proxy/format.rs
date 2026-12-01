//! OpenAI and Anthropic wire-format translation and error/response builders for `/proxy`.
use axum::{
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};

pub fn json_response(status: StatusCode, body: Value) -> Response {
    let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(axum::body::Body::from(bytes));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    resp
}

pub fn sse_response(body: axum::body::Body) -> Response {
    let mut resp = Response::new(body);
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    resp
}

pub fn openai_error(status: StatusCode, message: impl Into<String>) -> Response {
    json_response(
        status,
        json!({
            "error": {
                "message": message.into(),
                "type": "server_error",
                "code": status.as_u16().to_string(),
            }
        }),
    )
}

pub fn anthropic_error(status: StatusCode, message: impl Into<String>) -> Response {
    let err_type = match status {
        StatusCode::NOT_FOUND => "not_found_error",
        StatusCode::BAD_REQUEST => "invalid_request_error",
        StatusCode::UNAUTHORIZED => "authentication_error",
        _ => "api_error",
    };
    json_response(
        status,
        json!({
            "type": "error",
            "error": {
                "type": err_type,
                "message": message.into(),
            }
        }),
    )
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn completion_response(
    content: &str,
    model: &str,
    prompt_tokens: i64,
    completion_tokens: i64,
) -> Response {
    json_response(
        StatusCode::OK,
        json!({
            "id": format!("chatcmpl-{}", now_ms()),
            "object": "chat.completion",
            "created": now_secs(),
            "model": model,
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": content },
                "finish_reason": "stop",
            }],
            "usage": {
                "prompt_tokens": prompt_tokens,
                "completion_tokens": completion_tokens,
                "total_tokens": prompt_tokens + completion_tokens,
            },
        }),
    )
}

pub fn message_response(
    text: &str,
    model: &str,
    input_tokens: i64,
    output_tokens: i64,
) -> Response {
    let rand_part = &uuid::Uuid::new_v4().simple().to_string()[..8];
    json_response(
        StatusCode::OK,
        json!({
            "id": format!("msg_{}{}", now_ms(), rand_part),
            "type": "message",
            "role": "assistant",
            "model": model,
            "content": [{ "type": "text", "text": text }],
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {
                "input_tokens": input_tokens,
                "output_tokens": output_tokens,
            },
        }),
    )
}

pub fn openai_chunk_sse(
    id: &str,
    created: i64,
    model: &str,
    delta: Value,
    finish_reason: Option<&str>,
) -> String {
    let payload = json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": finish_reason,
        }],
    });
    format!("data: {payload}\n\n")
}

pub fn anthropic_sse(event: &str, data: Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

pub fn build_prompt_from_openai(body: &Value) -> (String, Option<String>) {
    let mut system_prompt: Option<String> = None;
    let mut parts: Vec<String> = Vec::new();
    for m in body["messages"].as_array().into_iter().flatten() {
        let text = match m.get("content") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(arr)) => arr
                .iter()
                .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
                .map(|b| b.get("text").and_then(|v| v.as_str()).unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n"),
            None | Some(Value::Null) => String::new(),
            Some(other) => other.to_string(),
        };
        if m.get("role").and_then(|v| v.as_str()) == Some("system") {
            system_prompt = Some(match system_prompt {
                Some(prev) => format!("{prev}\n{text}"),
                None => text,
            });
        } else {
            let role = if m.get("role").and_then(|v| v.as_str()) == Some("assistant") {
                "Assistant"
            } else {
                "Human"
            };
            parts.push(format!("{role}: {text}"));
        }
    }
    (parts.join("\n\n"), system_prompt)
}

pub fn extract_image_payloads(body: &Value) -> (Vec<String>, usize) {
    let mut data_urls = Vec::new();
    let mut remote_urls = 0usize;
    for m in body["messages"].as_array().into_iter().flatten() {
        for block in m["content"].as_array().into_iter().flatten() {
            if block.get("type").and_then(|v| v.as_str()) != Some("image_url") {
                continue;
            }
            let url = block
                .pointer("/image_url/url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if url.starts_with("data:") {
                data_urls.push(url.to_string());
            } else {
                remote_urls += 1;
            }
        }
    }
    (data_urls, remote_urls)
}

pub fn has_unsupported_openai_blocks(body: &Value) -> bool {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|m| {
            m["content"].as_array().into_iter().flatten().any(|b| {
                b.get("type")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| !t.is_empty() && t != "text" && t != "image_url")
            })
        })
}

fn anthropic_text_of(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
            .map(|b| b.get("text").and_then(|v| v.as_str()).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub fn build_prompt_from_anthropic(body: &Value) -> (String, Option<String>) {
    let parts: Vec<String> = body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            let role = if m.get("role").and_then(|v| v.as_str()) == Some("assistant") {
                "Assistant"
            } else {
                "Human"
            };
            format!("{role}: {}", anthropic_text_of(m.get("content")))
        })
        .collect();
    let sys = anthropic_text_of(body.get("system"));
    let system_prompt = if sys.is_empty() { None } else { Some(sys) };
    (parts.join("\n\n"), system_prompt)
}

pub fn has_unsupported_anthropic_blocks(body: &Value) -> bool {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|m| {
            m["content"].as_array().into_iter().flatten().any(|b| {
                b.get("type")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| !t.is_empty() && t != "text")
            })
        })
}

pub fn decode_image_payload(payload: &str) -> (Vec<u8>, &'static str) {
    let trimmed = payload.trim();
    let (mime, data) = if let Some(rest) = trimmed.strip_prefix("data:") {
        if let Some((meta, b64)) = rest.split_once(',') {
            let m = meta.split(';').next().unwrap_or("image/png");
            (m, b64)
        } else {
            ("image/png", trimmed)
        }
    } else {
        ("image/png", trimmed)
    };
    let ext = match mime {
        "image/jpeg" => ".jpg",
        "image/webp" => ".webp",
        _ => ".png",
    };
    // Match Node's permissive base64 decoding (ignores whitespace).
    let compact: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = STANDARD.decode(&compact).unwrap_or_default();
    (bytes, ext)
}

pub fn with_retry_after(mut resp: Response, seconds: u64) -> Response {
    if let Ok(v) = HeaderValue::from_str(&seconds.to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, v);
    }
    resp
}
