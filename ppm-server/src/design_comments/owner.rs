//! `/api/project/:name/designs/:slug/comments`: pinned element comments and their replies as
//! the owner sees them (TS `design-comments.ts`): every author named, each reviewer's link by
//! its label, and no reviewer's key hash. `POST /context` answers with the server-built
//! snippet for one element without saving anything.
use super::{
    model::*,
    service::{self, Opts},
};
use crate::{
    api::{self, Failure},
    design_share::links,
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;

fn fail(r: Refusal) -> Response {
    if r.status >= 500 {
        log_error!("design", "{}: {}", r.code, r.message);
    }
    (StatusCode::from_u16(r.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), Json(json!({"ok":false,"error":r.message}))).into_response()
}
fn bad_body() -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"error":"Expected a JSON object"}))).into_response()
}
fn body_object(b: &Bytes) -> Option<Value> {
    serde_json::from_slice::<Value>(b).ok().filter(Value::is_object)
}

async fn project(s: &Server, name: String) -> Result<String, Failure> {
    api::db(s.clone(), move |c| api::project_path(c, &name)).await
}

/// Labels of the design's share links by id, read once per response.
async fn labels(s: &Server, project: &str, slug: &str) -> HashMap<String, String> {
    let (p, sl) = (project.to_owned(), slug.to_owned());
    api::db(s.clone(), move |c| {
        links::schema(c)?;
        let mut q = c.prepare("SELECT id,label FROM design_share_links WHERE project_path=?1 AND slug=?2")?;
        let rows = q.query_map([p, sl], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<HashMap<_, _>>>()?;
        Ok(rows)
    })
    .await
    .unwrap_or_default()
}

macro_rules! scope {
    ($s:ident, $name:ident) => {
        match project(&$s, $name).await {
            Ok(p) => p,
            Err(f) => return f.into_response(),
        }
    };
}

async fn list(State(s): State<Server>, Path((name, slug)): Path<(String, String)>) -> Response {
    let p = scope!(s, name);
    match service::list_comments(&s, &p, &slug).await {
        Ok(all) => {
            let l = labels(&s, &p, &slug).await;
            api::ok(Value::Array(all.iter().map(|c| owner_view(c, &l)).collect())).into_response()
        }
        Err(r) => fail(r),
    }
}
async fn create(State(s): State<Server>, Path((name, slug)): Path<(String, String)>, body: Bytes) -> Response {
    let p = scope!(s, name);
    let Some(input) = body_object(&body) else { return bad_body() };
    match service::add_comment(&s, &p, &slug, input, Opts::default()).await {
        Ok(c) => (StatusCode::CREATED, api::ok(owner_view(&c, &labels(&s, &p, &slug).await))).into_response(),
        Err(r) => fail(r),
    }
}
async fn context(State(s): State<Server>, Path((name, slug)): Path<(String, String)>, body: Bytes) -> Response {
    let p = scope!(s, name);
    let Some(input) = body_object(&body) else { return bad_body() };
    match service::preview_element_context(&s, &p, &slug, input).await {
        Ok(v) => api::ok(v).into_response(),
        Err(r) => fail(r),
    }
}
async fn update(State(s): State<Server>, Path((name, slug, id)): Path<(String, String, String)>, body: Bytes) -> Response {
    let p = scope!(s, name);
    let Some(input) = body_object(&body) else { return bad_body() };
    match service::update_comment(&s, &p, &slug, &id, input, Opts::default()).await {
        Ok(c) => api::ok(owner_view(&c, &labels(&s, &p, &slug).await)).into_response(),
        Err(r) => fail(r),
    }
}
async fn remove(State(s): State<Server>, Path((name, slug, id)): Path<(String, String, String)>) -> Response {
    let p = scope!(s, name);
    match service::delete_comment(&s, &p, &slug, &id, Opts::default()).await {
        Ok(()) => api::ok(json!({"deleted":id})).into_response(),
        Err(r) => fail(r),
    }
}
/// Every thread reviewers on one share link started, replies included (TS
/// `DELETE …/shares/:id/comments`). Works for a link whose row is already gone. A refusal the
/// service decided carries its `code`, as the share routes do.
async fn link_threads(State(s): State<Server>, Path((name, slug, id)): Path<(String, String, String)>) -> Response {
    let p = scope!(s, name);
    match service::delete_threads_of_link(&s, &p, &slug, &id).await {
        Ok(n) => api::ok(json!({"deleted":n})).into_response(),
        Err(r) if r.status < 500 => {
            (StatusCode::from_u16(r.status).unwrap_or(StatusCode::BAD_REQUEST), Json(json!({"ok":false,"error":r.message,"code":r.code}))).into_response()
        }
        Err(r) => fail(r),
    }
}
/// Replies answer with the whole thread, so the canvas can replace it in one step.
async fn reply(State(s): State<Server>, Path((name, slug, id)): Path<(String, String, String)>, body: Bytes) -> Response {
    let p = scope!(s, name);
    let Some(input) = body_object(&body) else { return bad_body() };
    match service::add_reply(&s, &p, &slug, &id, input, Opts::default()).await {
        Ok(t) => (StatusCode::CREATED, api::ok(owner_view(&t, &labels(&s, &p, &slug).await))).into_response(),
        Err(r) => fail(r),
    }
}
async fn update_reply(State(s): State<Server>, Path((name, slug, id, rid)): Path<(String, String, String, String)>, body: Bytes) -> Response {
    let p = scope!(s, name);
    let Some(input) = body_object(&body) else { return bad_body() };
    match service::update_reply(&s, &p, &slug, &id, &rid, input, Opts::default()).await {
        Ok(t) => api::ok(owner_view(&t, &labels(&s, &p, &slug).await)).into_response(),
        Err(r) => fail(r),
    }
}
async fn delete_reply(State(s): State<Server>, Path((name, slug, id, rid)): Path<(String, String, String, String)>) -> Response {
    let p = scope!(s, name);
    match service::delete_reply(&s, &p, &slug, &id, &rid, Opts::default()).await {
        Ok(t) => api::ok(owner_view(&t, &labels(&s, &p, &slug).await)).into_response(),
        Err(r) => fail(r),
    }
}

pub fn routes() -> Router<Server> {
    const BASE: &str = "/api/project/{name}/designs/{slug}/comments";
    Router::new()
        .route(BASE, get(list).post(create))
        .route(&format!("{BASE}/context"), post(context))
        .route(&format!("{BASE}/{{id}}"), patch(update).delete(remove))
        .route(&format!("{BASE}/{{id}}/replies"), post(reply))
        .route(&format!("{BASE}/{{id}}/replies/{{reply}}"), patch(update_reply).delete(delete_reply))
        .route("/api/project/{name}/designs/{slug}/shares/{id}/comments", axum::routing::delete(link_threads))
}
