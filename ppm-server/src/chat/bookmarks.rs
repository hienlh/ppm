use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, State},
    routing::{get, put},
    Router,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub fn routes() -> Router<Server> {
    Router::new()
        .route(
            "/api/project/{name}/chat/sessions/{id}/bookmarks",
            get(list),
        )
        .route(
            "/api/project/{name}/chat/sessions/{id}/bookmarks/{turn}",
            put(save).delete(remove),
        )
}

fn rows(db: &Connection, session: &str) -> Reply {
    let mut query = db.prepare("SELECT turn_id,turn_n,label,created_at FROM session_bookmarks WHERE session_id=? ORDER BY turn_n IS NULL,turn_n,created_at")?;
    let entries=query.query_map([session],|r|{
        let mut item=json!({"turnId":r.get::<_,String>(0)?,"label":r.get::<_,String>(2)?,"createdAt":r.get::<_,String>(3)?});
        if let Some(n)=r.get::<_,Option<i64>>(1)? { item["turnN"]=json!(n); }
        Ok(item)
    })?.collect::<Result<Vec<_>,_>>()?;
    Ok(api::ok(json!(entries)))
}

async fn list(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Reply {
    let home = s.home.clone();
    api::db(s, move |db| {
        api::chat_project_path(db, &home, &name)?;
        rows(db, &id)
    })
    .await
}

fn validate(turn: &str) -> Result<(), Failure> {
    let raw = turn.strip_prefix("u:").unwrap_or(turn);
    if (8..=64).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        Ok(())
    } else {
        Err(api::bad("Invalid turn id"))
    }
}

async fn save(
    State(s): State<Server>,
    Path((name, id, turn)): Path<(String, String, String)>,
    body: Bytes,
) -> Reply {
    validate(&turn)?;
    let body = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    let label = body["label"]
        .as_str()
        .unwrap_or("")
        .trim()
        .encode_utf16()
        .take(200)
        .collect::<Vec<_>>();
    let n = body["turnN"].as_i64().filter(|n| *n > 0);
    let home = s.home.clone();
    api::db(s,move|db|{
        api::chat_project_path(db,&home,&name)?;
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO session_bookmarks VALUES (?,?,?,?,strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(session_id,turn_id) DO UPDATE SET label=excluded.label,turn_n=coalesce(excluded.turn_n,turn_n)",params![id,turn,n,String::from_utf16_lossy(&label)])?;
        tx.execute("DELETE FROM session_bookmarks WHERE session_id=?1 AND turn_id NOT IN (SELECT turn_id FROM session_bookmarks WHERE session_id=?1 ORDER BY created_at DESC,rowid DESC LIMIT 200)",[&id])?;
        let reply=rows(&tx,&id)?;
        tx.commit()?;
        Ok(reply)
    }).await
}

async fn remove(
    State(s): State<Server>,
    Path((name, id, turn)): Path<(String, String, String)>,
) -> Reply {
    validate(&turn)?;
    let home = s.home.clone();
    api::db(s, move |db| {
        api::chat_project_path(db, &home, &name)?;
        let tx = db.transaction()?;
        tx.execute(
            "DELETE FROM session_bookmarks WHERE session_id=? AND turn_id=?",
            params![id, turn],
        )?;
        let reply = rows(&tx, &id)?;
        tx.commit()?;
        Ok(reply)
    })
    .await
}
