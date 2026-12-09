//! `/s/<code>/comments…`: a reviewer's threads on the link, and their writes (TS
//! `design-share-guest-comments.ts` and `design-share-comments.service.ts`).
//!
//! A read needs no key (without one nothing is "mine"); `If-None-Match` is answered from the
//! ETag before the file is read. A write needs the reviewer's key and the cross-origin header
//! pair. The client's write budget is checked before the code is looked up, and the write is
//! counted against the client and the link before the body is read, so a stream of refused
//! writes still costs the sender.
use super::{
    model::*,
    notify,
    service::{self, Opts},
    store::{self, Stamp},
};
use crate::{
    api,
    design_share::{
        invalid_page_for,
        limits::{self, Read},
        links::{self, Resolved},
    },
    Server,
};
use axum::{
    body::Body,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub const GUEST_KEY_HEADER: &str = "x-ppm-guest-key";
pub const WRITE_MAX_BYTES: usize = 16 * 1024;
pub const INVALID_LINK_MESSAGE: &str = "This link is no longer valid";
const CLOSED: &str = "ELINKCLOSED";
const VERSION_CHANGED: &str = "version-changed";
const MAX_CACHED_DESIGNS: usize = 16;

fn common(mut r: Response) -> Response {
    for (k, v) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-robots-tag", "noindex, nofollow"),
        ("x-content-type-options", "nosniff"),
    ] {
        r.headers_mut().insert(HeaderName::from_static(k), HeaderValue::from_static(v));
    }
    r
}
fn json_error(status: u16, message: &str, code: Option<&str>) -> Response {
    let mut v = json!({"ok":false,"error":message});
    if let Some(c) = code {
        v["code"] = c.into();
    }
    (StatusCode::from_u16(status).unwrap(), Json(v)).into_response()
}
fn invalid_json() -> Response {
    json_error(404, INVALID_LINK_MESSAGE, None)
}
fn too_many_requests(wait_ms: i64) -> Response {
    let mut r = json_error(429, "Too many requests; wait a moment and try again", None);
    r.headers_mut().insert("retry-after", HeaderValue::from_str(&limits::retry_after(wait_ms)).unwrap());
    r
}

/// SHA-256 hex of a well-formed browser key, or `None`.
pub fn key_hash_of(key: Option<&str>) -> Option<String> {
    let key = key.filter(|k| k.len() == 43 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))?;
    Some(format!("{:x}", Sha256::digest(key.as_bytes())))
}
fn header_key(h: &HeaderMap) -> Option<String> {
    key_hash_of(h.get(GUEST_KEY_HEADER).and_then(|v| v.to_str().ok()))
}

/// A service refusal as the reviewer sees it. A link closed while the write waited answers as
/// a dead code does; a file the version does not have is the reviewer's mistake (400); anything
/// else is the server's fault and is answered without detail.
fn guest_fail(method: &str, r: Refusal, link_id: &str) -> Response {
    if !r.plain && r.code == CLOSED {
        return invalid_json();
    }
    if !r.plain && (400..500).contains(&r.status) {
        return json_error(r.status, &r.message, Some(r.code));
    }
    if r.plain && (r.status == 403 || r.status == 404) {
        log_warn!("design-share", "{method} link={link_id}: refused a file not in the shared version ({})", r.code);
        return json_error(400, "That page is not part of the shared version", Some("EBADFILE"));
    }
    log_info!("design-share", "{method} link={link_id}: {} (status {})", r.code, r.status);
    json_error(500, "Something went wrong; try again", None)
}

fn closed() -> Refusal {
    refuse(404, CLOSED, INVALID_LINK_MESSAGE)
}

/// Throws when the link `r` was read from no longer opens the way it did: deleted, revoked,
/// expired, given a new code, or its project removed. With a `version`, also when the link now
/// shows another snapshot (a re-pin), so a comment is never pinned to a version its page was
/// not showing. Synchronous, so it can run inside the design lock right before a write.
pub fn assert_open(s: &Server, r: &Resolved, version: Option<&str>) -> Result<(), Refusal> {
    let conn = crate::storage::open_known(&s.home, Some(s.db_id)).map_err(|e| refuse(500, "EFAIL", e.to_string()))?;
    let row = links::row_by_id(&conn, &r.id).map_err(|e| refuse(500, "EFAIL", e.to_string()))?;
    let open = row.as_ref().is_some_and(|row| {
        row.revoked_at.is_none()
            && row.expires_at.is_none_or(|t| t > limits::now_ms())
            && row.code_version == r.code_version
            && row.code_hash == r.code_hash
            && links::project_registered(&conn, &row.project_path)
    });
    let Some(row) = row.filter(|_| open) else { return Err(closed()) };
    if version.is_some_and(|v| row.snapshot_id != v) {
        return Err(refuse(409, VERSION_CHANGED, "This design was updated. Reload the page to comment on the new version."));
    }
    Ok(())
}

