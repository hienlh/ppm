use super::install;
use crate::{api, chat::prepare, Server};
use axum::{
    extract::{Query, State},
    http::StatusCode,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs, path::Path};

/// A project's folder name, as TypeScript PPM names it: on Windows two spellings of one folder share it.
pub(crate) fn project_key(path: &str) -> String {
    key_for(path, cfg!(windows))
}

pub(super) fn key_for(path: &str, windows: bool) -> String {
    format!("{:x}", Sha256::digest(crate::project_key::fold(path, windows).as_bytes()))[..16].to_owned()
}

fn unavailable(e: impl std::fmt::Display) -> api::Failure {
    api::Failure(
        StatusCode::SERVICE_UNAVAILABLE,
        format!("PPM memory is unavailable right now: {e}"),
    )
}

pub(super) fn merged(a: &Value, b: &Value) -> Value {
    let entries = [a, b];
    let total = |k: &str| entries.iter().filter_map(|v| v[k].as_u64()).sum::<u64>();
    let skipped: Vec<_> = entries
        .iter()
        .filter_map(|v| v["skipped"].as_array())
        .flatten()
        .collect();
    let latest = entries.iter().filter_map(|v| v["syncedAt"].as_str()).max();
    let mut errors = Vec::new();
    for e in entries
        .iter()
        .filter_map(|v| v["error"].as_str())
        .filter(|v| !v.is_empty())
    {
        if !errors.contains(&e) {
            errors.push(e)
        }
    }
    json!({"count":total("count"),"redacted":total("redacted"),"syncedAt":latest,
        "error":if errors.is_empty(){None}else{Some(errors.join("; "))},"skipped":skipped})
}

pub(super) fn providers(root: &Path, key: Option<&str>) -> Result<Value, api::Failure> {
    let state: Value = match fs::File::open(root.join("sync-status.json")) {
        Ok(file) => serde_json::from_reader(std::io::Read::take(file, 50 * 1024 * 1024))
            .unwrap_or(Value::Null),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(e) => return Err(unavailable(e)),
    };
    let mut result = json!({});
    for provider in ["claude", "codex", "antigravity"] {
        result[provider] = match key {
            None => merged(&state["providers"][provider], &Value::Null),
            Some(k) => merged(
                if provider != "antigravity" {
                    &state["projects"][k]["providers"][provider]
                } else {
                    &Value::Null
                },
                if provider != "claude" {
                    &state["global"]["providers"][provider]
                } else {
                    &Value::Null
                },
            ),
        };
    }
    Ok(result)
}

pub(super) async fn read(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    let install = install::status(&s);
    let (key, ai) = api::db(s.clone(), move |db| {
        let key = q
            .get("project")
            .filter(|v| !v.is_empty())
            .map(|p| api::project_path(db, p).map(|path| project_key(&path)))
            .transpose()?;
        Ok((key, prepare::config(db)?))
    })
    .await?;
    let response = s.memory_host.status(&s, &ai, key, install).await?;
    Ok(api::ok(response))
}
