use crate::{api, Server};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::get,
    Router,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

pub fn routes() -> Router<Server> {
    Router::new().route(
        "/api/project/{name}/chat/drafts/{id}",
        get(load).put(save).delete(remove),
    )
}
pub(super) async fn load(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> api::Reply {
    let home = s.home.clone();
    api::db(s,move|db| {
        let path=api::chat_project_path(db,&home,&name)?;
        let draft=db.query_row("SELECT content,attachments,voice,updated_at FROM chat_drafts WHERE project_path=? AND session_id=?",[path,id],|r|{
            let voice=r.get::<_,Option<String>>(2)?.and_then(|v|serde_json::from_str::<Value>(&v).ok());
            Ok(json!({"content":r.get::<_,String>(0)?,"attachments":r.get::<_,String>(1)?,"voice":voice,"updatedAt":r.get::<_,String>(3)?}))
        }).optional()?;
        Ok(api::ok(json!(draft)))
    }).await
}
async fn save(
    State(s): State<Server>,
    Path((name, id)): Path<(String, String)>,
    req: axum::extract::Request,
) -> api::Reply {
    let home = s.home.clone();
    let path = api::db(s.clone(), move |db| api::chat_project_path(db, &home, &name)).await?;
    let body = crate::body::read(req).await?;
    // The project first, as the reference's middleware does; then Bun's own parse error, a 500.
    let input = crate::body::parse_reference(&body)
        .map_err(|m| api::Failure(StatusCode::INTERNAL_SERVER_ERROR, format!("JSON Parse error: {m}")))?;
    let failure = || {
        api::Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not encode chat draft".into(),
        )
    };
    let output = timeout(Duration::from_secs(5), async {
        let mut child = Command::new("bun")
            .arg("--no-install")
            .arg(crate::app_files::script("scripts/converters/draft.ts"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        // Drain stdout only after stdin closes: the converter reads the entire request first.
        child.stdin.take().unwrap().write_all(&body).await?;
        child.wait_with_output().await
    })
    .await
    .map_err(|_| failure())?
    .map_err(|_| failure())?;
    if !output.status.success() {
        return Err(failure());
    }
    let encoded: Value = serde_json::from_slice(&output.stdout)?;
    let content = encoded["content"].as_str().ok_or_else(failure)?.to_owned();
    let voice = encoded
        .get("voice")
        .filter(|v| !v.is_null())
        .map(ToString::to_string);
    api::db(s,move|db|{
        db.execute("INSERT INTO chat_drafts VALUES (?,?,?,?,?,datetime('now'))
         ON CONFLICT(project_path,session_id) DO UPDATE SET content=excluded.content,attachments=excluded.attachments,
         voice=CASE WHEN ?6 THEN excluded.voice ELSE chat_drafts.voice END,updated_at=excluded.updated_at",
         params![path,id,content,input["attachments"].as_str().unwrap_or("[]"),voice,input.get("voice").is_some()])?;
        Ok(api::ok(json!({"saved":true})))
    }).await
}
async fn remove(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> api::Reply {
    let home = s.home.clone();
    api::db(s, move |db| {
        let path = api::chat_project_path(db, &home, &name)?;
        db.execute(
            "DELETE FROM chat_drafts WHERE project_path=? AND session_id=?",
            [path, id],
        )?;
        Ok(api::ok(json!({"deleted":true})))
    })
    .await
}
