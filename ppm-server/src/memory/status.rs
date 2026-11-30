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
fn merged(a: &Value, b: &Value) -> Value {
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
    let state = s.clone();
    api::db(s,move|db|{
        let key=q.get("project").filter(|v|!v.is_empty()).map(|p|api::project_path(db,p).map(|path|project_key(&path))).transpose()?;
        let root=state.home.join("memory");
        let providers=providers(&root,key.as_deref())?;
        let settings=public(&prepare::config(db)?);
        let mut embedding=settings["embedding"].clone();
        let install=install::status(&state);
        let (model,reason)=match embedding["source"].as_str(){
            Some("api")=>(Some(format!("api:{}#{}",embedding["api_url"].as_str().unwrap_or(""),embedding["api_model"].as_str().unwrap_or(""))),None),
            Some("local")=>(Some("local:Xenova/multilingual-e5-small@q8".into()),match install["state"].as_str(){
                Some("ready")=>None,Some("installing")=>Some("The local model is installing".into()),
                Some("failed")=>Some(format!("The local model failed to install: {}",install["reason"].as_str().unwrap_or(""))),
                _=>Some("The local model is not installed".into())
            }),
            _=>(None,Some("No embedding source is set; search uses full text only".into())),
        };
        let mut counts=json!({"project":0,"global":0,"archived":0});
        let (mut total,mut vectors)=(0i64,0i64);
        super::index::reconcile(&root).map_err(unavailable)?;
        let index=root.join("index.db");
        if index.try_exists().map_err(unavailable)? {
            let index=Connection::open_with_flags(index,OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(unavailable)?;
            let mut query=index.prepare("SELECT project_key, archived, count(*) FROM memories WHERE project_key='global' OR project_key=? GROUP BY project_key,archived").map_err(unavailable)?;
            let rows=query.query_map([&key],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?,r.get::<_,i64>(2)?))).map_err(unavailable)?;
            for row in rows{let (scope,archived,n)=row.map_err(unavailable)?;let field=if archived{"archived"}else if scope=="global"{"global"}else{"project"};counts[field]=json!(counts[field].as_i64().unwrap_or(0)+n);}
            (total,vectors)=index.query_row("SELECT count(*), count(v.id) FROM memories m LEFT JOIN vectors v ON v.project_key=m.project_key AND v.id=m.id AND v.revision=m.revision AND v.model=?1 WHERE m.archived=0 AND (?2 IS NULL OR m.project_key IN ('global',?2))",params![model,key],|r|Ok((r.get(0)?,r.get(1)?))).map_err(unavailable)?;
        }
        for (k,v) in json!({"model":model,"ready":reason.is_none(),"reason":reason,"vectors":vectors,"total":total,"running":false,"install":install}).as_object().unwrap(){embedding[k]=v.clone();}
        Ok(api::ok(json!({"enabled":settings["enabled"],"root":root,"counts":counts,"providers":providers,"embedding":embedding})))
    }).await
}
