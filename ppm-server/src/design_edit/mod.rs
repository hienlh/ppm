//! What the design canvas writes back and what leaves a design: a move or resize (`style`), its
//! `undo`, the `tweaks` panel, and the HTML and ZIP exports. TS `design-style.ts`,
//! `design-undo.ts`, `design-tweaks.ts`, `design-export.ts` and the services under them.
mod css_root;
mod export_assets;
mod export_inline;
mod inline_style;
mod journal;
mod source;
mod style;
mod style_sources;
mod tweak_model;
mod tweak_plan;
mod tweaks;
mod undo;

use crate::{
    api::{self, Failure},
    design_comments::model::{refuse, Refusal},
    design_crud::json::{self as js, J},
    design_share::{
        limits::{Rule, Window},
        snapshots::{self, Tree},
    },
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

/// A refusal, with the `data` a conflict carries so the canvas can tell why.
pub(super) struct Fail {
    pub refusal: Refusal,
    pub data: Option<Value>,
}
impl From<Refusal> for Fail {
    fn from(refusal: Refusal) -> Self {
        Fail { refusal, data: None }
    }
}
pub(super) type Res<T> = Result<T, Fail>;

pub(super) fn conflict(code: &'static str, message: impl Into<String>, data: Value) -> Fail {
    Fail { refusal: refuse(409, code, message), data: Some(data) }
}
pub(super) fn refusal_of(f: Failure) -> Refusal {
    refuse(f.0.as_u16(), "EFAIL", f.1)
}

fn answer(f: Fail) -> Response {
    let r = f.refusal;
    if r.status >= 500 {
        eprintln!("[design] {}: {}", r.code, r.message);
    }
    let status = StatusCode::from_u16(r.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut body = json!({"ok": false, "error": r.message});
    if let Some(data) = f.data {
        body["data"] = data;
    }
    (status, Json(body)).into_response()
}
fn expected_object() -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": "Expected a JSON object"}))).into_response()
}
/// The request's JSON body when it is an object, as JavaScript would read it.
pub(super) fn body_object(b: &Bytes) -> Option<Vec<(String, J)>> {
    match js::parse(std::str::from_utf8(b).ok()?)? {
        J::Obj(o) => Some(o),
        _ => None,
    }
}
pub(super) fn field<'a>(o: &'a [(String, J)], key: &str) -> Option<&'a J> {
    o.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

pub(super) async fn project(s: &Server, name: String) -> Result<String, Failure> {
    api::db(s.clone(), move |c| api::project_path(c, &name)).await
}

/// How often the canvas may write into one design: one write per 500 ms and 30 a minute.
pub(super) fn take_write(project: &str, slug: &str) -> Res<()> {
    static W: OnceLock<Mutex<Window>> = OnceLock::new();
    let w = W.get_or_init(|| Mutex::new(Window::new(Rule { window_ms: 60_000, max: 30, min_interval_ms: 500, granularity_ms: 0 })));
    let now = jiff::Timestamp::now().as_millisecond();
    match w.lock().unwrap().take_why(&journal::key(project, slug), now) {
        None => Ok(()),
        Some("interval") => Err(refuse(429, "rate-limited", "Too many canvas edits at once; wait a moment and try again").into()),
        Some(_) => Err(refuse(429, "rate-limited", "At most 30 canvas edits a minute; wait a moment and try again").into()),
    }
}

/// The design's folder under the lock, with an interrupted restore finished first.
pub(super) fn open_design(s: &Server, project: &str, slug: &str) -> Res<std::path::PathBuf> {
    let dir = crate::design_comments::resolve_design_dir(s, project, slug)?;
    let root = snapshots::root(s, project, slug).map_err(refusal_of)?;
    crate::design_share::restore::recover(&root).map_err(refusal_of)?;
    Ok(dir)
}

/// The `before-edit` snapshot taken just before a canvas write.
pub(super) fn snapshot_before_edit(s: &Server, db: &rusqlite::Connection, project: &str, name: &str, slug: &str) -> Res<()> {
    let root = snapshots::root(s, project, slug).map_err(refusal_of)?;
    let tree = Tree::read(&root).map_err(refusal_of)?;
    snapshots::take(db, project, slug, &root, &tree, "before-edit", None).map_err(refusal_of)?;
    let _ = s.events.send(json!({"type": "design:history_changed", "projectName": name, "slug": slug}).to_string());
    Ok(())
}

