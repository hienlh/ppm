use super::*;
use axum::response::{IntoResponse, Response};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::File,
    io::Read,
    path::Path as FsPath,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const PREFIX: &str = "/api/html-preview/content";
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'!')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*');
#[derive(Clone, Default)]
pub(crate) struct Sessions(Arc<Mutex<VecDeque<(String, PathBuf, Instant)>>>);

fn denied() -> Failure {
    Failure(StatusCode::FORBIDDEN, "Access denied".into())
}
pub(crate) fn allowed(path: &FsPath) -> bool {
    !path
        .components()
        .any(|p| p.as_os_str().to_string_lossy().starts_with('.'))
        && matches!(
            path.extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str(),
            "html"
                | "htm"
                | "css"
                | "js"
                | "mjs"
                | "json"
                | "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "avif"
                | "svg"
                | "ico"
                | "mp4"
                | "webm"
                | "mov"
                | "mp3"
                | "wav"
                | "ogg"
                | "m4a"
                | "woff"
                | "woff2"
                | "ttf"
                | "otf"
                | "vtt"
        )
}
/// Whether serving `dir`'s files to anyone holding a preview link would expose far more than the page: the home folder,
/// one of its ancestors, or a filesystem root. The link needs no login, so previewing `~/index.html` used to make every
/// file under `~` with an allowed extension readable for an hour by whoever had it.
fn scope_too_wide(dir: &FsPath, home: Option<&FsPath>) -> bool {
    dir.parent().is_none() || home.is_some_and(|h| h.starts_with(dir))
}
fn html(path: &FsPath) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("html") || s.eq_ignore_ascii_case("htm"))
}
pub(crate) async fn issue(
    State(s): State<Server>,
    payload: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Reply {
    let invalid = || bad("filePath and optional projectName are required");
    let Json(v) = payload.map_err(|_| invalid())?;
    let name = v["filePath"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(invalid)?
        .to_owned();
    let project = v
        .get("projectName")
        .map(|v| v.as_str().map(str::to_owned).ok_or_else(invalid))
        .transpose()?;
    let storage = s.clone();
    api::db(s, move |db| {
        let system_file = FsPath::new(&name).is_absolute() || name.starts_with('~');
        let file = if system_file {
            let path = system::resolve(&name)?;
            Project::system(&storage.home, storage.protected.clone())?.file(&path.to_string_lossy())
        } else {
            let project =
                project.ok_or_else(|| bad("projectName is required for relative paths"))?;
            if project == "__assistant__" {
                return Err(bad("Cannot preview this file"));
            }
            let path =
                api::project_path(db, &project).map_err(|_| bad("Cannot preview this file"))?;
            Project::open(
                path.into(),
                &storage.home,
                &project,
                storage.protected.clone(),
            )?
            .confined()
            .file(&name)
        }
        .map_err(|e| {
            if e.0 == StatusCode::FORBIDDEN {
                denied()
            } else {
                Failure(e.0, "Cannot preview this file".into())
            }
        })?;
        let path = crate::platform::fd_real_path(&file).map_err(|_| denied())?;
        let leaf = path
            .file_name()
            .and_then(|x| x.to_str())
            .ok_or_else(denied)?;
        let submitted = FsPath::new(&name).file_name().ok_or_else(denied)?;
        if !allowed(FsPath::new(leaf)) || !allowed(FsPath::new(submitted)) {
            return Err(denied());
        }
        if !html(&path) {
            return Err(bad("Preview requires an HTML file"));
        }
        let token: String = db.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
        let mut sessions = storage
            .previews
            .0
            .lock()
            .map_err(|_| bad("Preview unavailable"))?;
        let now = Instant::now();
        sessions.retain(|(_, _, expiry)| *expiry > now);
        if sessions.len() >= 128 {
            sessions.pop_front();
        }
        let root = path.parent().ok_or_else(denied)?.to_owned();
        if system_file {
            let home = crate::platform::user_home_dir().and_then(|h| std::fs::canonicalize(h).ok());
            // Both in the same spelling (on Windows, `\\?\` verbatim paths).
            let scope = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
            if scope_too_wide(&scope, home.as_deref()) {
                return Err(bad("Move this page into a folder of its own, or into a project, to preview it"));
            }
        }
        sessions.push_back((token.clone(), root, now + Duration::from_secs(3600)));
        Ok(api::ok(
            json!({"url":format!("{PREFIX}/{token}/{}",utf8_percent_encode(leaf, COMPONENT))}),
        ))
    })
    .await
}

fn bridged(mut f: &File, name: &str, nonce: &str) -> Result<Option<String>, Failure> {
    if f.metadata().map_err(|_| denied())?.len() > 32 * 1024 * 1024 {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    (&mut f)
        .take(32 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| denied())?;
    if bytes.len() > 32 * 1024 * 1024
        || bytes.starts_with(&[255, 254])
        || bytes.starts_with(&[254, 255])
    {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(bytes.strip_prefix(&[239, 187, 191]).unwrap_or(&bytes));
    let gen = format!("{:x}", Sha256::digest(text.as_bytes()));
    let escaped = name
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let script = include_str!("../../assets/html-preview-bridge.js");
    let at = head_offset(&text);
    Ok(Some(format!("{}<script data-ppm-bridge=\"1\" data-nonce=\"{nonce}\" data-gen=\"{}\" data-css-gens=\"{{}}\" data-file=\"{escaped}\" data-instrumented=\"0\">{script}</script>{}", &text[..at],&gen[..16],&text[at..])))
}
pub(crate) async fn content(
    State(s): State<Server>,
    Path((token, asset)): Path<(String, String)>,
    Query(q): Query<Params>,
    req: axum::extract::Request,
) -> Result<Response, Failure> {
    let root = s
        .previews
        .0
        .lock()
        .map_err(|_| denied())?
        .iter()
        .find(|(t, _, exp)| t == &token && *exp > Instant::now())
        .map(|(_, p, _)| p.clone())
        .ok_or_else(|| {
            Failure(
                StatusCode::NOT_FOUND,
                "Preview expired; refresh to reopen".into(),
            )
        })?;
    let path = FsPath::new(&asset);
    if path.is_absolute() || asset.contains(['\\', '\0', ':']) || !allowed(path) {
        return Err(denied());
    }
    let host = req
        .headers()
        .get("host")
        .and_then(|v| v.to_str().ok())
        .filter(|s| {
            regex::Regex::new(r"(?i)^(?:[a-z0-9.-]+|\[[a-f0-9:]+\])(?::\d{1,5})?$")
                .unwrap()
                .is_match(s)
        })
        .unwrap_or("localhost")
        .to_owned();
    let nonce = q
        .get("n")
        .filter(|n| {
            (16..=64).contains(&n.len())
                && n.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        })
        .cloned()
        .unwrap_or_default();
    let (file, real, page) = tokio::task::spawn_blocking(move || {
        let project = Project::open(root.clone(), &s.home, "preview", s.protected)?.confined();
        let file = project.file(&asset).map_err(|e| {
            if e.0 == StatusCode::FORBIDDEN {
                denied()
            } else {
                Failure(StatusCode::NOT_FOUND, "Preview asset not found".into())
            }
        })?;
        let real = crate::platform::fd_real_path(&file).map_err(|_| denied())?;
        let root_dir = project.directory("").map_err(|_| denied())?;
        let root_real = crate::platform::fd_real_path(&root_dir).map_err(|_| denied())?;
        let relative = real.strip_prefix(&root_real).map_err(|_| denied())?;
        if !allowed(relative) {
            return Err(denied());
        }
        let page = if html(&real) {
            bridged(&file, &relative.to_string_lossy(), &nonce)?
        } else {
            None
        };
        Ok((file, real, page))
    })
    .await
    .map_err(|_| denied())??;
    let mut response = if let Some(body) = page {
        axum::response::Html(body).into_response()
    } else {
        super::raw_response(file, &real.to_string_lossy(), false, req).await?
    };
    let own = format!("https://{host}{PREFIX}/{token}/ http://{host}{PREFIX}/{token}/");
    let cdns="https://cdn.tailwindcss.com https://cdn.jsdelivr.net https://unpkg.com https://fonts.googleapis.com https://fonts.gstatic.com";
    let policy=format!("sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' {own} {cdns}; style-src 'unsafe-inline' {own} {cdns}; font-src {own} data: {cdns}; img-src {own} data: blob: {cdns}; media-src {own} blob:; connect-src {own}; base-uri 'none'; form-action 'none'; frame-ancestors 'self'; object-src 'none'");
    for (key, value) in [
        ("content-security-policy", policy.as_str()),
        ("referrer-policy", "no-referrer"),
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("access-control-allow-origin", "*"),
    ] {
        response
            .headers_mut()
            .insert(key, value.parse().map_err(|_| denied())?);
    }
    Ok(response)
}

pub(crate) fn head_offset(text:&str)->usize {
    [
        r#"(?is)<head(?:\s+(?:"[^"]*"|'[^']*'|[^'">])*)?>"#,
        r#"(?is)<html(?:\s+(?:"[^"]*"|'[^']*'|[^'">])*)?>"#,
        r"(?is)^\s*<!doctype[^>]*>",
    ]
    .iter()
    .skip(if text.encode_utf16().count() > 5 * 1024 * 1024 {
        2
    } else {
        0
    })
    .find_map(|r| regex::Regex::new(r).unwrap().find(text).map(|m| m.end()))
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    /// A preview link opens its page's folder to anyone holding it: never the home folder, above it, or a root.
    #[test]
    fn a_preview_never_scopes_the_home_folder_its_ancestors_or_a_root() {
        let home = std::path::PathBuf::from("/home/u");
        assert!(super::scope_too_wide(std::path::Path::new("/home/u"), Some(&home)));
        assert!(super::scope_too_wide(std::path::Path::new("/home"), Some(&home)));
        assert!(super::scope_too_wide(std::path::Path::new("/"), Some(&home)));
        assert!(!super::scope_too_wide(std::path::Path::new("/home/u/site"), Some(&home)));
        assert!(!super::scope_too_wide(std::path::Path::new("/srv/www"), None));
    }
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn issue_and_content_resolve_open_handles_without_read_link() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(proj.join("preview")).unwrap();
        std::fs::write(
            proj.join("preview/page.html"),
            "<!DOCTYPE html><html><head><title>Demo</title></head><body>Hi</body></html>",
        )
        .unwrap();
        std::fs::write(proj.join("preview/theme.css"), "body{color:red}").unwrap();

        let s = crate::test_server(&home);
        {
            let db = s._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)",
                [proj.to_str().unwrap()],
            )
            .unwrap();
        }

        let Json(issued) = issue(
            State(s.clone()),
            Ok(Json(json!({ "filePath": "preview/page.html", "projectName": "demo" }))),
        )
        .await
        .expect("issue must succeed via fd_real_path on Linux, macOS, and Windows");
        let url = issued["data"]["url"].as_str().unwrap();
        let rest = url.strip_prefix(&format!("{PREFIX}/")).unwrap();
        let (token, asset) = rest.split_once('/').unwrap();
        assert_eq!(asset, "page.html");

        let req = axum::http::Request::builder()
            .uri(url)
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = content(
            State(s.clone()),
            Path((token.to_owned(), asset.to_owned())),
            Query(Params::new()),
            req,
        )
        .await
        .expect("content must serve bridged HTML");
        assert_eq!(resp.status(), StatusCode::OK);
        let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("<script data-ppm-bridge=\"1\""), "html={html}");

        let css_req = axum::http::Request::builder()
            .uri(format!("{PREFIX}/{token}/theme.css"))
            .body(axum::body::Body::empty())
            .unwrap();
        let css_resp = content(
            State(s),
            Path((token.to_owned(), "theme.css".to_owned())),
            Query(Params::new()),
            css_req,
        )
        .await
        .expect("content must serve sibling CSS");
        assert_eq!(css_resp.status(), StatusCode::OK);
        let css = to_bytes(css_resp.into_body(), 64 * 1024).await.unwrap();
        assert_eq!(&css[..], b"body{color:red}");
    }
}