fn etag_of(s: &Server, stamp: &Stamp, r: &Resolved, key: Option<&str>) -> String {
    let parts = [
        s.design_comments.boot().to_owned(),
        stamp.revision.to_string(),
        stamp.mtime_ns.to_string(),
        stamp.size.to_string(),
        stamp.ino.to_string(),
        r.id.clone(),
        r.version.clone(),
        key.map_or("-".into(), |k| k[..16].to_owned()),
    ];
    let digest = Sha256::digest(parts.join("|").as_bytes());
    format!("\"{}\"", &URL_SAFE_NO_PAD.encode(digest)[..27])
}

async fn resolve(s: &Server, code: &str) -> Option<Resolved> {
    links::resolve(s.clone(), code.to_owned()).await
}

async fn get_comments(State(s): State<Server>, Path(code): Path<String>, headers: HeaderMap) -> Response {
    let hosts = crate::design_share::address::cached_forwarded_hosts(&s);
    let client = limits::client_key(&headers, &hosts);
    let wait = s.share_limits.take_read(Read::Api, &client);
    if wait > 0 {
        return too_many_requests(wait);
    }
    let Some(r) = resolve(&s, &code).await else { return common(invalid_json()) };
    let key = header_key(&headers);
    let if_none_match = headers.get("if-none-match").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let (server, resolved, key2) = (s.clone(), r.clone(), key.clone());
    let out = tokio::task::spawn_blocking(move || -> Result<Response, Refusal> {
        let stamp = store::stamp(&server, &resolved.project_path, &resolved.slug, &resolved.design_dir);
        let etag = etag_of(&server, &stamp, &resolved, key2.as_deref());
        if if_none_match.as_deref() == Some(etag.as_str()) {
            let mut r = StatusCode::NOT_MODIFIED.into_response();
            r.headers_mut().insert("etag", HeaderValue::from_str(&etag).unwrap());
            return Ok(r);
        }
        let hit = {
            let cache = server.design_comments.parsed().lock().unwrap();
            cache.iter().find(|(p, st, _)| *p == resolved.design_dir && *st == stamp).map(|(_, _, c)| c.clone())
        };
        // Read after the stat: a write landing in between makes the list newer than its ETag,
        // which only means the next poll sends it again.
        let comments = match hit {
            Some(c) => c,
            None => {
                let c = Arc::new(store::read_comments(&server, &resolved.design_dir)?);
                let mut cache = server.design_comments.parsed().lock().unwrap();
                cache.retain(|(p, _, _)| *p != resolved.design_dir);
                cache.push((resolved.design_dir.clone(), stamp, c.clone()));
                if cache.len() > MAX_CACHED_DESIGNS {
                    cache.remove(0);
                }
                c
            }
        };
        let link = LinkRef { id: &resolved.id, snapshot_id: &resolved.version };
        let threads = guest_threads(&comments, &link, key2.as_deref().unwrap_or(""));
        let mut r = (StatusCode::OK, api::ok(json!({"threads":threads,"versionId":resolved.version}))).into_response();
        r.headers_mut().insert("etag", HeaderValue::from_str(&etag).unwrap());
        Ok(r)
    })
    .await;
    common(match out {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => guest_fail("GET", e, &r.id),
        Err(_) => json_error(500, "Something went wrong; try again", None),
    })
}

