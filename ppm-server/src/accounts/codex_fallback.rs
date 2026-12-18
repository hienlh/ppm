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
        && (!business_only(db, project) || business(a))
}
fn extra(db: &Connection, project: &str) -> Value {
    db.query_row("SELECT extra FROM project_settings WHERE name=?1", [project], |r| r.get::<_,String>(0)).ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null)
}
pub(crate) fn list(db: &Connection, project: &str) -> Value {
    extra(db, project).get("codexFallbackAccounts").cloned().unwrap_or_else(||json!([]))
}
/// A project marked "Business accounts only" falls back only to Business or Team accounts. Off unless the project sets it.
pub(crate) fn business_only(db: &Connection, project: &str) -> bool {
    extra(db, project)[BUSINESS_ONLY].as_bool().unwrap_or(false)
}
/// The `project_settings.extra` key of the per-project "Business accounts only" flag.
pub(crate) const BUSINESS_ONLY: &str = "codexBusinessOnly";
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
    // Either or both: the approved fallback accounts, and the project's "Business accounts only" flag.
    let ids = match body.get("accountIds") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_array().filter(|a| a.len() <= 100).ok_or_else(|| api::bad("accountIds must be a list"))?.clone()),
    };
    let flag = match body.get("businessOnly") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_bool().ok_or_else(|| api::bad("businessOnly must be true or false"))?),
    };
    if ids.is_none() && flag.is_none() { return Err(api::bad("accountIds or businessOnly required")); }
    api::db(s, move |db| {
        let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE name=?1)", [&project], |r| r.get(0))?;
        if !exists { return Err(api::bad("Project not found")); }
        let only = flag.unwrap_or_else(|| business_only(db, &project));
        for id in ids.iter().flatten() {
            let a = super::store::account(db, "codex", id.as_str().ok_or_else(|| api::bad("Account id must be text"))?)?.ok_or_else(|| api::bad("Account not found"))?;
            if only && !business(&a) { return Err(api::bad("This project takes Business accounts only; approve a Business or Team account")); }
        }
        let mut extra = db.query_row("SELECT extra FROM project_settings WHERE name=?1", [&project], |r|r.get::<_,String>(0)).optional()?
            .and_then(|s|serde_json::from_str::<Value>(&s).ok()).filter(Value::is_object).unwrap_or_else(||json!({}));
        if let Some(ids) = &ids { extra["codexFallbackAccounts"] = json!(ids); }
        if let Some(flag) = flag { extra[BUSINESS_ONLY] = json!(flag); }
        db.execute("INSERT INTO project_settings(name,extra) VALUES(?1,?2) ON CONFLICT(name) DO UPDATE SET extra=excluded.extra", rusqlite::params![project,extra.to_string()])?;
        Ok(api::ok(json!({"project":project,"accountIds":extra.get("codexFallbackAccounts").cloned().unwrap_or_else(||json!([])),"businessOnly":only})))
    }).await
}
