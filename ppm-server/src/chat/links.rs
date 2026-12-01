use crate::{api, Server};
use axum::{
    extract::{Path, State},
    routing::get,
    Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{name}/chat/sessions/{id}/links", get(links))
}
async fn links(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> api::Reply {
    let home = s.home.clone();
    api::db(s,move|db| {
        api::chat_project_path(db,&home,&name)?;
        if !(8..=64).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)) {
            return Err(api::bad("Invalid session id"));
        }
        let Some(id) = crate::collab::original(db,&name,&id)? else {return Ok(api::ok(json!([])))};
        let mut stmt=db.prepare("WITH related(peer,relation,rank,seq,last_at) AS (
            SELECT parent,'parent',0,rowid,NULL FROM chat_spawns WHERE child=?1
            UNION ALL SELECT child,'child',1,rowid,NULL FROM chat_spawns WHERE parent=?1
            UNION ALL SELECT CASE WHEN first=?1 THEN second ELSE first END,'messaged',2,rowid,last_at
              FROM chat_pairs WHERE first=?1 OR second=?1)
            SELECT coalesce(c.thread_id,peer),relation,last_at FROM related JOIN chat_sessions s ON s.id=peer LEFT JOIN codex_sessions c ON c.id=s.id
            WHERE s.project=?2 AND peer!=?1
            ORDER BY rank,seq")?;
        let mut rows=stmt.query([id,name])?;
        let mut indexes=HashMap::new();
        let mut out:Vec<Value>=Vec::new();
        while let Some(row)=rows.next()? {
            let peer:String=row.get(0)?;
            let index=*indexes.entry(peer.clone()).or_insert_with(|| {
                out.push(json!({"sessionId":peer,"relations":[]}));
                out.len()-1
            });
            let item=&mut out[index];
            item["relations"].as_array_mut().unwrap().push(json!(row.get::<_,String>(1)?));
            if let Some(at)=row.get::<_,Option<i64>>(2)?.filter(|x| *x!=0) {
                item["lastInteractionAt"]=json!(at);
            }
        }
        Ok(api::ok(json!(out)))
    }).await
}
