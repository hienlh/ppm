mod transcripts;
pub(crate) use transcripts::OutboundCache;
use crate::{
    api,
    files::project::{descriptor_path, Project},
    Server,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::get,
    Router,
};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/teams", get(list))
        .route("/api/teams/{name}/members/{member}/transcript",get(transcripts::read))
        .route("/api/teams/{name}/activity",get(transcripts::activity))
        .route("/api/teams/{name}", get(detail).delete(remove))
}
fn valid(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
fn root(s: &Server) -> Result<Option<Project>, api::Failure> {
    let home = std::env::var_os("HOME")
        .ok_or_else(|| api::Failure(StatusCode::INTERNAL_SERVER_ERROR, "HOME required".into()))?;
    let path = PathBuf::from(home).join(".claude/teams");
    match Project::open(path, &s.home, "teams", s.protected.clone()) {
        Ok(root) => Ok(Some(root.confined())),
        Err(e) if e.0 == StatusCode::NOT_FOUND => Ok(None),
        Err(e) => Err(e),
    }
}
fn entries(root: &Project, dir: &str) -> Result<Vec<fs::DirEntry>, api::Failure> {
    let fd = match root.directory(dir) {
        Ok(f) => f,
        Err(e) if e.0 == StatusCode::NOT_FOUND => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    fs::read_dir(descriptor_path(&fd))
        .and_then(|i| i.collect())
        .map_err(|e| api::Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}
fn json_file(root: &Project, path: &str) -> Result<Option<Value>, api::Failure> {
    match root.bytes(path) {
        Ok(b) => Ok(serde_json::from_slice(&b).ok()),
        Err(e) if e.0 == StatusCode::NOT_FOUND => Ok(None),
        Err(e) => Err(e),
    }
}
fn member(name: &str, team: &str) -> Value {
    json!({"name":name,"agentId":format!("{name}@{team}"),"agentType":"teammate","model":"unknown","status":"active"})
}
fn team(root: &Project, name: &str, detail: bool) -> Result<Option<Value>, api::Failure> {
    let config = json_file(root, &format!("{name}/config.json"))?.filter(Value::is_object);
    let implicit = config.is_none();
    let mut base = config.unwrap_or_else(|| json!({"name":name,"team_name":name,"implicit":true}));
    if base["name"].is_null() {
        base["name"] = json!(name);
    }
    if !detail && !implicit {
        base["implicit"] = json!(false);
        return Ok(Some(base));
    }
    let mut members = base
        .get("members")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut messages = vec![];
    let mut inbox_count = 0;
    for file in entries(root, &format!("{name}/inboxes"))? {
        let file = file.file_name();
        let Some(agent) = file.to_str().and_then(|s| s.strip_suffix(".json")) else {
            continue;
        };
        inbox_count += 1;
        if !members.iter().any(|m| m["name"] == agent) {
            members.push(member(agent, name));
        }
        if detail {
            if let Some(Value::Array(items)) =
                json_file(root, &format!("{name}/inboxes/{agent}.json"))?
            {
                for mut item in items.into_iter().filter(Value::is_object) {
                    item["to"] = json!(agent);
                    let parsed: Value = serde_json::from_str(item["text"].as_str().unwrap_or(""))
                        .unwrap_or_default();
                    item["parsedType"] = parsed
                        .get("type")
                        .filter(|v| !v.is_null())
                        .cloned()
                        .unwrap_or(json!("message"));
                    messages.push(item);
                }
            }
        }
    }
    if implicit && inbox_count == 0 {
        return Ok(None);
    }
    if detail {
        let timestamp = |m: &Value| {
            m["timestamp"]
                .as_str()
                .and_then(|s| s.parse::<jiff::Timestamp>().ok())
        };
        messages.sort_by_key(timestamp);
        for m in &mut members {
            let last = messages.iter().rev().find(|v| v["from"] == m["name"]);
            m["status"] = json!(match last.and_then(|v| v["parsedType"].as_str()) {
                Some("idle_notification") => "idle",
                Some("shutdown_approved") => "shutdown",
                _ => "active",
            });
        }
        base["memberCount"] = json!(members.len());
        base["messages"] = json!(messages);
    }
    base["members"] = json!(members);
    Ok(Some(base))
}
async fn list(State(s): State<Server>) -> api::Reply {
    let state = s.clone();
    api::db(s, move |_| {
        let mut teams = vec![];
        if let Some(root) = root(&state)? {
            for e in entries(&root, ".")? {
                if !e.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                if let Some(v) = team(&root, &e.file_name().to_string_lossy(), false)? {
                    teams.push(v);
                }
            }
        }
        Ok(api::ok(json!(teams)))
    })
    .await
}
async fn detail(State(s): State<Server>, Path(name): Path<String>) -> api::Reply {
    if !valid(&name) {
        return Err(api::bad("Invalid team name"));
    }
    let state = s.clone();
    api::db(s, move |_| {
        let team = root(&state)?
            .map(|root| team(&root, &name, true))
            .transpose()?
            .flatten();
        team.map(api::ok)
            .ok_or_else(|| api::Failure(StatusCode::NOT_FOUND, "Team not found".into()))
    })
    .await
}
async fn remove(State(s): State<Server>, Path(name): Path<String>) -> api::Reply {
    if !valid(&name) {
        return Err(api::bad("Invalid team name"));
    }
    let state = s.clone();
    api::db(s, move |_| {
        if let Some(root) = root(&state)? {
            match root.remove(&name) {
                Ok(()) => {}
                Err(e) if e.0 == StatusCode::NOT_FOUND => {}
                Err(e) => return Err(e),
            }
        }
        Ok(api::ok(json!({"deleted":name})))
    })
    .await
}
