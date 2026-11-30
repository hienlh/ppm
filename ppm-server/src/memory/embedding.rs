use super::merge_embedding;
use crate::{api, chat::prepare, Server};
use axum::{body::Bytes, extract::State};
use serde_json::{json, Value};
use std::{process::Stdio, time::Instant};
use tokio::{io::AsyncWriteExt, process::Command};

pub(super) async fn test(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let fields = if raw.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice::<Value>(&raw)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| api::bad("Expected a JSON object"))?
    };
    let stored = api::db(s, |db| {
        Ok(prepare::config(db)?["memory"]["embedding"].clone())
    })
    .await?;
    let config = merge_embedding(&stored, &fields)?;
    match config["source"].as_str() {
        Some("off") => Err(api::bad("Choose Local model or API to test")),
        Some("local") => Ok(api::ok(
            json!({"ok":false,"error":"The local model is not installed"}),
        )),
        _ => {
            let start = Instant::now();
            let result = match dimensions(&config).await {
                Ok(dims) => json!({"ok":true,"dims":dims,"ms":start.elapsed().as_millis()}),
                Err(mut err) => {
                    let mut keys: Vec<_> = [&config, &stored]
                        .into_iter()
                        .filter_map(|v| v["api_key"].as_str())
                        .filter(|s| !s.is_empty())
                        .collect();
                    keys.sort_by_key(|s| std::cmp::Reverse(s.len()));
                    for key in keys {
                        err = err.replace(key, "[REDACTED]");
                    }
                    json!({"ok":false,"error":err})
                }
            };
            Ok(api::ok(result))
        }
    }
}

async fn dimensions(config: &Value) -> Result<usize, String> {
    let endpoint = format!(
        "{}/embeddings",
        config["api_url"].as_str().unwrap().trim_end_matches('/')
    );
    let model = config["api_model"].as_str().unwrap();
    let sentence = "PPM keeps memories that every provider can read.";
    static E5: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new("(?i)(^|[^a-z0-9])e5([^a-z0-9]|$)").unwrap());
    let input = if E5.is_match(model) {
        format!("query: {sentence}")
    } else {
        sentence.to_owned()
    };
    let data = json!({"model":model,"input":[input]}).to_string();
    // Supply authorization on a private pipe. The process list contains only the public model request.
    let mut child = Command::new("curl")
        .args([
            "-q",
            "--silent",
            "--proto",
            "=http,https",
            "--max-time",
            "15",
            "--max-filesize",
            "4194304",
            "--header",
            "@-",
            "--data-binary",
            &data,
            "--write-out",
            "\n%{http_code}",
            "--url",
            &endpoint,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| format!("Embedding API {endpoint} unreachable"))?;
    let mut headers = "Content-Type: application/json\n".to_owned();
    if let Some(key) = config["api_key"].as_str().filter(|v| !v.is_empty()) {
        if axum::http::HeaderValue::from_str(key).is_err() {
            return Err("Invalid authorization header".into());
        }
        headers.push_str(&format!("Authorization: Bearer {key}\n"));
    }
    child
        .stdin
        .take()
        .unwrap()
        .write_all(headers.as_bytes())
        .await
        .map_err(|_| "Embedding request failed")?;
    let out = child
        .wait_with_output()
        .await
        .map_err(|_| "Embedding request failed")?;
    if out.status.code() == Some(28) {
        return Err(format!("Embedding API {endpoint} timed out after 15000 ms"));
    }
    if !out.status.success() {
        return Err(format!("Embedding API {endpoint} unreachable"));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let (body, status) = raw.rsplit_once('\n').ok_or("Invalid embedding response")?;
    let value: Value = serde_json::from_str(body).unwrap_or_default();
    if !status.starts_with('2') {
        let fallback: String = body.trim().chars().take(500).collect();
        let message = [
            &value["error"]["message"],
            &value["error"],
            &value["message"],
            &value["detail"],
        ]
        .into_iter()
        .find_map(Value::as_str)
        .unwrap_or(&fallback);
        return Err(format!("Embedding API HTTP {status}: {message}"));
    }
    let data = value["data"]
        .as_array()
        .ok_or_else(|| format!("Embedding API {endpoint} answered without a data array"))?;
    if data.len() != 1 {
        return Err(format!(
            "Embedding API {endpoint} returned {} vectors for 1 texts",
            data.len()
        ));
    }
    data[0]["embedding"]
        .as_array()
        .map(Vec::len)
        .ok_or_else(|| format!("Embedding API {endpoint} returned an item without an embedding"))
}
