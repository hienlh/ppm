use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::post,
    Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

pub fn routes() -> Router<Server> {
    Router::new().route(
        "/api/project/{project}/chat/sessions/{id}/stop-children",
        post(stop_children),
    )
}
fn valid(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
pub(crate) fn original(
    db: &Connection,
    project: &str,
    id: &str,
) -> Result<Option<String>, Failure> {
    Ok(db.query_row("SELECT s.id FROM chat_sessions s LEFT JOIN codex_sessions c ON s.id=c.id WHERE s.project=?1 AND (s.id=?2 OR c.thread_id=?2)",params![project,id],|r|r.get(0)).optional()?)
}
pub(crate) fn children(
    db: &Connection,
    project: &str,
    parent: &str,
) -> Result<Vec<(String, String)>, Failure> {
    let mut q=db.prepare("SELECT s.id,coalesce(c.thread_id,s.id) FROM chat_spawns p JOIN chat_sessions s ON s.id=p.child LEFT JOIN codex_sessions c ON c.id=s.id WHERE p.parent=? AND s.project=? ORDER BY p.rowid")?;
    let rows = q
        .query_map(params![parent, project], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}
pub(crate) fn record_spawn(
    db: &Connection,
    child: &str,
    parent: &str,
    project: &str,
) -> Result<(), Failure> {
    let Some(parent) = original(db, project, parent)? else {
        return Err(api::bad("Parent session not found"));
    };
    db.execute(
        "INSERT INTO chat_spawns(child,parent) VALUES(?,?)",
        params![child, parent],
    )?;
    Ok(())
}
async fn stop_children(
    State(s): State<Server>,
    Path((project, id)): Path<(String, String)>,
) -> Reply {
    if !valid(&id) {
        return Err(api::bad("Invalid session id"));
    }
    api::db(s.clone(), move |db| {
        api::project_path(db, &project)?;
        let mut stopped = Vec::new();
        if let Some(parent) = original(db, &project, &id)? {
            for (original, id) in children(db, &project, &parent)? {
                if s.chats.phase(&project, &original)["running"] == true {
                    s.chats
                        .cancel(&project, &original)
                        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                    stopped.push(id);
                }
            }
        }
        Ok(api::ok(json!({"stopped":stopped})))
    })
    .await
}
