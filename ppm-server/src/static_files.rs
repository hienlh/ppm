//! Static file serving and SPA fallback, matching TS `src/server/routes/static.ts`,
//! `static-fallback.ts`, and `static-encoding.ts` (pin `b22b8718`).
use crate::Server;
use axum::{
    body::Body,
    extract::{OriginalUri, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use futures_util::stream;
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};
use tokio::io::AsyncReadExt;

const DIST_DIR: &str = "dist/web";
const ASSET_ROOTS: [&str; 2] = ["/assets/", "/monacoeditorwork/"];
const GUEST_PAGE_DIR: &str = "design-share-page";
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// Whether a request for a missing file should be answered with the app shell (`index.html`),
/// or with a 404 (`static-fallback.ts::shouldServeAppShell`).
pub(crate) fn should_serve_app_shell(url_path: &str, sec_fetch_dest: Option<&str>) -> bool {
    if let Some(dest) = sec_fetch_dest {
        if !matches!(dest, "document" | "empty") {
            return false;
        }
    }
    !ASSET_ROOTS.iter().any(|root| url_path.starts_with(root))
}

/// Which precompressed encodings the client accepts, best first (`static-encoding.ts`).
pub(crate) fn accepted_encodings(header_val: Option<&str>) -> Vec<&'static str> {
    let Some(header_val) = header_val else {
        return Vec::new();
    };
    let mut refused = HashSet::new();
    let mut offered = HashSet::new();
    for part in header_val.split(',') {
        let mut pieces = part.split(';');
        let Some(token) = pieces.next().map(|s| s.trim().to_ascii_lowercase()) else {
            continue;
        };
        if token.is_empty() {
            continue;
        }
        let q_zero = pieces
            .map(|p| p.trim().to_ascii_lowercase())
            .find(|p| p.starts_with("q="))
            .is_some_and(|q| {
                let raw = q[2..].trim();
                raw.is_empty() || raw.parse::<f64>().is_ok_and(|n| n == 0.0)
            });
        if q_zero {
            refused.insert(token);
        } else {
            offered.insert(token);
        }
    }
    ["br", "gzip"]
        .into_iter()
        .filter(|&enc| {
            !refused.contains(enc)
                && (offered.contains(enc) || (offered.contains("*") && !refused.contains("*")))
        })
        .collect()
}

fn mime_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("webp") => "image/webp",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("map") => "application/json",
        _ => "application/octet-stream",
    }
}

fn base36(mut n: u128) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut buf = Vec::new();
    while n > 0 {
        buf.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap()
}

fn etag_for(meta: &std::fs::Metadata, encoding: Option<&str>) -> String {
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis());
    let size = u128::from(meta.len());
    match encoding {
        Some(enc) => format!("\"{}-{}-{enc}\"", base36(mtime_ms), base36(size)),
        None => format!("\"{}-{}\"", base36(mtime_ms), base36(size)),
    }
}

fn text_response(status: StatusCode, body: &'static str, is_head: bool) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=UTF-8"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    let payload = if is_head { Body::empty() } else { Body::from(body) };
    (status, headers, payload).into_response()
}

pub(crate) fn plain_404() -> Response {
    text_response(StatusCode::NOT_FOUND, "404 Not Found", false)
}

/// Lexically resolves `url_path` inside `dist_dir` (like Node `path.join(DIST_DIR, urlPath)`).
/// Returns `None` if `..` segments escape `dist_dir`.
fn lexical_join_confined(dist_dir: &Path, url_path: &str) -> Option<PathBuf> {
    let mut rel = PathBuf::new();
    for seg in url_path.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if !rel.pop() {
                    return None;
                }
            }
            other => rel.push(other),
        }
    }
    Some(dist_dir.join(rel))
}

fn is_guest_page_path(dist_dir: &Path, joined: &Path) -> bool {
    joined
        .strip_prefix(dist_dir)
        .ok()
        .and_then(|rel| {
            rel.components().find_map(|c| match c {
                Component::Normal(v) => v.to_str(),
                _ => None,
            })
        })
        .is_some_and(|first| first.eq_ignore_ascii_case(GUEST_PAGE_DIR))
}

