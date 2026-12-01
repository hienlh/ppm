//! Project chat tags: create, edit, delete, reset, and the project's default tag.
use super::{announce_list, json_body, not_found, parse_int_prefix, sql_value};
use crate::api::{bad, db, ok, project_path, Failure, Reply};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    routing::{patch, post},
    Json, Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/tags", post(create))
        .route("/api/project/{name}/tags/default-tag", patch(default_tag))
        .route("/api/project/{name}/tags/reset", post(reset))
        .route("/api/project/{name}/tags/{id}", patch(edit).delete(remove))
}

const DEFAULTS: [(&str, &str); 4] = [("Todo", "#22c55e"), ("In Progress", "#3b82f6"), ("Review", "#f59e0b"), ("Done", "#8b5cf6")];

/// The reference's wording for a violated column rule, which its callers surface verbatim.
fn sql_message(e: rusqlite::Error) -> Failure {
    let text = e.to_string();
    let text = text.replace("project_tags.project,", "project_tags.project_path,").replace("project_tags.position", "project_tags.sort_order");
    Failure(StatusCode::INTERNAL_SERVER_ERROR, text)
}

pub(crate) fn tag_json(c: &Connection, id: &Value) -> Result<Option<(Value, String)>, Failure> {
    Ok(c.query_row(
        "SELECT t.id,p.path,t.name,t.color,t.position,t.project FROM project_tags t JOIN projects p ON p.name=t.project WHERE t.id=?1",
        [sql_value(id)?],
        |r| {
            Ok((
                json!({"id":r.get::<_,i64>(0)?,"projectPath":r.get::<_,String>(1)?,"name":r.get::<_,rusqlite::types::Value>(2).map(value_json)?,"color":r.get::<_,rusqlite::types::Value>(3).map(value_json)?,"sortOrder":r.get::<_,rusqlite::types::Value>(4).map(value_json)?}),
                r.get::<_, String>(5)?,
            ))
        },
    )
    .optional()?)
}

pub(crate) fn value_json(v: rusqlite::types::Value) -> Value {
    use rusqlite::types::Value as V;
    match v {
        V::Null => Value::Null,
        V::Integer(i) => json!(i),
        V::Real(f) => json!(f),
        V::Text(t) => json!(t),
        V::Blob(_) => Value::Null,
    }
}

async fn create(State(s): State<Server>, Path(name): Path<String>, body: Bytes) -> Result<(StatusCode, Json<Value>), Failure> {
    let events = s.clone();
    let project = name.clone();
    let reply = db(s, move |c| {
        let path = project_path(c, &name)?;
        let body = json_body(&body)?;
        let text = |key: &str, what: &str| -> Result<String, Failure> {
            match &body[key] {
                Value::Null => Err(bad(format!("{what} is required"))),
                Value::String(t) if t.trim().is_empty() => Err(bad(format!("{what} is required"))),
                Value::String(t) => Ok(t.trim().to_owned()),
                Value::Bool(false) => Err(bad(format!("{what} is required"))),
                Value::Number(n) if n.as_f64() == Some(0.0) => Err(bad(format!("{what} is required"))),
                _ => Err(bad(format!("{key}?.trim is not a function. (In '{key}?.trim()', '{key}?.trim' is undefined)"))),
            }
        };
        let tag = text("name", "name")?;
        let color = text("color", "color")?;
        let next: i64 = c.query_row("SELECT coalesce(max(position),-1)+1 FROM project_tags WHERE project=?1", [&name], |r| r.get(0))?;
        c.execute("INSERT INTO project_tags(project,name,color,position) VALUES(?1,?2,?3,?4)", params![name, tag, color, next])
            .map_err(|e| Failure(StatusCode::BAD_REQUEST, sql_message(e).1))?;
        Ok((StatusCode::CREATED, ok(json!({"id":c.last_insert_rowid(),"projectPath":path,"name":tag,"color":color,"sortOrder":next}))))
    })
    .await?;
    announce_list(&events, &project, None);
    Ok(reply)
}

async fn default_tag(State(s): State<Server>, Path(name): Path<String>, body: Bytes) -> Reply {
    let events = s.clone();
    let project = name.clone();
    let reply = db(s, move |c| {
        project_path(c, &name)?;
        // The reference answers a body it cannot parse as a server error here, not a client one.
        let body = json_body(&body).map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.1))?;
        let tag = body.get("tagId").cloned().unwrap_or(Value::Null);
        let asked = !body.as_object().is_some_and(|o| o.get("tagId").is_some_and(Value::is_null));
        if asked {
            let belongs = tag_json(c, &tag)?.is_some_and(|(_, owner)| owner == name);
            if !belongs {
                return Err(not_found("Tag not found"));
            }
        }
        c.execute("UPDATE projects SET default_tag_id=?1 WHERE name=?2", params![if asked { sql_value(&tag)? } else { rusqlite::types::Value::Null }, name])?;
        Ok(ok(json!({"defaultTagId":if asked {tag} else {Value::Null}})))
    })
    .await?;
    announce_list(&events, &project, None);
    Ok(reply)
}

async fn reset(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    let events = s.clone();
    let project = name.clone();
    let reply = db(s, move |c| {
        project_path(c, &name)?;
        for (i, (tag, color)) in DEFAULTS.iter().enumerate() {
            c.execute("INSERT OR IGNORE INTO project_tags(project,name,color,position) VALUES(?1,?2,?3,?4)", params![name, tag, color, i as i64])?;
        }
        Ok(ok(json!({"reset":true})))
    })
    .await?;
    announce_list(&events, &project, None);
    Ok(reply)
}

/// The tag a request names, which must belong to the project the route was reached through.
fn owned(c: &Connection, name: &str, id: &str) -> Result<i64, Failure> {
    let id = parse_int_prefix(id).map(|n| json!(n)).unwrap_or(Value::Null);
    match tag_json(c, &id)? {
        None => Err(not_found("Tag not found")),
        Some((_, owner)) if owner != name => Err(Failure(StatusCode::FORBIDDEN, "Tag does not belong to this project".into())),
        Some((tag, _)) => Ok(tag["id"].as_i64().unwrap_or_default()),
    }
}

async fn edit(State(s): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Reply {
    let events = s.clone();
    let project = name.clone();
    let reply = db(s, move |c| {
        project_path(c, &name)?;
        let tag = owned(c, &name, &id)?;
        let body = json_body(&body).map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.1))?;
        let mut sets = vec![];
        let mut values = vec![];
        for (key, column) in [("name", "name"), ("color", "color"), ("sortOrder", "position")] {
            if let Some(v) = body.get(key) {
                sets.push(format!("{column}=?"));
                values.push(sql_value(v)?);
            }
        }
        if !sets.is_empty() {
            values.push(rusqlite::types::Value::Integer(tag));
            c.execute(&format!("UPDATE project_tags SET {} WHERE id=?", sets.join(",")), rusqlite::params_from_iter(values)).map_err(sql_message)?;
        }
        Ok(ok(json!({"updated":true})))
    })
    .await?;
    announce_list(&events, &project, None);
    Ok(reply)
}

async fn remove(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Reply {
    let events = s.clone();
    let project = name.clone();
    let reply = db(s, move |c| {
        project_path(c, &name)?;
        let tag = owned(c, &name, &id)?;
        c.execute("DELETE FROM project_tags WHERE id=?1", [tag])?;
        Ok(ok(json!({"deleted":true})))
    })
    .await?;
    announce_list(&events, &project, None);
    Ok(reply)
}
