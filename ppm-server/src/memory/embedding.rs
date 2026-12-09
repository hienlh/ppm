use super::{
    embedder::{redact_secrets, ApiEmbedder, EmbedKind},
    merge_embedding, moves_url_without_key,
};
use crate::{api, chat::prepare, Server};
use axum::{body::Bytes, extract::State};
use serde_json::{json, Value};
use std::time::Instant;

const TEST_SENTENCE: &str = "PPM keeps memories that every provider can read.";

pub(super) async fn test(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let fields = if raw.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice::<Value>(&raw)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| api::bad("Expected a JSON object"))?
    };
    let dir = s.home.join("memory-embed");
    let ai = api::db(s.clone(), |db| Ok(prepare::config(db)?)).await?;
    let stored = ai["memory"]["embedding"].clone();
    let has_stored_key = stored["api_key"].as_str().is_some_and(|k| !k.is_empty());
    if has_stored_key && moves_url_without_key(&stored, &fields) {
        return Err(api::bad(
            "Enter the API key to test another URL: the saved key is only sent to the saved URL",
        ));
    }
    let config = merge_embedding(&stored, &fields)?;
    match config["source"].as_str() {
        Some("off") => Err(api::bad("Choose Local model or API to test")),
        Some("local") if !dir.join("installed.json").is_file() => Ok(api::ok(
            json!({"ok":false,"error":"The local model is not installed"}),
        )),
        _ => {
            let start = Instant::now();
            let probe = if config["source"] == "local" {
                s.memory_host.test_local(&s, &ai, TEST_SENTENCE).await
            } else {
                let url = config["api_url"].as_str().unwrap_or("");
                let model = config["api_model"].as_str().unwrap_or("");
                let key = config["api_key"].as_str();
                ApiEmbedder::new(url, model, key, None)
                    .embed(&[TEST_SENTENCE.to_owned()], EmbedKind::Query)
                    .await
                    .map(|vecs| vecs.first().map_or(0, Vec::len))
            };
            let result = match probe {
                Ok(dims) => json!({"ok":true,"dims":dims,"ms":start.elapsed().as_millis()}),
                Err(err) => {
                    let secrets: Vec<&str> = [&config, &stored]
                        .into_iter()
                        .filter_map(|v| v["api_key"].as_str())
                        .collect();
                    json!({"ok":false,"error":redact_secrets(err, &secrets)})
                }
            };
            Ok(api::ok(result))
        }
    }
}