fn open_confined_regular_file(
    canonical_dist: &Path,
    candidate: &Path,
) -> Option<(std::fs::File, std::fs::Metadata)> {
    let canonical = std::fs::canonicalize(candidate).ok()?;
    if !canonical.starts_with(canonical_dist) || is_guest_page_path(canonical_dist, &canonical) {
        return None;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    let file = opts.open(&canonical).ok()?;
    let meta = file.metadata().ok()?;
    meta.is_file().then_some((file, meta))
}

fn choose_variant(
    canonical_dist: &Path,
    file_path: &Path,
    orig_file: std::fs::File,
    orig_meta: std::fs::Metadata,
    accept_encoding: Option<&str>,
) -> (std::fs::File, std::fs::Metadata, Option<&'static str>) {
    let raw = file_path.as_os_str().to_string_lossy();
    if raw.ends_with(".br") || raw.ends_with(".gz") {
        return (orig_file, orig_meta, None);
    }
    for enc in accepted_encodings(accept_encoding) {
        let ext = if enc == "br" { ".br" } else { ".gz" };
        let mut candidate = file_path.as_os_str().to_os_string();
        candidate.push(ext);
        let candidate = PathBuf::from(candidate);
        if let Some((file, meta)) = open_confined_regular_file(canonical_dist, &candidate) {
            return (file, meta, Some(enc));
        }
    }
    (orig_file, orig_meta, None)
}

fn stream_file(file: std::fs::File) -> Body {
    let file = tokio::fs::File::from_std(file);
    let s = stream::unfold(file, |mut f| async move {
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    Body::from_stream(s)
}

enum ResolvedTarget {
    MissingDist,
    Forbidden,
    NotFound,
    StaticFile {
        file: std::fs::File,
        meta: std::fs::Metadata,
        mime: &'static str,
        encoding: Option<&'static str>,
        immutable: bool,
    },
    AppShell {
        file: std::fs::File,
        meta: std::fs::Metadata,
    },
}

fn resolve_target_blocking(
    dist_dir: &Path,
    url_path: &str,
    sec_fetch_dest: Option<&str>,
    accept_encoding: Option<&str>,
) -> ResolvedTarget {
    let Ok(canonical_dist) = std::fs::canonicalize(dist_dir) else {
        return ResolvedTarget::MissingDist;
    };
    let Some(file_path) = lexical_join_confined(dist_dir, url_path) else {
        return ResolvedTarget::Forbidden;
    };
    if is_guest_page_path(dist_dir, &file_path) {
        return ResolvedTarget::NotFound;
    }
    if !url_path.ends_with('/') && !url_path.ends_with('\\') {
        if let Some((orig_file, orig_meta)) = open_confined_regular_file(&canonical_dist, &file_path) {
            if orig_meta.len() > 0 || file_path.extension().is_some() {
                let mime = mime_type(&file_path);
                let (file, meta, encoding) = choose_variant(
                    &canonical_dist,
                    &file_path,
                    orig_file,
                    orig_meta,
                    accept_encoding,
                );
                return ResolvedTarget::StaticFile {
                    file,
                    meta,
                    mime,
                    encoding,
                    immutable: url_path.starts_with("/assets/"),
                };
            }
        }
    }
    if !should_serve_app_shell(url_path, sec_fetch_dest) {
        return ResolvedTarget::NotFound;
    }
    let index_path = dist_dir.join("index.html");
    match open_confined_regular_file(&canonical_dist, &index_path) {
        Some((file, meta)) => ResolvedTarget::AppShell { file, meta },
        None => ResolvedTarget::MissingDist,
    }
}

/// Full static + SPA fallback handler matching TS `createStaticHandler(DIST_DIR)` + Hono's 404.
pub(crate) async fn serve_from_dir(
    dist_dir: &Path,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Response {
    if !matches!(*method, Method::GET | Method::HEAD) {
        return plain_404();
    }
    let is_head = *method == Method::HEAD;
    let dist = dist_dir.to_path_buf();
    let url_path = uri.path().to_owned();
    let sec_fetch_dest = headers
        .get("Sec-Fetch-Dest")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let accept_encoding = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let resolved = tokio::task::spawn_blocking(move || {
        resolve_target_blocking(
            &dist,
            &url_path,
            sec_fetch_dest.as_deref(),
            accept_encoding.as_deref(),
        )
    })
    .await
    .unwrap_or(ResolvedTarget::MissingDist);

    match resolved {
        ResolvedTarget::MissingDist => text_response(
            StatusCode::NOT_FOUND,
            "Frontend not built. Run: bun run build:web",
            is_head,
        ),
        ResolvedTarget::Forbidden => text_response(StatusCode::FORBIDDEN, "Forbidden", is_head),
        ResolvedTarget::NotFound => text_response(StatusCode::NOT_FOUND, "Not found", is_head),
        ResolvedTarget::StaticFile {
            file,
            meta,
            mime,
            encoding,
            immutable,
        } => {
            let mut out_headers = HeaderMap::new();
            out_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            if let Some(enc) = encoding {
                out_headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static(enc));
                out_headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
            }
            if immutable {
                out_headers.insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=31536000, immutable"),
                );
            } else {
                let etag = etag_for(&meta, encoding);
                out_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
                if let Ok(val) = HeaderValue::from_str(&etag) {
                    out_headers.insert(header::ETAG, val);
                }
                if headers
                    .get(header::IF_NONE_MATCH)
                    .and_then(|v| v.to_str().ok())
                    == Some(etag.as_str())
                {
                    return (StatusCode::NOT_MODIFIED, out_headers, Body::empty()).into_response();
                }
            }
            out_headers.insert(header::CONTENT_LENGTH, HeaderValue::from(meta.len()));
            if is_head {
                return (StatusCode::OK, out_headers, Body::empty()).into_response();
            }
            (StatusCode::OK, out_headers, stream_file(file)).into_response()
        }
        ResolvedTarget::AppShell { file, meta } => {
            let etag = etag_for(&meta, None);
            let mut out_headers = HeaderMap::new();
            out_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            if let Ok(val) = HeaderValue::from_str(&etag) {
                out_headers.insert(header::ETAG, val);
            }
            if headers
                .get(header::IF_NONE_MATCH)
                .and_then(|v| v.to_str().ok())
                == Some(etag.as_str())
            {
                return (StatusCode::NOT_MODIFIED, out_headers, Body::empty()).into_response();
            }
            out_headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=UTF-8"),
            );
            out_headers.insert(header::CONTENT_LENGTH, HeaderValue::from(meta.len()));
            if is_head {
                return (StatusCode::OK, out_headers, Body::empty()).into_response();
            }
            (StatusCode::OK, out_headers, stream_file(file)).into_response()
        }
    }
}

/// Shared fallback for middleware without `State<Server>` (GET/HEAD -> static/app shell,
/// every other non-OPTIONS method -> plain `404 Not Found`).
pub(crate) async fn unmatched_default(method: Method, uri: Uri, headers: HeaderMap) -> Response {
    serve_from_dir(Path::new(DIST_DIR), &method, &uri, &headers).await
}

/// Axum handler preserving `OriginalUri` when called from nested/merged fallback hooks,
/// reading the server's configured `web_dist`.
pub(crate) async fn unmatched_req(
    State(s): State<Server>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    unmatched_for(&s, &method, &uri, &headers).await
}

/// Serve fallback against `s.web_dist` for callers that already extracted `(method, uri, headers)`.
/// Mirrors TS `projectScopedRouter.use("*", ...)` so unknown sub-paths or wrong methods under
/// `/api/project/:projectName/*` resolve `:projectName` first and return JSON 404 when missing.
pub(crate) async fn unmatched_for(
    s: &Server,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Response {
    if let Some(tail) = uri.path().strip_prefix("/api/project/") {
        let (raw_name, rest) = tail.split_once('/').unwrap_or((tail, ""));
        if !raw_name.is_empty() {
            let name = percent_encoding::percent_decode_str(raw_name)
                .decode_utf8_lossy()
                .into_owned();
            let missing = if name == "__assistant__" {
                !(rest == "chat" || rest.starts_with("chat/"))
            } else {
                let check_name = name.clone();
                crate::api::db(s.clone(), move |db| crate::api::project_path(db, &check_name))
                    .await
                    .is_err()
            };
            if missing {
                let mut res = crate::api::Failure(
                    StatusCode::NOT_FOUND,
                    format!("Project not found: {name}"),
                )
                .into_response();
                if *method == Method::HEAD {
                    *res.body_mut() = Body::empty();
                }
                return res;
            }
        }
    }
    serve_from_dir(s.web_dist.as_path(), method, uri, headers).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    async fn read_body(res: Response) -> (StatusCode, HeaderMap, String) {
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[test]
    fn should_serve_app_shell_matches_ts_rules() {
        // Missing build-output directories are NEVER answered with HTML, even for navigations.
        assert!(!should_serve_app_shell("/assets/missing-1234.js", None));
        assert!(!should_serve_app_shell("/assets/missing-1234.js", Some("document")));
        assert!(!should_serve_app_shell("/assets/missing-1234.js", Some("empty")));
        assert!(!should_serve_app_shell("/assets/", None));
        assert!(!should_serve_app_shell("/monacoeditorwork/editor.worker.js", None));
        assert!(!should_serve_app_shell("/monacoeditorwork/editor.worker.js", Some("document")));

        // Deep link ending in `.js` is a navigation unless Sec-Fetch-Dest marks a subresource.
        assert!(should_serve_app_shell("/project/demo/editor/src/main.js", None));
        assert!(should_serve_app_shell("/project/demo/editor/src/main.js", Some("document")));
        assert!(should_serve_app_shell("/project/demo/editor/src/main.js", Some("empty")));
        for dest in ["script", "style", "worker", "font", "image", "serviceworker"] {
            assert!(
                !should_serve_app_shell("/project/demo/editor/src/main.js", Some(dest)),
                "subresource dest={dest} must not get app shell"
            );
            assert!(
                !should_serve_app_shell("/api/no-such-route", Some(dest)),
                "subresource dest={dest} on /api must not get app shell"
            );
        }
        assert!(should_serve_app_shell("/", None));
        assert!(should_serve_app_shell("/", Some("document")));
        assert!(should_serve_app_shell("/api/no-such-route", None));
        assert!(should_serve_app_shell("/api/no-such-route", Some("empty")));
    }

    #[test]
    fn accepted_encodings_matches_ts_preference_and_q_zero() {
        assert_eq!(accepted_encodings(None), Vec::<&str>::new());
        assert_eq!(accepted_encodings(Some("gzip, deflate, br")), vec!["br", "gzip"]);
        assert_eq!(accepted_encodings(Some("br;q=0, gzip")), vec!["gzip"]);
        assert_eq!(accepted_encodings(Some("br;q=0.0, gzip;q=0")), Vec::<&str>::new());
        assert_eq!(accepted_encodings(Some("*")), vec!["br", "gzip"]);
        assert_eq!(accepted_encodings(Some("*;q=0, gzip")), vec!["gzip"]);
        assert_eq!(accepted_encodings(Some("*, br;q=0")), vec!["gzip"]);
    }

    #[tokio::test]
    async fn serve_from_dir_handles_assets_shell_variants_head_methods_and_guards() {
        let dir = tempfile::tempdir().unwrap();
        let dist = dir.path().join("web");
        std::fs::create_dir_all(dist.join("assets")).unwrap();
        std::fs::create_dir_all(dist.join("design-share-page")).unwrap();
        std::fs::write(dist.join("index.html"), "<!doctype html><div id=root></div>").unwrap();
        std::fs::write(dist.join("index.html.br"), b"BR-INDEX").unwrap();
        std::fs::write(dist.join("assets/chunk-abc.js"), "console.log(1);").unwrap();
        std::fs::write(dist.join("assets/chunk-abc.js.br"), b"BR-CHUNK").unwrap();
        std::fs::write(dist.join("assets/chunk-abc.js.gz"), b"GZ-CHUNK").unwrap();
        std::fs::write(dist.join("sw.js"), "self.skipWaiting();").unwrap();
        std::fs::write(dist.join("sw.js.gz"), b"GZ-SW").unwrap();
        std::fs::write(dist.join("design-share-page/index.html"), "GUEST").unwrap();
        std::fs::write(dir.path().join("outside.txt"), "SECRET").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("outside.txt"), dist.join("escape.txt"))
            .unwrap();

        // 1. Existing hashed chunk: immutable cache, no ETag, br variant, HEAD empty body.
        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip, br"));
        let (st, hdrs, body) = read_body(
            serve_from_dir(&dist, &Method::GET, &"/assets/chunk-abc.js".parse().unwrap(), &h).await,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(hdrs[header::CONTENT_TYPE], "application/javascript; charset=utf-8");
        assert_eq!(hdrs[header::CONTENT_ENCODING], "br");
        assert_eq!(hdrs[header::VARY], "Accept-Encoding");
        assert_eq!(hdrs[header::CACHE_CONTROL], "public, max-age=31536000, immutable");
        assert!(hdrs.get(header::ETAG).is_none());
        assert_eq!(body, "BR-CHUNK");

        let (st, hdrs, body) = read_body(
            serve_from_dir(&dist, &Method::HEAD, &"/assets/chunk-abc.js".parse().unwrap(), &h).await,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(hdrs[header::CONTENT_ENCODING], "br");
        assert_eq!(hdrs[header::CONTENT_LENGTH], "8");
        assert!(body.is_empty());

        // Non-GET/HEAD on existing static file -> 404 "404 Not Found" (never 405).
        let (st, _, body) = read_body(
            serve_from_dir(&dist, &Method::POST, &"/assets/chunk-abc.js".parse().unwrap(), &HeaderMap::new()).await,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(body, "404 Not Found");

        // 2. Missing /assets/ chunk -> 404 "Not found", NEVER HTML even with Sec-Fetch-Dest: document.
        let mut doc = HeaderMap::new();
        doc.insert("Sec-Fetch-Dest", HeaderValue::from_static("document"));
        for method in [Method::GET, Method::HEAD] {
            let (st, hdrs, body) = read_body(
                serve_from_dir(&dist, &method, &"/assets/missing-deadbeef.js".parse().unwrap(), &doc).await,
            )
            .await;
            assert_eq!(st, StatusCode::NOT_FOUND);
            assert_eq!(hdrs[header::CONTENT_TYPE], "text/plain; charset=UTF-8");
            assert_eq!(body, if method == Method::HEAD { "" } else { "Not found" });
        }

        // 3. Project route ending in `.js` -> HTML shell for document/empty/absent, 404 for script.
        let (st, hdrs, body) = read_body(
            serve_from_dir(&dist, &Method::GET, &"/project/demo/editor/src/main.js".parse().unwrap(), &doc).await,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(hdrs[header::CONTENT_TYPE], "text/html; charset=UTF-8");
        assert_eq!(hdrs[header::CACHE_CONTROL], "no-cache");
        assert!(hdrs.get(header::ETAG).is_some());
        assert_eq!(body, "<!doctype html><div id=root></div>");

        let mut script = HeaderMap::new();
        script.insert("Sec-Fetch-Dest", HeaderValue::from_static("script"));
        let (st, _, body) = read_body(
            serve_from_dir(&dist, &Method::GET, &"/project/demo/editor/src/main.js".parse().unwrap(), &script).await,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(body, "Not found");

        // 4. Root `/` serves uncompressed index.html via SPA fallback with ETag + 304 revalidation.
        let (st, hdrs, body) = read_body(
            serve_from_dir(&dist, &Method::GET, &"/".parse().unwrap(), &h).await,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(hdrs.get(header::CONTENT_ENCODING).is_none());
        let etag = hdrs[header::ETAG].to_str().unwrap().to_owned();
        assert_eq!(body, "<!doctype html><div id=root></div>");

        let mut inm = HeaderMap::new();
        inm.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&etag).unwrap());
        let (st, _, body) = read_body(
            serve_from_dir(&dist, &Method::GET, &"/".parse().unwrap(), &inm).await,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_MODIFIED);
        assert!(body.is_empty());

        // 5. Non-asset static file with ETag + encoding suffix + q=0 refusal.
        let mut gz_only = HeaderMap::new();
        gz_only.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("br;q=0, gzip"));
        let (st, hdrs, body) = read_body(
            serve_from_dir(&dist, &Method::GET, &"/sw.js".parse().unwrap(), &gz_only).await,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(hdrs[header::CONTENT_ENCODING], "gzip");
        assert!(hdrs[header::ETAG].to_str().unwrap().ends_with("-gzip\""));
        assert_eq!(body, "GZ-SW");

        // 6. design-share-page blocked on GET/HEAD (any case/leading slash), and percent-encoded
        // paths never decode into dist/web/design-share-page (matching TS join(DIST_DIR, url.pathname)).
        for path in [
            "/design-share-page/index.html",
            "/DESIGN-SHARE-PAGE/index.html",
            "//design-share-page/index.html",
            "/foo/../design-share-page/index.html",
        ] {
            let (st, _, body) = read_body(
                serve_from_dir(&dist, &Method::GET, &path.parse().unwrap(), &HeaderMap::new()).await,
            )
            .await;
            assert_eq!(st, StatusCode::NOT_FOUND, "path={path}");
            assert_eq!(body, "Not found", "path={path}");
        }
        let (st, _, body) = read_body(
            serve_from_dir(
                &dist,
                &Method::GET,
                &"/%64esign-share-page/index.html".parse().unwrap(),
                &HeaderMap::new(),
            )
            .await,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            body, "<!doctype html><div id=root></div>",
            "percent-encoded guest dir path must never serve guest html"
        );

        // 7. Traversal and symlink escape refused.
        let (st, _, body) = read_body(
            serve_from_dir(&dist, &Method::GET, &"/../outside.txt".parse().unwrap(), &HeaderMap::new()).await,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(body, "Forbidden");

        #[cfg(unix)]
        {
            let (st, _, body) = read_body(
                serve_from_dir(&dist, &Method::GET, &"/escape.txt".parse().unwrap(), &HeaderMap::new()).await,
            )
            .await;
            assert_eq!(st, StatusCode::OK);
            assert_eq!(body, "<!doctype html><div id=root></div>", "escaped symlink must never be read");
        }
    }
}
