mod embedding;
pub(crate) mod embed_queue;
pub(crate) mod embedder;
pub(crate) mod host;
pub(crate) mod status;
mod bounded;
pub(crate) mod fold_dirs;
pub(crate) mod index;
pub(crate) mod store;
pub(crate) mod search;
pub(crate) mod sync;
pub(crate) mod redact;
pub(crate) mod provenance;
pub mod install;
pub(crate) mod job;
use crate::{api, chat::prepare, Server};
use axum::{body::Bytes, extract::State, routing::put, Router};
use serde_json::{json, Value};

/// Whether PPM memory is enabled for `ai` (`memoryEnabled` in `memory-settings.ts`).
pub(crate) fn enabled(ai: &Value) -> bool {
    if ai["share_provider_context"] == false {
        return false;
    }
    if let Some(flag) = ai["memory"]["enabled"].as_bool() {
        return flag;
    }
    ["memory_search", "memory_read", "memory_write", "memory_forget"]
        .iter()
        .any(|tool| crate::assistant::settings_entries::ppm_tool_on(ai, tool))
}

/// Text with anything shaped like a credential replaced (`redactSecrets`), for the other stores PPM writes chat text into.
pub(crate) fn redact_secrets(text: &str) -> String {
    redact::clean(text).0
}

pub fn routes() -> Router<Server> {
    Router::new().route("/api/memory/sync",axum::routing::post(sync::run)).route("/api/memory/status",axum::routing::get(status::read)).route("/api/memory/settings", put(update))
        .route("/api/memory/embedding/install", axum::routing::post(install::start).delete(install::remove))
        .route("/api/memory/embedding/test", axum::routing::post(embedding::test))
        .merge(job::routes())
}
fn public(ai: &Value) -> Value {
    let memory = &ai["memory"];
    let emb = &memory["embedding"];
    let enabled = ai["share_provider_context"] != false
        && memory["enabled"].as_bool().unwrap_or_else(|| {
            [
                "memory_search",
                "memory_read",
                "memory_write",
                "memory_forget",
            ]
            .iter()
            .any(|tool| ai["ppm_tools"][*tool] == true)
        });
    let mut view = json!({"source":emb["source"].as_str().unwrap_or("off"),"has_api_key":emb["api_key"].as_str().is_some_and(|s|!s.is_empty())});
    for key in ["api_url", "api_model"] {
        if let Some(value) = emb.get(key) {
            view[key] = value.clone();
        }
    }
    json!({"enabled":enabled,"embedding":view})
}
/// Whether `patch` moves the API to another URL without giving a key of its own. The saved key
/// belongs to the saved URL: it is never sent anywhere else (ppm/88, hienlh's review of PR #102).
fn moves_url_without_key(current: &Value, patch: &Value) -> bool {
    let new_url = patch.get("api_url").and_then(Value::as_str).map(str::trim);
    let new_key = patch.get("api_key").and_then(Value::as_str).map(str::trim).unwrap_or("");
    new_url.is_some_and(|url| url != current["api_url"].as_str().unwrap_or("")) && new_key.is_empty()
}