type Run = Box<dyn FnOnce(Server, Resolved, String, Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Response, Refusal>> + Send>> + Send>;

async fn guest_write(s: Server, method: &str, code: String, headers: HeaderMap, body: Body, run: Run) -> Response {
    let content_type = headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
    if !content_type.starts_with("application/json") {
        return json_error(403, "Content-Type must be application/json", None);
    }
    if headers.get("x-ppm-request").and_then(|v| v.to_str().ok()) != Some("1") {
        return json_error(403, "Missing X-PPM-Request header", None);
    }
    let Some(key) = header_key(&headers) else { return json_error(400, "A reviewer key is needed", None) };
    let hosts = crate::design_share::address::cached_forwarded_hosts(&s);
    let client = limits::client_key(&headers, &hosts);
    // Write spacing is per reviewer, not per address: behind the supervisor every LAN reviewer
    // shares one address, and a reply sent right after a colleague's comment is not a flood.
    let writer = format!("{client}:{key}");
    let early = s.share_limits.check_client_write(&writer);
    if early > 0 {
        return too_many_requests(early);
    }
    let Some(r) = resolve(&s, &code).await else {
        // A code that opens nothing still costs a read, so guessing has a price.
        s.share_limits.take_read(Read::Api, &client);
        return invalid_json();
    };
    let retry = s.share_limits.take_write(&writer, &r.id);
    if retry > 0 {
        return too_many_requests(retry);
    }
    let bytes = match axum::body::to_bytes(body, WRITE_MAX_BYTES).await {
        Ok(b) => b,
        Err(_) => return json_error(413, "Request too large", None),
    };
    let text = String::from_utf8_lossy(&bytes);
    let parsed: Option<Value> = if text.trim().is_empty() { Some(json!({})) } else { serde_json::from_str(&text).ok() };
    let Some(body) = parsed.filter(Value::is_object) else {
        return json_error(400, "Expected a JSON object", None);
    };
    let link_id = r.id.clone();
    match run(s, r, key, body).await {
        Ok(r) => r,
        Err(e) => guest_fail(method, e, &link_id),
    }
}

fn opts(s: &Server, r: &Resolved, key: &str, name: Option<&Value>, version: Option<String>) -> Opts {
    let _ = s;
    let who = Guest { link_id: r.id.clone(), key_hash: key.to_owned() };
    let name = name.and_then(Value::as_str).map(str::to_owned);
    let (check, v) = (r.clone(), version.clone());
    Opts {
        actor: Some(Actor::Guest { who, name }),
        recheck: Some(Box::new(move |s: &Server| assert_open(s, &check, v.as_deref()))),
        source: version,
    }
}

fn link_ref(r: &Resolved) -> (String, String) {
    (r.id.clone(), r.version.clone())
}
fn view(c: &Comment, r: &Resolved, key: &str) -> Value {
    let (id, snap) = link_ref(r);
    guest_view(c, &LinkRef { id: &id, snapshot_id: &snap }, key)
}

/// Tell the owner, unless the link closed between the write and now: a revoked link's last
/// write is not news worth a notification, and a notification would carry its threads' text.
async fn notify_if_open(s: &Server, r: &Resolved, thread: &Comment, kind: &str, key: &str) {
    let entry = if kind == "comment" {
        thread.author.clone().map(|a| (a, thread.body.clone()))
    } else {
        thread.replies.iter().flatten().rev().find(|x| matches!(&x.author, Author::Guest { key_hash, link_id, .. } if key_hash == key && *link_id == r.id)).map(|x| (x.author.clone(), x.body.clone()))
    };
    let Some((Author::Guest { name, .. }, body)) = entry else { return };
    let (server, resolved) = (s.clone(), r.clone());
    let open = tokio::task::spawn_blocking(move || assert_open(&server, &resolved, None).is_ok()).await.unwrap_or(false);
    if !open {
        return;
    }
    let (project_path, slug) = (r.project_path.clone(), r.slug.clone());
    let project_name = api::db(s.clone(), move |c| {
        Ok(c.query_row("SELECT name FROM projects WHERE path=?1", [project_path], |x| x.get::<_, String>(0)).unwrap_or_default())
    })
    .await
    .unwrap_or_default();
    let title = design_title(&r.design_dir, &slug);
    s.design_comments.notifier().note(&notify::Write { link_id: &r.id, project_name: &project_name, slug: &slug, title: &title, name: &name, body: &body });
}

/// The design's title: `design.json`'s `title`, else the slug (TS reads the manifest).
fn design_title(dir: &std::path::Path, slug: &str) -> String {
    std::fs::read(dir.join("design.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["title"].as_str().map(|t| t.trim().to_owned()))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| slug.to_owned())
}

pub fn routes() -> Router<Server> {
    let miss = invalid_page_for;
    Router::new()
        .route(
            "/{code}/comments",
            get(get_comments)
                .post(|State(s): State<Server>, Path(code): Path<String>, req: Request| async move {
                    let (parts, body) = req.into_parts();
                    common(guest_write(s, "POST", code, parts.headers, body, Box::new(|s, r, key, body| Box::pin(async move {
                        let version = body.get("versionId").and_then(Value::as_str).unwrap_or("").to_owned();
                        let input = json!({"anchor":body.get("anchor"),"body":body.get("body")});
                        let o = opts(&s, &r, &key, body.get("name"), Some(version));
                        let created = service::add_comment(&s, &r.project_path, &r.slug, input, o).await?;
                        notify_if_open(&s, &r, &created, "comment", &key).await;
                        Ok((StatusCode::CREATED, api::ok(json!({"thread":view(&created,&r,&key)}))).into_response())
                    }))).await)
                })
                .fallback(miss),
        )
        .route(
            "/{code}/comments/{id}",
            patch(|State(s): State<Server>, Path((code, id)): Path<(String, String)>, req: Request| async move {
                let (parts, body) = req.into_parts();
                common(guest_write(s, "PATCH", code, parts.headers, body, Box::new(move |s, r, key, body| Box::pin(async move {
                    let o = opts(&s, &r, &key, None, None);
                    let mut patch = serde_json::Map::new();
                    if let Some(b) = body.get("body") {
                        patch.insert("body".into(), b.clone());
                    }
                    let updated = service::update_comment(&s, &r.project_path, &r.slug, &id, Value::Object(patch), o).await?;
                    Ok(api::ok(json!({"thread":view(&updated,&r,&key)})).into_response())
                }))).await)
            })
            .delete(|State(s): State<Server>, Path((code, id)): Path<(String, String)>, req: Request| async move {
                let (parts, body) = req.into_parts();
                common(guest_write(s, "DELETE", code, parts.headers, body, Box::new(move |s, r, key, _| Box::pin(async move {
                    let o = opts(&s, &r, &key, None, None);
                    service::delete_comment(&s, &r.project_path, &r.slug, &id, o).await?;
                    Ok(api::ok(json!({"deleted":id})).into_response())
                }))).await)
            })
            .fallback(miss),
        )
        .route(
            "/{code}/comments/{id}/replies",
            post(|State(s): State<Server>, Path((code, id)): Path<(String, String)>, req: Request| async move {
                let (parts, body) = req.into_parts();
                common(guest_write(s, "POST", code, parts.headers, body, Box::new(move |s, r, key, body| Box::pin(async move {
                    let o = opts(&s, &r, &key, body.get("name"), None);
                    let thread = service::add_reply(&s, &r.project_path, &r.slug, &id, json!({"body":body.get("body")}), o).await?;
                    notify_if_open(&s, &r, &thread, "reply", &key).await;
                    Ok((StatusCode::CREATED, api::ok(json!({"thread":view(&thread,&r,&key)}))).into_response())
                }))).await)
            })
            .fallback(miss),
        )
        .route(
            "/{code}/comments/{id}/replies/{reply}",
            patch(|State(s): State<Server>, Path((code, id, reply)): Path<(String, String, String)>, req: Request| async move {
                let (parts, body) = req.into_parts();
                common(guest_write(s, "PATCH", code, parts.headers, body, Box::new(move |s, r, key, body| Box::pin(async move {
                    let o = opts(&s, &r, &key, None, None);
                    let thread = service::update_reply(&s, &r.project_path, &r.slug, &id, &reply, json!({"body":body.get("body")}), o).await?;
                    Ok(api::ok(json!({"thread":view(&thread,&r,&key)})).into_response())
                }))).await)
            })
            .delete(|State(s): State<Server>, Path((code, id, reply)): Path<(String, String, String)>, req: Request| async move {
                let (parts, body) = req.into_parts();
                common(guest_write(s, "DELETE", code, parts.headers, body, Box::new(move |s, r, key, _| Box::pin(async move {
                    let o = opts(&s, &r, &key, None, None);
                    let thread = service::delete_reply(&s, &r.project_path, &r.slug, &id, &reply, o).await?;
                    Ok(api::ok(json!({"thread":view(&thread,&r,&key)})).into_response())
                }))).await)
            })
            .fallback(miss),
        )
}