/// Runs `work` on a design: project, then the design's lock, then a database connection.
pub(super) async fn with_design<T: Send + 'static>(
    s: &Server,
    name: &str,
    slug: &str,
    work: impl FnOnce(&Server, &mut rusqlite::Connection, &str) -> Res<T> + Send + 'static,
) -> Result<Res<T>, Failure> {
    let path = project(s, name.to_owned()).await?;
    let _held = s.design_comments.lock(&path, slug).await;
    let state = s.clone();
    api::db(s.clone(), move |db| Ok(work(&state, db, &path))).await
}

macro_rules! scope {
    ($s:ident, $name:ident) => {
        match project(&$s, $name.clone()).await {
            Ok(p) => p,
            Err(f) => return f.into_response(),
        }
    };
}

async fn style_route(State(s): State<Server>, Path((name, slug)): Path<(String, String)>, body: Bytes) -> Response {
    let _ = scope!(s, name);
    let Some(input) = body_object(&body) else { return expected_object() };
    match style::commit(&s, &name, &slug, input).await {
        Ok(v) => api::ok(v).into_response(),
        Err(f) => answer(f),
    }
}
async fn undo_route(State(s): State<Server>, Path((name, slug)): Path<(String, String)>, body: Bytes) -> Response {
    let _ = scope!(s, name);
    let Some(input) = body_object(&body) else { return expected_object() };
    match undo::undo(&s, &name, &slug, field(&input, "undoId").cloned()).await {
        Ok(v) => api::ok(v).into_response(),
        Err(f) => answer(f),
    }
}
/// A method the route does not take: Hono answers 404, except that a GET falls through to the app shell.
async fn tweaks_get(State(s): State<Server>, Path((name, slug)): Path<(String, String)>) -> Response {
    let _ = scope!(s, name);
    match tweaks::read(&s, &name, &slug).await {
        Ok(v) => api::ok(v).into_response(),
        Err(f) => answer(f),
    }
}
async fn tweaks_post(State(s): State<Server>, Path((name, slug)): Path<(String, String)>, body: Bytes) -> Response {
    let _ = scope!(s, name);
    let Some(input) = body_object(&body) else { return expected_object() };
    match tweaks::commit(&s, &name, &slug, input).await {
        Ok(v) => api::ok(v).into_response(),
        Err(f) => answer(f),
    }
}
async fn not_found(method: axum::http::Method, uri: axum::http::Uri, headers: axum::http::HeaderMap) -> Response {
    if method == axum::http::Method::GET {
        return crate::app_shell(uri, headers).await;
    }
    (StatusCode::NOT_FOUND, [("content-type", "text/plain; charset=UTF-8")], "404 Not Found").into_response()
}

/// `encodeURIComponent`: everything but `A-Za-z0-9 - _ . ! ~ * ' ( )`.
fn encode_uri_component(text: &str) -> String {
    use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
    const KEEP: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');
    utf8_percent_encode(text, KEEP).to_string()
}

/// As many warnings as fit a proxy's header budget, as URI-encoded JSON.
fn warning_header(warnings: &[String]) -> String {
    const MAX: usize = 3000;
    let mut listed: Vec<String> = Vec::new();
    let mut value = encode_uri_component("[]");
    for w in warnings {
        let mut units = 0;
        let cut: String = w
            .chars()
            .take_while(|c| {
                units += c.len_utf16();
                units <= 200
            })
            .collect();
        listed.push(cut);
        let next = encode_uri_component(&serde_json::to_string(&listed).unwrap_or_else(|_| "[]".into()));
        if next.len() > MAX {
            break;
        }
        value = next;
    }
    value
}

fn download(filename: &str, body: axum::body::Body) -> axum::http::response::Builder {
    let _ = body;
    Response::builder()
        .header("Content-Type", "application/octet-stream")
        .header("Content-Disposition", format!("attachment; filename=\"{filename}\""))
        .header("X-Content-Type-Options", "nosniff")
        .header("Cache-Control", "no-store")
}

