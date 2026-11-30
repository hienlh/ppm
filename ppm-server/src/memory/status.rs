use super::{install, public};
use crate::{api, chat::prepare, Server};
use axum::{
    extract::{Query, State},
    http::StatusCode,
};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs, path::Path};

pub(super) fn project_key(path: &str) -> String {
    format!("{:x}", Sha256::digest(path.as_bytes()))[..16].to_owned()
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
fn providers(root: &Path, key: Option<&str>) -> Result<Value, api::Failure> {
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
    // The worker receives only the public settings and the requested scope.
    let install = install::status(&s);
    let (key, settings) = api::db(s.clone(), move |db| {
        let key = q
            .get("project")
            .filter(|v| !v.is_empty())
            .map(|p| api::project_path(db, p).map(|path| project_key(&path)))
            .transpose()?;
        Ok((key, public(&prepare::config(db)?)))
    })
    .await?;
    let request = json!({"key":key,"settings":settings,"install":install});
    dispatch(&s, request).await
}
pub(super) async fn dispatch(s: &Server, request: Value) -> api::Reply {
    use std::process::Stdio;
    static WORKER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _worker = WORKER.lock().await;
    let mut worker = tokio::process::Command::new(std::env::current_exe().map_err(unavailable)?);
    worker
        .arg("__memory_status__")
        .env("PPM_RS_HOME", &*s.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut child = worker.spawn()?;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(request.to_string().as_bytes())
            .await?;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .unwrap()
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err(std::io::Error::other("memory status exceeds 4 MiB"));
        }
        if !child.wait().await?.success() {
            return Err(std::io::Error::other("memory worker exited"));
        }
        Ok(bytes)
    })
    .await
    .map_err(unavailable)?
    .map_err(unavailable)?;
    let response: Value = serde_json::from_slice(&output).map_err(unavailable)?;
    if let Some(reason) = response["error"].as_str() {
        return Err(unavailable(reason));
    }
    Ok(api::ok(response))
}

pub(crate) fn worker() -> crate::storage::Result<()> {
    let request: Value =
        serde_json::from_reader(std::io::Read::take(std::io::stdin(), 1024 * 1024))?;
    let root = crate::storage::data_home()?.join("memory");
    let key = request["key"].as_str();
    let settings = &request["settings"];
    let install = &request["install"];
    let result = (|| -> Result<Value, api::Failure> {
        if let Some(projects) = request["projects"].as_array() {
            return super::sync::all(&root, projects).map_err(unavailable);
        }
        let providers = providers(&root, key)?;
        let mut embedding = settings["embedding"].clone();

        let (model, reason) = match embedding["source"].as_str() {
            Some("api") => (
                Some(format!(
                    "api:{}#{}",
                    embedding["api_url"].as_str().unwrap_or(""),
                    embedding["api_model"].as_str().unwrap_or("")
                )),
                None,
            ),
            Some("local") => (
                Some("local:Xenova/multilingual-e5-small@q8".into()),
                match install["state"].as_str() {
                    Some("ready") => None,
                    Some("installing") => Some("The local model is installing".into()),
                    Some("failed") => Some(format!(
                        "The local model failed to install: {}",
                        install["reason"].as_str().unwrap_or("")
                    )),
                    _ => Some("The local model is not installed".into()),
                },
            ),
            _ => (
                None,
                Some("No embedding source is set; search uses full text only".into()),
            ),
        };
        let mut counts = json!({"project":0,"global":0,"archived":0});
        let (mut total, mut vectors) = (0i64, 0i64);
        super::index::reconcile(&root).map_err(unavailable)?;
        let index = root.join("index.db");
        if index.try_exists().map_err(unavailable)? {
            let index = Connection::open_with_flags(index, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(unavailable)?;
            let mut query=index.prepare("SELECT project_key, archived, count(*) FROM memories WHERE project_key='global' OR project_key=? GROUP BY project_key,archived").map_err(unavailable)?;
            let rows = query
                .query_map([&key], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, bool>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })
                .map_err(unavailable)?;
            for row in rows {
                let (scope, archived, n) = row.map_err(unavailable)?;
                let field = if archived {
                    "archived"
                } else if scope == "global" {
                    "global"
                } else {
                    "project"
                };
                counts[field] = json!(counts[field].as_i64().unwrap_or(0) + n);
            }
            (total,vectors)=index.query_row("SELECT count(*), count(v.id) FROM memories m LEFT JOIN vectors v ON v.project_key=m.project_key AND v.id=m.id AND v.revision=m.revision AND v.model=?1 WHERE m.archived=0 AND (?2 IS NULL OR m.project_key IN ('global',?2))",params![model,key],|r|Ok((r.get(0)?,r.get(1)?))).map_err(unavailable)?;
        }
        for (k,v) in json!({"model":model,"ready":reason.is_none(),"reason":reason,"vectors":vectors,"total":total,"running":false,"install":install}).as_object().unwrap(){embedding[k]=v.clone();}
        Ok(
            json!({"enabled":settings["enabled"],"root":root,"counts":counts,"providers":providers,"embedding":embedding}),
        )
    })();
    serde_json::to_writer(
        std::io::stdout(),
        &result.unwrap_or_else(
            |e| json!({"error":e.1.trim_start_matches("PPM memory is unavailable right now: ")}),
        ),
    )?;
    Ok(())
}
