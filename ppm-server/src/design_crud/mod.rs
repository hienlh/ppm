//! `/api/project/:name/designs` — the design folders of one project: list, read, create, rename and
//! delete (TS `designs.ts`, `design-store.service.ts`). Every path comes from the registered project
//! path plus a validated slug; nothing the client sends is used as a path.
//!
//! A change to a design's files takes the design's lock (shared with comments, snapshots and restore)
//! before any database transaction, and finishes an interrupted restore before it reads anything.
pub(crate) mod json;
pub(crate) mod jsdate;
pub(crate) mod manifest;
mod starter;
pub(crate) mod store;
mod system_writes;
mod systems;
#[cfg(test)]
mod tests;

use crate::{
    api::{self, Failure},
    design_comments::{model::Refusal, store::with_design},
    design_share::links,
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

fn status(r: &Refusal) -> StatusCode {
    StatusCode::from_u16(r.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}
fn fail(r: Refusal) -> Response {
    if r.status >= 500 {
        log_error!("design", "{}: {}", r.code, r.message);
    }
    (status(&r), Json(json!({"ok": false, "error": r.message}))).into_response()
}
fn failure(r: Refusal) -> Failure {
    Failure(status(&r), r.message)
}
fn expected_object() -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": "Expected a JSON object"}))).into_response()
}
fn body_object(b: &Bytes) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(b) {
        Ok(Value::Object(o)) => Some(o),
        _ => None,
    }
}
async fn project(s: &Server, name: String) -> Result<String, Failure> {
    api::db(s.clone(), move |c| api::project_path(c, &name)).await
}
macro_rules! scope {
    ($s:ident, $name:ident) => {
        match project(&$s, $name.clone()).await {
            Ok(p) => p,
            Err(f) => return f.into_response(),
        }
    };
}
/// Runs blocking file work off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, Refusal> + Send + 'static) -> Result<T, Refusal> {
    tokio::task::spawn_blocking(f).await.map_err(|e| crate::design_comments::model::refuse(500, "EFAIL", e.to_string()))?
}
/// Every open PPM reads the project's design list again.
fn announce(s: &Server, name: &str) {
    let _ = s.events.send(json!({"type": "design:list_changed", "projectName": name}).to_string());
}

async fn list(State(s): State<Server>, Path(name): Path<String>) -> Response {
    let p = scope!(s, name);
    let srv = s.clone();
    match blocking(move || Ok((store::list(&srv, &p)?, store::systems(&srv, &p)?))).await {
        Ok((designs, systems)) => api::ok(json!({"designs": designs, "systems": systems})).into_response(),
        Err(r) => fail(r),
    }
}
async fn create(State(s): State<Server>, Path(name): Path<String>, body: Bytes) -> Response {
    let p = scope!(s, name);
    let Some(input) = body_object(&body) else { return expected_object() };
    let srv = s.clone();
    match blocking(move || store::create(&srv, &p, &input)).await {
        Ok(v) => {
            announce(&s, &name);
            (StatusCode::CREATED, api::ok(v)).into_response()
        }
        Err(r) => fail(r),
    }
}
async fn show(State(s): State<Server>, Path((name, slug)): Path<(String, String)>) -> Response {
    let p = scope!(s, name);
    let srv = s.clone();
    match blocking(move || store::get(&crate::design_comments::resolve_design_dir(&srv, &p, &slug)?, &slug)).await {
        Ok(v) => api::ok(v).into_response(),
        Err(r) => fail(r),
    }
}
async fn rename(State(s): State<Server>, Path((name, slug)): Path<(String, String)>, body: Bytes) -> Response {
    let p = scope!(s, name);
    let Some(input) = body_object(&body) else { return expected_object() };
    let Some(title) = input.get("title").and_then(Value::as_str).and_then(|t| manifest::normalize_title(&json::J::Str(t.to_owned()))) else {
        return fail(crate::design_comments::model::refuse(400, "EBADTITLE", "A design needs a title"));
    };
    let target = slug.clone();
    match with_design(&s, &p, &slug, move |_, dir| store::rename(dir, &target, title)).await {
        Ok(v) => {
            announce(&s, &name);
            api::ok(v).into_response()
        }
        Err(r) => fail(r),
    }
}
/// Deleting needs `?confirm=<slug>`, so a stray or replayed request cannot drop a design.
async fn remove(State(s): State<Server>, Path((name, slug)): Path<(String, String)>, Query(q): Query<HashMap<String, String>>) -> Response {
    let p = scope!(s, name);
    if q.get("confirm") != Some(&slug) {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": "Confirm the deletion with ?confirm=<slug>"}))).into_response();
    }
    // The design's lock first, then one transaction: a folder that cannot be removed keeps its share links.
    let _held = s.design_comments.lock(&p, &slug).await;
    let (srv, project_path, target) = (s.clone(), p, slug.clone());
    let done = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        links::schema(&tx)?;
        let dir = crate::design_comments::resolve_design_dir(&srv, &project_path, &target).map_err(failure)?;
        // remove_dir_all never follows a symlink inside the tree; the folder itself was checked not to be one.
        std::fs::remove_dir_all(&dir).map_err(|e| failure(e.into()))?;
        tx.execute("DELETE FROM design_share_links WHERE project_path=?1 AND slug=?2", [&project_path, &target])?;
        tx.commit()?;
        Ok(())
    })
    .await;
    match done {
        Ok(()) => {
            announce(&s, &name);
            api::ok(json!({"deleted": slug})).into_response()
        }
        Err(f) => f.into_response(),
    }
}