fn merge_embedding(current: &Value, patch: &Value) -> Result<Value, api::Failure> {
    if !patch.is_object() {
        return Err(api::bad("embedding must be an object"));
    }
    let mut next = current.clone();
    if moves_url_without_key(current, patch) {
        if let Some(obj) = next.as_object_mut() {
            obj.remove("api_key");
        }
    }
    if next["source"].is_null() {
        next["source"] = json!("off");
    }
    if let Some(source) = patch.get("source") {
        if !matches!(source.as_str(), Some("off" | "api" | "local")) {
            return Err(api::bad("source must be \"off\", \"local\" or \"api\""));
        }
        next["source"] = source.clone();
    }
    for key in ["api_url", "api_model", "api_key"] {
        if let Some(v) = patch.get(key) {
            let value = v
                .as_str()
                .ok_or_else(|| api::bad(format!("{key} must be a string")))?
                .trim();
            if key != "api_key" || !value.is_empty() {
                next[key] = json!(value);
            }
        }
    }
    let url = next["api_url"].as_str().unwrap_or("");
    if !url.is_empty()
        && !url.parse::<axum::http::Uri>().is_ok_and(|u| {
            matches!(u.scheme_str(), Some("http" | "https"))
                && u.host().is_some_and(|h| !h.is_empty())
        })
    {
        return Err(api::bad("api_url must be an http(s) URL"));
    }
    if next["source"] == "api"
        && (url.is_empty() || next["api_model"].as_str().unwrap_or("").is_empty())
    {
        return Err(api::bad("An API source needs a URL and a model"));
    }
    Ok(next)
}
async fn update(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let body = serde_json::from_slice::<Value>(&raw)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| api::bad("Expected a JSON object"))?;
    let should_kick_trigger =
        body.get("embedding").is_some() || body.get("enabled") == Some(&json!(true));
    let events = s.events.clone();
    let (settings, ai) = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut ai = prepare::config(&tx)?;
        if ai["memory"].is_null() {
            ai["memory"] = json!({});
        }
        if let Some(enabled) = body.get("enabled") {
            if !enabled.is_boolean() {
                return Err(api::bad("enabled must be a boolean"));
            }
            ai["memory"]["enabled"] = enabled.clone();
        }
        if let Some(fields) = body.get("embedding") {
            ai["memory"]["embedding"] = merge_embedding(&ai["memory"]["embedding"], fields)?;
        }
        tx.execute(
            "INSERT INTO settings(key,value) VALUES('ai',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [ai.to_string()],
        )?;
        tx.commit()?;
        let settings = public(&ai);
        Ok((settings, ai))
    })
    .await?;
    let _ = s.memory_host.configure(&ai).await;
    if settings["enabled"] == true && should_kick_trigger {
        let s_kick = s.clone();
        tokio::spawn(async move {
            let _ = s_kick.memory_host.kick(&s_kick, None).await;
        });
    }
    let _ = events.send(json!({"type":"memory:changed","settings":settings}).to_string());
    Ok(api::ok(settings))
}

#[cfg(test)]
mod key_url_tests {
    use super::*;

    const SAVED: &str = r#"{"memory":{"embedding":{"source":"api","api_url":"https://saved.example/v1","api_model":"m","api_key":"SAVED-KEY"}}}"#;

    fn server_with_saved_key() -> (tempfile::TempDir, Server) {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute("INSERT INTO settings(key,value) VALUES('ai',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [SAVED])
            .unwrap();
        (dir, server)
    }

    fn saved_embedding(server: &Server) -> Value {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        let raw: String = db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).unwrap();
        serde_json::from_str::<Value>(&raw).unwrap()["memory"]["embedding"].clone()
    }

    /// ppm/88 (hienlh's review of PR #102): the saved key is never sent to a URL the request names.
    #[tokio::test]
    async fn testing_another_url_asks_for_its_key_instead_of_sending_the_saved_one() {
        let (_dir, server) = server_with_saved_key();
        for body in [
            r#"{"api_url":"http://127.0.0.1:9/steal"}"#,
            r#"{"source":"api","api_url":"http://127.0.0.1:9/steal","api_model":"m","api_key":"  "}"#,
        ] {
            let err = embedding::test(State(server.clone()), Bytes::from(body)).await.unwrap_err();
            assert_eq!(err.0, axum::http::StatusCode::BAD_REQUEST, "{body}");
            assert!(err.1.contains("Enter the API key"), "{}", err.1);
        }
        assert_eq!(saved_embedding(&server)["api_key"], "SAVED-KEY");
    }

    #[tokio::test]
    async fn saving_another_url_without_a_key_drops_the_saved_key() {
        let (_dir, server) = server_with_saved_key();
        // Same URL, another model: the key stays.
        let _ = update(State(server.clone()), Bytes::from(r#"{"embedding":{"api_url":"https://saved.example/v1","api_model":"m2"}}"#))
            .await
            .unwrap();
        assert_eq!(saved_embedding(&server)["api_key"], "SAVED-KEY");
        // Another URL with no key: the saved key is gone, and the answer says so.
        let answer = update(State(server.clone()), Bytes::from(r#"{"embedding":{"api_url":"http://127.0.0.1:9/other"}}"#))
            .await
            .unwrap();
        assert_eq!(answer.0["data"]["embedding"]["has_api_key"], false);
        let saved = saved_embedding(&server);
        assert!(saved.get("api_key").is_none(), "{saved}");
        assert_eq!(saved["api_url"], "http://127.0.0.1:9/other");
        // Another URL with its own key: that key is saved.
        let _ = update(State(server.clone()), Bytes::from(r#"{"embedding":{"api_url":"https://new.example/v1","api_key":"NEW-KEY"}}"#))
            .await
            .unwrap();
        assert_eq!(saved_embedding(&server)["api_key"], "NEW-KEY");
    }
}