async fn export_zip(State(s): State<Server>, Path((name, slug)): Path<(String, String)>) -> Response {
    let path = scope!(s, name);
    let state = s.clone();
    let listed = tokio::task::spawn_blocking({
        let slug = slug.clone();
        move || export_assets::list_zip_entries(&state, &path, &slug)
    })
    .await;
    match listed {
        Ok(Ok(entries)) => download(&format!("{slug}.zip"), axum::body::Body::empty())
            .body(export_assets::zip_body(entries, slug))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Ok(Err(r)) => answer(r.into()),
        Err(_) => answer(refuse(500, "EFAIL", "export failed").into()),
    }
}

const ENTRY_BAD: &str = "Invalid entry: expected an .html file inside the design";

/// Which page `export/html?entry=` may export: a small character set, no `..`, no hidden segment.
fn validate_export_entry(raw: &str) -> Result<&str, Refusal> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"^[A-Za-z0-9._/-]{1,200}\.html?$").unwrap());
    if !re.is_match(raw) || raw.split('/').any(|seg| seg.is_empty() || seg.starts_with('.')) {
        return Err(refuse(400, "EBADENTRY", ENTRY_BAD));
    }
    Ok(raw)
}

fn export_html_blocking(s: &Server, project: &str, slug: &str, entry: Option<String>) -> Result<(String, Vec<String>, String), Refusal> {
    let dir = crate::design_comments::resolve_design_dir(s, project, slug)?;
    let design = crate::design_crud::store::get(&dir, slug)?;
    let Some(designs) = crate::design_crud::store::designs_root(s, project, false)? else {
        return Err(refuse(404, "ENOENT", "Design not found"));
    };
    let fallback = design.get("entry").and_then(Value::as_str).unwrap_or("index.html").to_owned();
    let raw = entry.unwrap_or(fallback);
    let rel = validate_export_entry(&raw)?.to_owned();
    let reader = export_assets::Reader { s, dir: &dir, designs: &designs };
    let (html, warnings) = export_inline::build_standalone(&rel, &reader, export_inline::ASSET_LIMIT, export_inline::TOTAL_LIMIT)?;
    let base = rel.rsplit('/').next().unwrap_or(&rel);
    let page = base.strip_suffix(".html").or_else(|| base.strip_suffix(".htm")).unwrap_or(base);
    let filename = if page == "index" { format!("{slug}.html") } else { format!("{slug}-{page}.html") };
    Ok((html, warnings, filename))
}

async fn export_html(State(s): State<Server>, Path((name, slug)): Path<(String, String)>, uri: axum::http::Uri) -> Response {
    let path = scope!(s, name);
    let entry = uri.query().and_then(|q| url::form_urlencoded::parse(q.as_bytes()).find(|(k, _)| k == "entry").map(|(_, v)| v.into_owned()));
    let state = s.clone();
    let built = tokio::task::spawn_blocking({
        let slug = slug.clone();
        move || export_html_blocking(&state, &path, &slug, entry)
    })
    .await;
    match built {
        Ok(Ok((html, warnings, filename))) => download(&filename, axum::body::Body::empty())
            .header("X-PPM-Export-Warnings", warnings.len().to_string())
            .header("X-PPM-Export-Warning-List", warning_header(&warnings))
            .body(axum::body::Body::from(html))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Ok(Err(r)) => answer(r.into()),
        Err(_) => answer(refuse(500, "EFAIL", "export failed").into()),
    }
}

pub fn routes() -> Router<Server> {
    const BASE: &str = "/api/project/{name}/designs/{slug}";
    Router::new()
        .route(&format!("{BASE}/export/zip"), get(export_zip).fallback(not_found))
        .route(&format!("{BASE}/export/html"), get(export_html).fallback(not_found))
        .route(&format!("{BASE}/style"), post(style_route).fallback(not_found))
        .route(&format!("{BASE}/undo"), post(undo_route).fallback(not_found))
        .route(&format!("{BASE}/tweaks"), get(tweaks_get).post(tweaks_post).fallback(not_found))
}
