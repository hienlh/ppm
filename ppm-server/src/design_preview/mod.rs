pub(crate) mod canvas;
use crate::{
    api::{self, bad, Failure, Reply},
    files::{self, project::Project},
    Server,
};
use axum::{
    extract::{Path, Query, Request, State},
    http::{HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    io::Read,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
struct Cap {
    token: String,
    dir: PathBuf,
    slug: String,
    expires: u64,
    print: bool,
    canvas: bool,
    hard: u64,
    previous: Option<String>,
    next: Option<String>,
}
#[derive(Clone, Default)]
pub(crate) struct Tokens(Arc<Mutex<VecDeque<Cap>>>);
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn missing(msg: &str) -> Failure {
    Failure(StatusCode::NOT_FOUND, msg.into())
}
fn denied() -> Failure {
    Failure(StatusCode::FORBIDDEN, "Access denied".into())
}
pub(crate) fn slug_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s != "systems"
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
pub(crate) fn safe_entry(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    s.len() <= 200
        && (lower.ends_with(".html") || lower.ends_with(".htm"))
        && s.split('/').all(|v| {
            !v.is_empty()
                && !v.starts_with('.')
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}
pub(crate) async fn mint(State(s): State<Server>, Json(body): Json<Value>) -> Reply {
    let name = body["projectName"].as_str().unwrap_or_default();
    let slug = body["slug"].as_str().unwrap_or_default();
    let purpose = body["purpose"].as_str().unwrap_or_default();
    if name.is_empty()
        || !slug_ok(slug)
        || !matches!(purpose, "canvas" | "standalone" | "print")
        || ["token", "entry"]
            .iter()
            .any(|k| body.get(*k).is_some_and(|v| !v.is_string()))
    {
        return Err(bad(
            "projectName, a design slug and purpose (canvas, print or standalone) are required",
        ));
    }
    let state = s.clone();
    api::db(s,move|db|{
        let slug=body["slug"].as_str().unwrap();
        let name=body["projectName"].as_str().unwrap();
        let dir=PathBuf::from(api::project_path(db,name).map_err(|_|missing("Project not found"))?).join("designs").join(slug);
        let project=Project::open(dir.clone(),&state.home,slug,state.protected.clone()).map_err(|_|missing(&format!("Design not found: {slug}")))?.confined();
        let manifest=project.file("design.json").ok().and_then(|file|serde_json::from_reader::<_,Value>(file.take(256*1024)).ok()).unwrap_or(Value::Null);
        let entry=manifest["entry"].as_str().filter(|e|safe_entry(e)).unwrap_or("index.html");
        let selected=body["entry"].as_str().unwrap_or(entry);
        if selected!=entry && !(safe_entry(selected) && manifest["variants"].as_array().is_some_and(|vs|vs.iter().any(|v|v["file"]==selected)) && project.file(selected).is_ok()){
            return Err(missing("That page is not a variant of this design"));
        }
        let (cap,rotated)=state.design_previews.issue_at(dir,slug,body["purpose"].as_str().unwrap(),body["token"].as_str(),now())?;
        Ok(api::ok(json!({"url":format!("/api/design-preview/content/{}/{slug}/{selected}",cap.token),"token":cap.token,"expiresAt":cap.expires,"rotated":rotated})))
    }).await
}
fn expired(asset: &str, nonce: Option<&String>) -> Response {
    let lower = asset.to_ascii_lowercase();
    if !lower.ends_with(".html") && !lower.ends_with(".htm") {
        return missing("Preview expired; reopen the design").into_response();
    }
    let nonce = nonce.filter(|n| {
        (16..=64).contains(&n.len())
            && n.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    });
    let nonce = json!(nonce);
    let html = format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Preview expired</title><script>try{{parent.postMessage({{"ppm":"design-bridge","v":1,"nonce":{nonce},"type":"expired"}},"*")}}catch(e){{}}</script><style>body{{font:14px system-ui,sans-serif;color:#666;display:grid;place-items:center;height:100vh;margin:0}}</style></head><body><p>This preview has expired. Reopening the design refreshes it.</p></body></html>"#
    );
    (StatusCode::NOT_FOUND,[("content-security-policy","sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'"),("cache-control","no-store"),("referrer-policy","no-referrer"),("x-content-type-options","nosniff")],Html(html)).into_response()
}
pub(crate) fn policy(source: &str, print: bool) -> String {
    let own = format!("https://{source} http://{source}");
    let cdns="https://cdn.tailwindcss.com https://cdn.jsdelivr.net https://unpkg.com https://fonts.googleapis.com https://fonts.gstatic.com";
    let modals = if print { " allow-modals" } else { "" };
    format!("sandbox allow-scripts{modals}; default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' {own} {cdns}; style-src 'unsafe-inline' {own} {cdns}; font-src {own} data: {cdns}; img-src {own} data: blob: {cdns}; media-src {own} blob:; connect-src {own}; base-uri 'none'; form-action 'none'; frame-ancestors 'self'; object-src 'none'")
}
pub(crate) async fn content(
    State(s): State<Server>,
    Path((token, asset)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    req: Request,
) -> Response {
    let cap = s.design_previews.resolve_at(&token, now());
    let mut res = match cap {
        None => expired(&asset, q.get("n")),
        Some(cap) => serve(s, cap, asset, q.get("n").cloned(), req)
            .await
            .unwrap_or_else(IntoResponse::into_response),
    };
    res.headers_mut().insert(
        "access-control-allow-origin",
        HeaderValue::from_static("null"),
    );
    res
}
async fn serve(
    s: Server,
    cap: Cap,
    asset: String,
    nonce: Option<String>,
    req: Request,
) -> Result<Response, Failure> {
    let host = req
        .headers()
        .get("host")
        .and_then(|v| v.to_str().ok())
        .filter(|h| {
            regex::Regex::new(r"(?i)^(?:[a-z0-9.-]+|\[[a-f0-9:]+\])(?::\d{1,5})?$")
                .unwrap()
                .is_match(h)
        })
        .unwrap_or("localhost");
    let csp = policy(
        &format!("{host}/api/design-preview/content/{}/", cap.token),
        cap.print,
    );
    let designs = cap.dir.parent().ok_or_else(denied)?;
    let (base, rel) = if asset == "tokens.css" {
        (designs.to_owned(), asset.as_str())
    } else if let Some(alias) = asset.strip_prefix("systems/") {
        let (id, tail) = alias.split_once('/').ok_or_else(denied)?;
        if !slug_ok(id)
            || tail
                .split('/')
                .any(|part| part.is_empty() || part.starts_with('.'))
        {
            return Err(denied());
        }
        if id == "default" {
            (designs.to_owned(), tail)
        } else {
            (designs.join("systems").join(id), tail)
        }
    } else {
        (
            cap.dir.clone(),
            asset
                .strip_prefix(&format!("{}/", cap.slug))
                .ok_or_else(denied)?,
        )
    };
    if rel.starts_with('/')
        || rel.contains(['\\', ':', '\0'])
        || !files::preview::allowed(FsPath::new(rel))
    {
        return Err(denied());
    }
    let name = rel.to_owned();
    let (file, ext, slides, root) = tokio::task::spawn_blocking(move || {
        let root =
            Project::open(cap.dir.clone(), &s.home, &cap.slug, s.protected.clone())?.confined();
        let asset_root = Project::open(base.clone(), &s.home, &name, s.protected)?.confined();
        let file = asset_root.file(&name)?;
        let real = crate::platform::fd_real_path(&file).map_err(|_| denied())?;
        let base_dir = asset_root.directory("").map_err(|_| denied())?;
        let base_real = crate::platform::fd_real_path(&base_dir).map_err(|_| denied())?;
        if !files::preview::allowed(real.strip_prefix(&base_real).map_err(|_| denied())?) {
            return Err(denied());
        }
        let slides = cap.print
            && root
                .file("design.json")
                .ok()
                .and_then(|file| serde_json::from_reader::<_, Value>(file.take(256 * 1024)).ok())
                .is_some_and(|m| m["kind"] == "slides");
        Ok((
            file,
            real.extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase(),
            slides,
            root,
        ))
    })
    .await
    .map_err(|_| missing("Preview asset not found"))?
    .map_err(|e: Failure| {
        if e.0 == StatusCode::FORBIDDEN {
            denied()
        } else {
            missing("Preview asset not found")
        }
    })?;
    let mut res = if matches!(ext.as_str(), "html" | "htm" | "css") {
        let bytes = tokio::task::spawn_blocking(move || {
            let mut buf = Vec::new();
            file.take(64 * 1024 * 1024 + 1)
                .read_to_end(&mut buf)
                .map(|_| buf)
        })
        .await
        .map_err(|_| missing("Preview asset not found"))?
        .map_err(|_| missing("Preview asset not found"))?;
        if bytes.len() > 64 * 1024 * 1024 {
            return Err(Failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "File too large to preview".into(),
            ));
        }
        let text = String::from_utf8_lossy(bytes.strip_prefix(&[239, 187, 191]).unwrap_or(&bytes));
        let gen = format!("{:x}", Sha256::digest(text.as_bytes()));
        let mut r = if ext == "css" {
            ([("content-type", "text/css; charset=utf-8")], bytes).into_response()
        } else if cap.canvas {
            let nonce = nonce
                .as_deref()
                .filter(|s| {
                    (16..=64).contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                })
                .unwrap_or("");
            let (html, instrumented) = canvas::render(
                &text,
                std::str::from_utf8(&bytes).is_ok(),
                nonce,
                &gen[..16],
                rel,
                Some(&root),
            );
            (
                [("x-ppm-instrumented", if instrumented { "1" } else { "0" })],
                Html(html),
            )
                .into_response()
        } else {
            (
                [("x-ppm-instrumented", "0")],
                Html(if cap.print {
                    print_page(text.into_owned(), slides)
                } else {
                    text.into_owned()
                }),
            )
                .into_response()
        };
        r.headers_mut()
            .insert("x-ppm-gen", HeaderValue::from_str(&gen[..16]).unwrap());
        r
    } else {
        files::raw_response(file, rel, false, req).await?
    };
    for (k, v) in [
        ("content-security-policy", csp.as_str()),
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
    ] {
        res.headers_mut()
            .insert(k, HeaderValue::from_str(v).map_err(|_| denied())?);
    }
    Ok(res)
}

fn print_page(mut html: String, slides: bool) -> String {
    let layout = if slides {
        include_str!("print-slides.css")
    } else {
        "@page{margin:12mm}"
    };
    let injection = format!(
        r#"<style data-ppm-print="1">{layout}{}</style><script data-ppm-print="1">{}</script>"#,
        include_str!("print.css"),
        include_str!("print.js")
    );
    let at = crate::files::preview::head_offset(&html);
    html.insert_str(at, &injection);
    html
}

impl Tokens {
    /// A canvas-purpose token: pages come back with the design bridge, so a headless browser can
    /// ask them to run the canvas self-check.
    pub(crate) fn mint_canvas(&self, dir: PathBuf, slug: &str) -> Result<String, Failure> {
        let (cap, _) = self.issue_at(dir, slug, "canvas", None, now())?;
        Ok(cap.token)
    }
    /// Ends a token early (a check that is over has no use for its 30 minutes).
    pub(crate) fn revoke(&self, token: &str) {
        self.0.lock().unwrap().retain(|c| c.token != token);
    }
    pub(crate) fn mint_standalone(&self, dir: PathBuf, slug: &str) -> Result<String, Failure> {
        let (cap, _) = self.issue_at(dir, slug, "standalone", None, now())?;
        Ok(cap.token)
    }
    fn issue_at(
        &self,
        dir: PathBuf,
        slug: &str,
        purpose: &str,
        token: Option<&str>,
        at: u64,
    ) -> Result<(Cap, bool), Failure> {
        let canvas = purpose == "canvas";
        let ttl = if canvas { 1800000 } else { 600000 };
        let mut tokens = self.0.lock().unwrap();
        tokens.retain(|c| c.expires > at);
        let mut previous = None;
        if let Some(token) = token {
            if !canvas {
                return Err(bad("Only a canvas preview can be refreshed"));
            }
            let cur = tokens
                .iter_mut()
                .find(|c| c.token == token)
                .ok_or_else(|| missing("Preview expired; mint a new one"))?;
            if !cur.canvas || cur.dir != dir {
                return Err(Failure(
                    StatusCode::FORBIDDEN,
                    "This token belongs to another preview".into(),
                ));
            }
            cur.expires = (at + ttl).min(cur.hard);
            let keep = cur.hard > at + 3600000;
            let old = cur.clone();
            if let Some(p) = tokens
                .iter_mut()
                .find(|c| Some(&c.token) == old.previous.as_ref())
            {
                p.expires = (at + ttl).min(p.hard);
            }
            if keep {
                return Ok((old, false));
            }
            if let Some(next) = tokens
                .iter_mut()
                .find(|c| Some(&c.token) == old.next.as_ref())
            {
                next.expires = (at + ttl).min(next.hard);
                return Ok((next.clone(), true));
            }
            previous = Some(token.to_owned());
        }
        let cap = Cap {
            token: uuid::Uuid::new_v4().to_string(),
            dir,
            slug: slug.into(),
            expires: at + ttl,
            hard: at + if canvas { 28800000 } else { ttl },
            print: purpose == "print",
            canvas,
            previous: previous.clone(),
            next: None,
        };
        if let Some(old) = tokens
            .iter_mut()
            .find(|c| Some(&c.token) == previous.as_ref())
        {
            old.next = Some(cap.token.clone());
        }
        if tokens.len() >= 128 {
            if let Some(i) = tokens
                .iter()
                .position(|c| Some(&c.token) != previous.as_ref())
            {
                tokens.remove(i);
            }
        }
        tokens.push_back(cap.clone());
        Ok((cap, previous.is_some()))
    }
    fn resolve_at(&self, token: &str, at: u64) -> Option<Cap> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|c| c.token == token && at < c.expires && at < c.hard)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_revoked_token_stops_serving_at_once() {
        let store = Tokens::default();
        let token = store.mint_canvas(PathBuf::from("/designs/sample"), "sample").ok().unwrap();
        assert!(store.resolve_at(&token, now()).is_some());
        store.revoke(&token);
        assert!(store.resolve_at(&token, now()).is_none());
    }

    #[test]
    fn canvas_rotates_and_old_token_expires_at_hard_cap() {
        const MINUTE: u64 = 60000;
        let store = Tokens::default();
        let issue = |token, at| {
            store.issue_at(
                PathBuf::from("/designs/sample"),
                "sample",
                "canvas",
                token,
                at,
            )
        };
        let (original, _) = issue(None, 0).ok().unwrap();
        let old = original.token.as_str();
        for minute in (20..420).step_by(20) {
            let (cap, rotated) = issue(Some(old), minute * MINUTE).ok().unwrap();
            assert!(!rotated);
            assert_eq!(cap.token, old);
        }
        let (next, rotated) = issue(Some(old), 420 * MINUTE).ok().unwrap();
        assert!(rotated);
        assert_ne!(old, next.token);
        assert_eq!(
            issue(Some(old), 421 * MINUTE).ok().unwrap().0.token,
            next.token
        );
        for minute in [440, 460, 479] {
            assert!(issue(Some(&next.token), minute * MINUTE).is_ok());
        }
        assert!(store.resolve_at(old, 480 * MINUTE - 1).is_some());
        assert!(store.resolve_at(old, 480 * MINUTE).is_none());
        assert!(matches!(
            issue(Some(old), 480 * MINUTE),
            Err(Failure(StatusCode::NOT_FOUND, _))
        ));
        assert!(store.resolve_at(&next.token, 481 * MINUTE).is_some());
    }
}