/// Hono answers a path it has no route for with this body, whatever the method.
/// `/designs/systems` is also a design slug to every method the systems routes do not take (TS routes `PATCH` and
/// `DELETE` there to the design handlers, which then answer for a design named `systems`).
async fn rename_systems(State(s): State<Server>, Path(name): Path<String>, body: Bytes) -> Response {
    rename(State(s), Path((name, "systems".to_owned())), body).await
}
async fn remove_systems(State(s): State<Server>, Path(name): Path<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    remove(State(s), Path((name, "systems".to_owned())), Query(q)).await
}
async fn apps(State(s): State<Server>, Path(name): Path<String>) -> Response {
    let p = scope!(s, name);
    let srv = s.clone();
    match blocking(move || store::systems(&srv, &p)).await {
        Ok(list) => api::ok(json!(list)).into_response(),
        Err(r) => fail(r),
    }
}
async fn app(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Response {
    let p = scope!(s, name);
    let srv = s.clone();
    match blocking(move || systems::get(store::designs_root(&srv, &p, false)?.as_deref(), &id)).await {
        Ok(v) => api::ok(v).into_response(),
        Err(r) => fail(r),
    }
}
async fn create_app(State(s): State<Server>, Path(name): Path<String>, body: Bytes) -> Response {
    let p = scope!(s, name);
    let Some(input) = body_object(&body) else { return expected_object() };
    let srv = s.clone();
    match blocking(move || system_writes::create(&srv, &p, &input)).await {
        Ok(v) => (StatusCode::CREATED, api::ok(v)).into_response(),
        Err(r) => fail(r),
    }
}
async fn update_app(State(s): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Response {
    let p = scope!(s, name);
    let Some(input) = body_object(&body) else { return expected_object() };
    if let Err(r) = system_writes::checked_id(&id) {
        return fail(r);
    }
    // The designs folder is resolved (and made) before the app's lock is taken, as in TS.
    let _held = s.design_comments.lock(&p, &system_writes::lock_name(&id)).await;
    let srv = s.clone();
    match blocking(move || system_writes::update(&srv, &p, &id, &input)).await {
        Ok(v) => api::ok(v).into_response(),
        Err(r) => fail(r),
    }
}
async fn delete_app(State(s): State<Server>, Path((name, id)): Path<(String, String)>, Query(q): Query<HashMap<String, String>>) -> Response {
    let p = scope!(s, name);
    if q.get("confirm") != Some(&id) {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": "Confirm the removal with ?confirm=<id>"}))).into_response();
    }
    if let Err(r) = system_writes::deletable_id(&id) {
        return fail(r);
    }
    let _held = s.design_comments.lock(&p, &system_writes::lock_name(&id)).await;
    let (srv, target) = (s.clone(), id.clone());
    let files = q.get("deleteFiles").map(String::as_str) == Some("1");
    match blocking(move || system_writes::delete(&srv, &p, &target, files)).await {
        Ok(()) => api::ok(json!({"deleted": id})).into_response(),
        Err(r) => fail(r),
    }
}
async fn stale_app(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Response {
    let p = scope!(s, name);
    let (srv, project_path, target) = (s.clone(), p.clone(), id);
    let system = match blocking(move || systems::get(store::designs_root(&srv, &project_path, false)?.as_deref(), &target)).await {
        Ok(v) => v,
        Err(r) => return fail(r),
    };
    match system_writes::staleness(&p, &system).await {
        Ok(v) => api::ok(v).into_response(),
        Err(r) => fail(r),
    }
}
async fn showcase_app(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Response {
    let p = scope!(s, name);
    let srv = s.clone();
    match blocking(move || system_writes::ensure_showcase(&srv, &p, &id)).await {
        Ok(v) => api::ok(v).into_response(),
        Err(r) => fail(r),
    }
}

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/designs/systems", get(apps).post(create_app).patch(rename_systems).delete(remove_systems).fallback(crate::static_files::unmatched_req))
        .route("/api/project/{name}/designs/systems/{id}", get(app).patch(update_app).delete(delete_app).fallback(crate::static_files::unmatched_req))
        .route("/api/project/{name}/designs/systems/{id}/stale", get(stale_app).fallback(crate::static_files::unmatched_req))
        .route("/api/project/{name}/designs/systems/{id}/showcase", axum::routing::post(showcase_app).fallback(crate::static_files::unmatched_req))
        .route("/api/project/{name}/designs", get(list).post(create))
        .route("/api/project/{name}/designs/{slug}", get(show).patch(rename).delete(remove))
}

/// TS `resolveSystemForDesign`: the app summary (`id`, `label`, `root`, `platform`, `declared`, `builtFrom?`,
/// `hasDesignMd`, `hasTokensCss`, read from `designs/systems/<id>/system.json`) of the app a design's own
/// `design.json` names. Any failure (design missing, app undeclared, unreadable files) answers the `default` app,
/// as in TS. Blocking file reads: call it from `spawn_blocking`.
#[allow(dead_code)]
pub(crate) fn system_for_design(s: &Server, project: &str, slug: &str) -> Result<Value, Refusal> {
    let root = store::designs_root(s, project, false);
    let named = (|| {
        let dir = crate::design_comments::resolve_design_dir(s, project, slug)?;
        let id = manifest::system_id(&store::load(&dir, slug)?.0);
        systems::get(root.as_ref().ok().and_then(|r| r.as_deref()), &id)
    })();
    named.or_else(|_| systems::get(root?.as_deref(), systems::DEFAULT))
}
/// `systemAppRoot`: the app's source folder, from a summary returned by `system_for_design`.
#[allow(dead_code)]
pub(crate) fn app_root(project: &str, system: &Value) -> std::path::PathBuf {
    std::path::Path::new(project).join(system["root"].as_str().unwrap_or("."))
}

pub(crate) async fn after_turn(s:&Server,project:&str,slug:&str){
    let state=s.clone();
    let path=project.to_owned();
    let design=slug.to_owned();
    let target=blocking(move||{
        let dir=crate::design_comments::resolve_design_dir(&state,&path,&design)?;
        let (manifest,_,_)=store::load(&dir,&design)?;
        if let Some(id)=manifest::showcase_for(&manifest){return Ok(Some(id));}
        let id=manifest::system_id(&manifest);
        let root=store::designs_root(&state,&path,false)?;
        let app=systems::get(root.as_deref(),&id)?;
        Ok((app["hasDesignMd"]==true && app["builtFrom"].is_null()).then_some(id))
    }).await;
    if let Ok(Some(id))=target{
        let _guard=s.design_comments.lock(project,&system_writes::lock_name(&id)).await;
        system_writes::record_built_from(s,project,&id).await;
    }
}
