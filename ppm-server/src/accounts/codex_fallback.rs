//! Fallback authorization extends the existing session pin; never changes healthy normal routing.
use crate::{api, Server};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

pub(crate) fn project(db: &Connection, session: &str) -> rusqlite::Result<Option<String>> {
    db.query_row("SELECT project FROM chat_sessions WHERE id=COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?1),?1)", [session], |r| r.get(0)).optional().map(Option::flatten)
}
pub(crate) fn business(a: &Value) -> bool {
    a["type"] == "chatgpt" && matches!(a["planType"].as_str(), Some("business" | "self_serve_business_prolite" | "team"))
}
pub(crate) fn allowed(db: &Connection, project: &str, a: &Value) -> bool {
    let list = list(db, project);
    list.as_array().is_some_and(|ids| ids.iter().any(|id| id == &a["id"]))
        && (!project.to_ascii_lowercase().contains("nxsys") || business(a))
}
pub(crate) fn list(db: &Connection, project: &str) -> Value {
    db.query_row("SELECT extra FROM project_settings WHERE name=?1", [project], |r| r.get::<_,String>(0)).ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| v.get("codexFallbackAccounts").cloned()).unwrap_or_else(||json!([]))
}
/// Recheck in the binding transaction: an allowlist may have changed during asynchronous quota reads.
pub(crate) fn authorize(db: &Connection, session: &str, id: &str) -> Result<Value,api::Failure> {
    let project=project(db,session)?.unwrap_or_default();
    let a=super::store::account(db,"codex",id)?.ok_or_else(||api::bad("Fallback account no longer exists"))?;
    if !allowed(db,&project,&a) || a["status"]!="active" || super::codex_credit_hold::active(&a,chrono::Utc::now().timestamp()) {
        return Err(api::bad("Fallback authorization changed; no account was switched"));
    }
    Ok(a)
}
pub(crate) async fn select(s: &Server, session: &str, current: &str) -> Result<Value, api::Failure> {
    let session = session.to_owned();
    let class = { let session = session.clone(); api::db(s.clone(), move |db| Ok(super::chat_work_kind::class_of_session(db, &session))).await? };
    let excluded = api::db(s.clone(), move |db| {
        let project = project(db, &session)?.unwrap_or_default();
        Ok(super::store::all(db, "codex")?.iter().filter(|a| !allowed(db, &project, a))
            .filter_map(|a| a["id"].as_str().map(str::to_owned)).collect::<Vec<_>>())
    }).await?;
    let mut excluded = excluded;
    let candidates = api::db(s.clone(), |db| super::store::all(db,"codex")).await?;
    let refs: Vec<_> = candidates.iter().filter(|a| a["id"].as_str().is_some_and(|id| !excluded.iter().any(|x|x==id))).collect();
    excluded.extend(super::codex_accounts::guard_blocked(s,&refs,class).await.into_iter().map(|b|b.id));
    super::codex_accounts::select_excluding(s, Some(current), &excluded).await
}

pub(crate) async fn held_login(s: Server, session: String, current: &str, held: &Value) -> Result<Option<(String,String)>,api::Failure> {
    let picked=select(&s,&session,current).await?;
    let Some(id)=picked["id"].as_str().map(str::to_owned) else {return Err(api::bad(super::codex_credit_hold::message(held)))};
    api::db(s,move|db| {
        let tx=db.unchecked_transaction()?;
        let account=authorize(&tx,&session,&id)?;
        let home=account["home"].as_str().ok_or_else(||api::bad("Account login is unavailable"))?.to_owned();
        super::bind(&tx,&session,"codex",&id)?;
        tx.commit()?;
        Ok(Some((id,home)))
    }).await
}

pub(crate) async fn set_route(axum::extract::State(s): axum::extract::State<Server>, axum::Json(body): axum::Json<Value>) -> api::Reply {
    let project = body["project"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| api::bad("project required"))?.to_owned();
    let ids = body["accountIds"].as_array().filter(|a| a.len() <= 100).ok_or_else(|| api::bad("accountIds must be a list"))?.clone();
    api::db(s, move |db| {
        let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE name=?1)", [&project], |r| r.get(0))?;
        if !exists { return Err(api::bad("Project not found")); }
        for id in &ids {
            let a = super::store::account(db, "codex", id.as_str().ok_or_else(|| api::bad("Account id must be text"))?)?.ok_or_else(|| api::bad("Account not found"))?;
            if project.to_ascii_lowercase().contains("nxsys") && !business(&a) { return Err(api::bad("Nxsys fallback requires an explicitly approved Business account")); }
        }
        let mut extra = db.query_row("SELECT extra FROM project_settings WHERE name=?1", [&project], |r|r.get::<_,String>(0)).optional()?
            .and_then(|s|serde_json::from_str::<Value>(&s).ok()).unwrap_or_else(||json!({}));
        extra["codexFallbackAccounts"] = json!(ids);
        db.execute("INSERT INTO project_settings(name,extra) VALUES(?1,?2) ON CONFLICT(name) DO UPDATE SET extra=excluded.extra", rusqlite::params![project,extra.to_string()])?;
        Ok(api::ok(json!({"project":project,"accountIds":ids})))
    }).await
}
