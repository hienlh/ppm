//! The "Notes" block of a spec page and of a parent task: the user reads, announces, and turns notes on for the
//! project. A chat's own token is not admitted here (`chat_cli_token_routes`); chats use the two tools.

use super::Who;
use crate::{
    api::{self, Failure},
    Server,
};
use axum::{
    extract::{Path, Query, State},
    routing::{get, put},
    Json, Router,
};
use rusqlite::params;
use serde_json::{json, Value};

pub(crate) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/work-notes", get(list).post(announce))
        .route("/api/project/{name}/work-notes/switch", put(switch))
}

async fn list(State(s): State<Server>, Path(name): Path<String>, Query(q): Query<std::collections::HashMap<String, String>>) -> Result<Json<Value>, Failure> {
    let data = api::db(s, move |db| {
        api::project_path(db, &name)?;
        if !super::on_for(db, &name)? {
            return Ok(json!({"on":false,"notes":[]}));
        }
        let mut data = super::read(db, &Who::user(&name), &json!(q))?;
        data["on"] = json!(true);
        Ok(data)
    })
    .await?;
    Ok(api::ok(data))
}

async fn announce(State(s): State<Server>, Path(name): Path<String>, Json(mut body): Json<Value>) -> Result<Json<Value>, Failure> {
    if !body.is_object() {
        return Err(Failure(axum::http::StatusCode::BAD_REQUEST, "Send a JSON object.".into()));
    }
    body["kind"] = json!("announce");
    let scrubbed = s.clone();
    let data = api::db(s, move |db| {
        let scrub = |text: &str| crate::memory::redact_secrets(&scrubbed.vault.scrubber.scrub(text, None));
        super::add(db, &scrub, &Who::user(&name), &body, super::now_ms())
    })
    .await?;
    Ok(api::ok(data))
}

async fn switch(State(s): State<Server>, Path(name): Path<String>, Json(body): Json<Value>) -> Result<Json<Value>, Failure> {
    let on = body["on"].as_bool().ok_or_else(|| Failure(axum::http::StatusCode::BAD_REQUEST, "on must be true or false.".into()))?;
    api::db(s, move |db| {
        api::project_path(db, &name)?;
        db.execute(
            "INSERT INTO project_settings(name,extra) VALUES(?1,json_object('workNotes',json(?2)))
             ON CONFLICT(name) DO UPDATE SET extra=json_set(CASE WHEN json_valid(extra) THEN extra ELSE '{}' END,'$.workNotes',json(?2))",
            params![name, on.to_string()],
        )?;
        Ok(())
    })
    .await?;
    Ok(api::ok(json!({"on":on})))
}
