use crate::{api, Server};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::get,
    Router,
};
use rusqlite::OptionalExtension;
use serde_json::json;

pub fn routes() -> Router<Server> {
    Router::new().route(
        "/api/project/{name}/chat/sessions/{id}/file-changes/count",
        get(count),
    )
}

fn valid(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

async fn count(
    State(server): State<Server>,
    Path((name, id)): Path<(String, String)>,
) -> api::Reply {
    let home = server.home.clone();
    let root = server.home.join("session-baselines");
    api::db(server, move |db| {
        api::chat_project_path(db, &home, &name)?;
        if !valid(&id) {
            return Err(api::bad("Invalid session id"));
        }
        let owner: Option<String> = db
            .query_row("SELECT project FROM chat_sessions WHERE id=?1 AND id NOT IN (SELECT id FROM internal_chats)", [&id], |r| {
                r.get(0)
            })
            .optional()?;
        let missing = || api::Failure(StatusCode::NOT_FOUND, "Session not found".into());
        if owner.as_ref().is_some_and(|project| project != &name) {
            return Err(missing());
        }
        let mut chain = vec![id];
        let mut count = 0;
        for depth in 0..=20 {
            let current = &chain[depth];
            let dir = root.join(current);
            if dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                if let Ok(entries) = dir.read_dir() {
                    for entry in entries.flatten() {
                        let filename = entry.file_name();
                        let record = filename.as_encoded_bytes().ends_with(b".json");
                        if owner.is_none() && (record || filename == "history") {
                            return Err(missing());
                        }
                        count += usize::from(record);
                        if count == 500 {
                            return Ok(api::ok(json!({"count":count})));
                        }
                    }
                }
            }
            let parent: Option<String> = db
                .query_row(
                    "SELECT parent FROM chat_branches WHERE child=?",
                    [current],
                    |r| r.get(0),
                )
                .optional()?;
            match parent {
                Some(parent) if valid(&parent) && !chain.contains(&parent) => chain.push(parent),
                _ => break,
            }
        }
        Ok(api::ok(json!({"count":count})))
    })
    .await
}
