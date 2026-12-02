use crate::{api, Server};
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Json, Router,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::collections::HashMap;

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{name}/chat/sessions", get(list).post(create))
        .route("/api/project/{name}/chat/sessions/{id}/design", get(design))
        .route("/api/project/{name}/specs/by-session/{id}", get(spec))
}
async fn spec(State(server): State<Server>, Path((name, id)): Path<(String, String)>) -> api::Reply {
    api::db(server, move |db| {
        api::project_path(db, &name)?;
        let binding = db.query_row(
            "SELECT b.slug,b.task_id,CASE WHEN c.id IS NOT NULL THEN 'codex' WHEN s.id IS NOT NULL THEN 'claude' END FROM spec_session_bindings b
             LEFT JOIN chat_sessions s ON s.id=b.session_id
             LEFT JOIN codex_sessions c ON c.id=b.session_id OR c.thread_id=b.session_id
             WHERE b.project=?1 AND (b.session_id=?2 OR c.thread_id=?2 OR c.id=?2)",
            [name, id], |row| Ok(json!({
                "slug": row.get::<_, String>(0)?,
                "taskId": row.get::<_, Option<String>>(1)?,
                "providerId": row.get::<_, Option<String>>(2)?,
            })),
        ).optional()?;
        Ok(api::ok(json!(binding)))
    }).await
}
async fn design(State(server): State<Server>, Path((name, id)): Path<(String, String)>) -> api::Reply {
    let home = server.home.clone();
    api::db(server, move |db| {
        api::chat_project_path(db, &home, &name)?;
        let slug: Option<String> = db.query_row(
            "SELECT design_slug FROM session_designs WHERE session_id=?",
            [id], |row| row.get(0),
        ).optional()?;
        Ok(api::ok(json!({"designSlug": slug})))
    }).await
}
async fn create(
    State(s): State<Server>,
    Path(name): Path<String>,
    crate::body::Body(body, _): crate::body::Body<Value, crate::body::Caught400>,
) -> Result<(axum::http::StatusCode, Json<Value>), api::Failure> {
    let provider = body["providerId"].as_str().filter(|p|!p.is_empty()).unwrap_or("claude");
    let codex=provider=="codex";
    let mock=provider=="mock";
    let cursor=provider=="cursor" && crate::cursor::is_available();
    let antigravity=provider=="antigravity" && crate::antigravity::connection::is_available(Some(&s.home));
    let assistant=name==crate::assistant::sessions::PROJECT;
    if body.get("assistant").is_some_and(|v|v.as_bool()!=Some(assistant)) {
        return Err(api::bad(if assistant {"Every session in the PPM Assistant project is an Assistant session"} else {"Assistant sessions can only be created in the PPM Assistant project"}));
    }
    if assistant && !body["designSlug"].is_null(){return Err(api::bad("An Assistant session cannot be a design session"));}
    let design=body.get("designSlug").filter(|v|!v.is_null()).map(|v|v.as_str().filter(|slug|crate::design_preview::slug_ok(slug)).map(str::to_owned).ok_or_else(||api::bad("Invalid designSlug"))).transpose()?;
    if !codex && !mock && !cursor && !antigravity && provider != "claude" {
        return Err(api::bad(format!("Provider \"{provider}\" not found")));
    }
    if (mock || cursor || antigravity) && design.is_some(){return Err(api::bad(format!("Provider \"{provider}\" does not support design sessions")));}
    if (mock || cursor || antigravity) && assistant{return Err(api::bad(format!("Provider \"{provider}\" does not support PPM Assistant sessions")));}
    if assistant {
        return crate::assistant::sessions::create(s,body["title"].as_str().unwrap_or("New Chat").into(),provider.into()).await;
    }
    let spec = &body["spec"];
    let start_spec = design.is_none() && matches!(spec["kind"].as_str(),Some("quick"|"feature"|"bugfix"));
    let spec_title = spec["title"].as_str().map(str::trim).filter(|s|!s.is_empty())
        .or_else(||body["title"].as_str().filter(|s|!s.is_empty())).unwrap_or("Spec")
        .chars().take(120).collect::<String>();
    let spec_options = json!({"kind":spec["kind"],"checks":spec["checks"],"workflow":spec["workflow"]});
    let title = body["title"].as_str().unwrap_or("New Chat").to_owned();
    api::db(s.clone(),move|db|{
        let path=api::project_path(db,&name)?;
        let tx=db.transaction()?;
        let (id, created)=insert_session(&tx,&name,&title,codex)?;
        if let Some(slug)=design{tx.execute("INSERT INTO session_designs(session_id,design_slug) VALUES(?,?)",rusqlite::params![id,slug])?;}
        let provider=if codex{"codex"}else if mock{"mock"}else if cursor{"cursor"}else if antigravity{"antigravity"}else{"claude"};
        if mock || cursor || antigravity {tx.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?,?)",rusqlite::params![id,provider])?;}
        if cursor {tx.execute("INSERT INTO cursor_sessions(id) VALUES(?)",[&id])?;}
        if antigravity {tx.execute("INSERT INTO antigravity_sessions(id) VALUES(?)",[&id])?;}
        if let Some(account)=body["accountId"].as_str(){let _=crate::accounts::bind(&tx,&id,provider,account);}
        tx.commit()?;
        let mut created_session=json!({"id":id,"providerId":provider,"title":title,"projectName":name,"projectPath":path,"createdAt":created});
        if mock {created_session.as_object_mut().unwrap().remove("projectPath");}
        if start_spec {
            let mut options=spec_options;
            options["sessionId"]=json!(id);
            if let Ok(view)=crate::specs::create_in_project(db,&s,&name,&path,&options,&spec_title) {
                created_session["spec"]=json!({"slug":view["slug"]});
            }
        }
        Ok((axum::http::StatusCode::CREATED,api::ok(created_session)))
    }).await
}
async fn list(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    api::db(s.clone(),move|db|{
        let path=api::chat_project_path(db,&s.home,&name)?;
        let limit=q.get("limit").and_then(|v|v.parse::<i64>().ok()).unwrap_or(50).clamp(1,200);
        let offset=q.get("offset").and_then(|v|v.parse::<i64>().ok()).unwrap_or(0).max(0);
        let provider_filter = q.get("providerId").map(String::as_str).filter(|v| !v.is_empty());
        let search_q = q.get("q").map(|v|v.trim()).unwrap_or("");
        let mut query=db.prepare("SELECT coalesce(c.thread_id,ag.acp_id,cur.cli_id,s.id),
            coalesce(st.title,st_orig.title,a.title,s.title),
            s.created,
            EXISTS(SELECT 1 FROM session_pins p WHERE p.session_id=coalesce(c.thread_id,ag.acp_id,cur.cli_id,s.id)),
            (SELECT json_object('id',t.id,'name',t.name,'color',t.color) FROM session_tags stg JOIN project_tags t ON t.id=stg.tag_id WHERE stg.session_id=coalesce(c.thread_id,ag.acp_id,cur.cli_id,s.id)),
            (SELECT state FROM session_archive ar WHERE ar.session_id=coalesce(c.thread_id,ag.acp_id,cur.cli_id,s.id)),
            coalesce(o.provider,a.provider,CASE WHEN c.id IS NULL THEN 'claude' ELSE 'codex' END)
            FROM chat_sessions s
            LEFT JOIN assistant_sessions a ON a.id=s.id
            LEFT JOIN codex_sessions c ON s.id=c.id
            LEFT JOIN antigravity_sessions ag ON s.id=ag.id
            LEFT JOIN cursor_sessions cur ON s.id=cur.id
            LEFT JOIN other_chat_providers o ON o.id=s.id
            LEFT JOIN session_titles st ON st.session_id=coalesce(c.thread_id,ag.acp_id,cur.cli_id,s.id)
            LEFT JOIN session_titles st_orig ON st_orig.session_id=s.id
            WHERE coalesce(s.project,'__assistant__')=?1
              AND (?2 IS NULL OR ?2=coalesce(o.provider,a.provider,CASE WHEN c.id IS NULL THEN 'claude' ELSE 'codex' END))
              AND instr(lower(coalesce(st.title,st_orig.title,a.title,s.title)),lower(?3))>0
            ORDER BY 4 DESC,s.created DESC,s.rowid DESC LIMIT ?4 OFFSET ?5")?;
        let mut rows=query.query_map(rusqlite::params![name,provider_filter,search_q,limit+1,offset],|r|{
            let tag=r.get::<_,Option<String>>(4)?.and_then(|t|serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
            Ok(json!({"id":r.get::<_,String>(0)?,"providerId":r.get::<_,String>(6)?,"title":r.get::<_,String>(1)?,"projectName":name,"projectPath":path,"createdAt":r.get::<_,String>(2)?,"pinned":r.get::<_,bool>(3)?,"tag":tag,"archive":r.get::<_,Option<String>>(5)?}))
        })?.collect::<Result<Vec<_>,_>>()?;
        if name != crate::assistant::sessions::PROJECT && provider_filter == Some("antigravity") && offset == 0 {
            let mut seen: std::collections::HashSet<String> = rows.iter().filter_map(|r| r["id"].as_str().map(str::to_owned)).collect();
            let q_lower = search_q.to_lowercase();
            for (sid, title, created_at, updated_at) in crate::antigravity::history::list_disk_sessions(db, &s.home, &path) {
                if !seen.insert(sid.clone()) { continue; }
                if !q_lower.is_empty() && !title.to_lowercase().contains(&q_lower) { continue; }
                rows.push(json!({"id":sid,"providerId":"antigravity","title":title,"projectName":name,"projectPath":path,"createdAt":created_at,"updatedAt":updated_at,"pinned":false,"tag":null,"archive":null}));
            }
        } else if name != crate::assistant::sessions::PROJECT && provider_filter == Some("cursor") && offset == 0 {
            let mut seen: std::collections::HashSet<String> = rows.iter().filter_map(|r| r["id"].as_str().map(str::to_owned)).collect();
            let q_lower = search_q.to_lowercase();
            for (sid, title, created_at) in crate::cursor::list_disk_sessions() {
                if !seen.insert(sid.clone()) { continue; }
                if !q_lower.is_empty() && !title.to_lowercase().contains(&q_lower) { continue; }
                rows.push(json!({"id":sid,"providerId":"cursor","title":title,"projectName":name,"projectPath":path,"createdAt":created_at,"pinned":false,"tag":null,"archive":null}));
            }
        }
        let more=rows.len()>limit as usize; rows.truncate(limit as usize);
        Ok(api::ok(json!({"sessions":rows,"hasMore":more})))
    }).await
}

pub(crate) fn insert_session(db:&rusqlite::Connection,name:&str,title:&str,codex:bool)->rusqlite::Result<(String,String)> {
    let id=uuid::Uuid::new_v4().to_string();
    let created:String=db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')",[],|r|r.get(0))?;
    db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES (?,?,?,?)",rusqlite::params![id,name,title,created])?;
    if codex {db.execute("INSERT INTO codex_sessions(id) VALUES (?)",[&id])?;}
    Ok((id,created))
}
