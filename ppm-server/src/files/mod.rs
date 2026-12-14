mod download;
mod docx;
mod filters;
pub(crate) mod index;
pub(crate) mod project;
pub(crate) mod preview;
mod replace;
pub(crate) mod search;
mod resolve;
pub(crate) mod system;
mod tree;
mod upload;
mod workbook;
mod workbook_look;
mod workbook_numfmt;
pub(crate) mod media;
pub(crate) mod card_view;
pub(crate) mod watch;
use crate::{
    api::{self, bad, Failure, Reply},
    body::{AsEmpty, Body, Caught500},
    Server,
};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post, put},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use ignore::gitignore::GitignoreBuilder;
use project::{descriptor_path, Project};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    path::PathBuf,
};
type Params = HashMap<String, String>;

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/html-preview", post(preview::issue))
        .merge(filters::routes())
        .merge(workbook::routes())
        .merge(docx::routes())
        .merge(media::routes())
        .route("/api/project/{name}/files/search",get(search::search))
        .merge(download::routes())
        .merge(system::routes())
        .route(
            "/api/project/{name}/files/upload",
            post(upload::receive).layer(axum::extract::DefaultBodyLimit::max(
                20 * 50 * 1024 * 1024 + 1024 * 1024,
            )),
        )
        .route("/api/project/{name}/files/index", get(index::list))
        .route("/api/project/{name}/files/index/search", get(index::search))
        .route("/api/project/{name}/files/raw", get(raw))
        .route("/api/project/{name}/files/resolve", get(resolve::by_name))
        .route(
            "/api/project/{name}/files/replace",
            post(search::replace).layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route("/api/project/{name}/files/read", get(read))
        .route("/api/project/{name}/files/compare", get(compare))
        .route("/api/project/{name}/files/write", put(write))
        .route("/api/project/{name}/files/create", post(create))
        .route("/api/project/{name}/files/rename", post(rename))
        .route("/api/project/{name}/files/move", post(move_file))
        .route(
            "/api/project/{name}/files/delete",
            axum::routing::delete(remove),
        )
        .route("/api/project/{name}/files/copy", post(copy_file))
        .route("/api/project/{name}/files/list", get(list))
        .route("/api/project/{name}/files/tree", get(tree::list))
        .route("/api/project/{name}/files/list-batch", post(batch))
}
async fn in_project<T: Send + 'static>(
    s: Server,
    name: String,
    requested: String,
    run: impl FnOnce(Project, &Connection) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let private = s.home.clone();
    let protected = s.protected.clone();
    api::db(s, move |db| {
        let path = api::project_path(db, &name)?;
        let root = Project::open(path.into(), &private, &requested, protected)?;
        run(root, db)
    })
    .await
}
async fn mutate<T: Send + 'static>(
    s: Server,
    name: String,
    requested: String,
    run: impl FnOnce(Project, &Connection) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let cache = s.indexes.clone();
    let result = in_project(s, name.clone(), requested, run).await;
    cache.invalidate(&name);
    result
}
async fn read(State(s): State<Server>, Path(name): Path<String>, Query(q): Query<Params>) -> Reply {
    let path = q
        .get("path")
        .filter(|p| !p.is_empty())
        .ok_or_else(|| bad("Missing query parameter: path"))?
        .clone();
    in_project(s, name, path.clone(), move |root, _| {
        let bytes = root.bytes(&path)?;
        let data = content(&bytes);
        Ok(api::ok(data))
    })
    .await
}
fn content(bytes: &[u8]) -> Value {
    if bytes.iter().take(8192).any(|b| *b == 0) {
        json!({"content":STANDARD.encode(bytes),"encoding":"base64"})
    } else {
        json!({"content":String::from_utf8_lossy(bytes),"encoding":"utf-8"})
    }
}
async fn compare(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let get = |key: &str| {
        q.get(key)
            .filter(|v| !v.is_empty())
            .cloned()
            .ok_or_else(|| bad("Missing query parameters: file1, file2"))
    };
    let first = get("file1")?;
    let second = get("file2")?;
    let private = s.home.clone();
    let protected = s.protected.clone();
    in_project(s, project, String::new(), move |root, _| {
        let read = |side: &str| -> Result<Value, Failure> {
            let path = std::path::Path::new(side);
            if path.is_absolute() {
                let system = Project::system(&private, protected.clone())?;
                let file = system.file(side)?;
                let mut bytes = std::io::Read::take(file, 50 * 1024 * 1024 + 1);
                let mut data = Vec::new();
                std::io::Read::read_to_end(&mut bytes, &mut data)
                    .map_err(|e| bad(e.to_string()))?;
                if data.len() > 50 * 1024 * 1024 {
                    return Err(Failure(StatusCode::PAYLOAD_TOO_LARGE, "File too large (>50MB)".into()));
                }
                Ok(json!(String::from_utf8_lossy(&data)))
            } else {
                Ok(content(&root.bytes(side)?)["content"].take())
            }
        };
        Ok(api::ok(
            json!({"original":read(&first)?,"modified":read(&second)?}),
        ))
    })
    .await
}
fn field<'a>(v: &'a Value, key: &str, error: &str) -> Result<&'a str, Failure> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad(error))
}
async fn write(State(s): State<Server>, Path(name): Path<String>, Body(v, _): Body<Value, Caught500>) -> Reply {
    let path = field(&v, "path", "Missing required fields: path, content")?.to_owned();
    let events = s.events.clone();
    mutate(s, name.clone(), path.clone(), move |root, _| {
        root.write(
            &path,
            v["content"]
                .as_str()
                .ok_or_else(|| bad("Missing required fields: path, content"))?
                .as_bytes(),
        )?;
        let _ =
            events.send(json!({"type":"file:changed","projectName":name,"path":path}).to_string());
        Ok(api::ok(json!({"written":path})))
    })
    .await
}
async fn create(
    State(s): State<Server>,
    Path(name): Path<String>,
    Body(v, _): Body<Value, Caught500>,
) -> Result<(StatusCode, Json<Value>), Failure> {
    let path = field(&v, "path", "Missing required fields: path, type")?.to_owned();
    mutate(s, name, path.clone(), move |root, _| {
        let kind = field(&v, "type", "Missing required fields: path, type")?;
        root.create(&path, kind == "directory")?;
        Ok((
            StatusCode::CREATED,
            api::ok(json!({"created":path,"type":kind})),
        ))
    })
    .await
}
async fn rename(State(s): State<Server>, Path(name): Path<String>, Body(v, _): Body<Value, Caught500>) -> Reply {
    mutate(s, name, String::new(), move |root, _| {
        let error = "Missing required fields: oldPath, newPath";
        let from = field(&v, "oldPath", error)?;
        let to = field(&v, "newPath", error)?;
        root.rename(from, to)?;
        Ok(api::ok(json!({"renamed":{"from":from,"to":to}})))
    })
    .await
}
/// What the reference's runtime says when `request.json()` gets something that is not JSON, which
/// its handler lets through to its catch: a DELETE with no body is an error of the handler, a 500,
/// never a 415. An empty body, a bare word and a truncated document are worded as JavaScriptCore
/// words them (checked against the pinned reference); other malformed input gets the nearest
/// match, `Unrecognized token`, or `Expected '}'` for an object whose key is not a string.
fn reference_json(body: &[u8]) -> Result<Value, Failure> {
    match crate::body::parse_reference(body) {
        Ok(Value::Null) => Err(Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "null is not an object (evaluating 'body.path')".into(),
        )),
        Ok(v) => Ok(v),
        Err(message) => Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, format!("JSON Parse error: {message}"))),
    }
}
async fn remove(
    State(s): State<Server>,
    Path(project): Path<String>,
    req: axum::extract::Request,
) -> axum::response::Response {
    use axum::{extract::FromRequest, response::IntoResponse};
    // The project is resolved before the body is read, as the reference's middleware does: an unknown
    // project is a 404 whatever the body is, an oversized one included.
    let name = project.clone();
    if let Err(refused) = api::db(s.clone(), move |db| api::project_path(db, &name).map(drop)).await {
        return refused.into_response();
    }
    let body = match axum::body::Bytes::from_request(req, &()).await {
        Ok(body) => body,
        Err(rejection) => return rejection.into_response(),
    };
    let parsed = reference_json(&body);
    let path = parsed
        .as_ref()
        .ok()
        .and_then(|v| v["path"].as_str())
        .unwrap_or_default()
        .to_owned();
    mutate(s, project, path.clone(), move |root, _| {
        let v = parsed?;
        let path = field(&v, "path", "Missing required field: path")?;
        root.remove(path)?;
        Ok(api::ok(json!({"deleted":path})))
    })
    .await
    .into_response()
}
async fn move_file(
    State(s): State<Server>,
    Path(project): Path<String>,
    Body(v, _): Body<Value, Caught500>,
) -> Reply {
    transfer(s, project, v, true).await
}
async fn copy_file(
    State(s): State<Server>,
    Path(project): Path<String>,
    Body(v, _): Body<Value, Caught500>,
) -> Reply {
    transfer(s, project, v, false).await
}
async fn transfer(s: Server, project: String, v: Value, moving: bool) -> Reply {
    let error = "Missing required fields: source, destination";
    let from = field(&v, "source", error)?.to_owned();
    let to = field(&v, "destination", error)?.to_owned();
    mutate(s, project, from.clone(), move |root, _| {
        let action = if moving {
            root.rename(&from, &to)?;
            "moved"
        } else {
            root.copy(&from, &to)?;
            "copied"
        };
        Ok(api::ok(json!({action:{"from":from,"to":to}})))
    })
    .await
}
fn project_filters(
    db: &Connection,
    root: &Project,
    search: bool,
) -> Result<(Vec<String>, bool), Failure> {
    let stored: Option<String> = db.query_row(
        "SELECT filters FROM projects WHERE path=?1",
        [root.path.to_string_lossy().as_ref()],
        |r| r.get(0),
    )?;
    let per: Value = serde_json::from_str(stored.as_deref().unwrap_or("{}"))?;
    let setting = |key: &str| -> Result<Value, Failure> {
        let raw: Option<String> = db
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(serde_json::from_str(raw.as_deref().unwrap_or("null"))?)
    };
    let mut excluded = vec![
        "**/.git".into(),
        "**/.DS_Store".into(),
        "**/Thumbs.db".into(),
    ];
    for value in [setting("files.exclude")?, per["filesExclude"].clone()] {
        excluded.extend(
            value
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from),
        );
    }
    if search {
        excluded.extend(
            [
                "node_modules",
                "dist",
                "build",
                ".next",
                "target",
                ".venv",
                ".cache",
            ]
            .map(|name| format!("**/{name}")),
        );
        for v in [
            setting("files.searchExclude")?,
            per["searchExclude"].clone(),
        ] {
            excluded.extend(
                v.as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(String::from),
            );
        }
    }
    Ok((
        excluded,
        per["useIgnoreFiles"]
            .as_bool()
            .or(setting("files.useIgnoreFiles")?.as_bool())
            .unwrap_or(true),
    ))
}
fn ignore_rules(root: &Project, use_ignore: bool) -> Option<ignore::gitignore::Gitignore> {
    let mut builder = GitignoreBuilder::new(&root.path);
    let _ = builder.case_insensitive(true);
    if use_ignore {
        if let Ok(file) = root.file(".gitignore") {
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                let _ = builder.add_line(None, &line);
            }
        }
    }
    builder.build().ok()
}
fn entries(root: &Project, db: &Connection, path: &str) -> Result<Value, Failure> {
    let dir = root.directory(path).map_err(|e| {
        if e.0 == StatusCode::NOT_FOUND {
            Failure(
                e.0,
                format!(
                    "Directory not found: {}",
                    if path.is_empty() { "/" } else { path }
                ),
            )
        } else {
            e
        }
    })?;
    let (patterns, use_ignore) = project_filters(db, root, false)?;
    let exclude: Vec<_> = patterns
        .iter()
        .map(|p| ppm_walk::glob_to_regex(p))
        .collect();
    let ignore = ignore_rules(root, use_ignore);
    let mut rows = Vec::new();
    for entry in std::fs::read_dir(descriptor_path(&dir))
        .map_err(|e| bad(e.to_string()))?
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = PathBuf::from(path).join(&name);
        if !root.visible(&rel)
            || exclude
                .iter()
                .any(|r| r.is_match(&name) || r.is_match(&rel.to_string_lossy()))
        {
            continue;
        }
        let directory = entry.file_type().is_ok_and(|f| f.is_dir());
        let ignored = ignore
            .as_ref()
            .is_some_and(|i| i.matched_path_or_any_parents(&rel, directory).is_ignore());
        rows.push((!directory, name, ignored));
    }
    rows.sort_by_key(|(file, name, _)| (*file, name.to_lowercase()));
    Ok(Value::Array(rows.into_iter().map(|(file,name,ignored)|json!({"name":name,"type":if file{"file"}else{"directory"},"isIgnored":ignored})).collect()))
}
async fn list(State(s): State<Server>, Path(name): Path<String>, Query(q): Query<Params>) -> Reply {
    let path = q.get("path").map(|s| s.trim()).unwrap_or("").to_owned();
    if path.contains("..") {
        return Err(bad("Invalid path: traversal not allowed"));
    }
    let display = if path.is_empty() {
        "/".to_owned()
    } else {
        path.clone()
    };
    in_project(s, name, path.clone(), move |root, db| {
        Ok(api::ok(entries(&root, db, &path)?))
    })
    .await
    .map_err(|e| {
        if e.0 == StatusCode::NOT_FOUND && e.1.starts_with("File not found: ") {
            Failure(e.0, format!("Directory not found: {display}"))
        } else {
            e
        }
    })
}
async fn batch(State(s): State<Server>, Path(name): Path<String>, Body(v, _): Body<Value, AsEmpty>) -> Reply {
    let paths = v["paths"]
        .as_array()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| bad("paths must be a non-empty array"))?;
    if paths.len() > 50 {
        return Err(bad("paths: max 50 per request"));
    }
    let paths = paths
        .iter()
        .map(|p| {
            p.as_str()
                .filter(|s| !s.contains(".."))
                .map(|s| s.trim().to_string())
                .ok_or_else(|| bad("Invalid path in batch"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    in_project(s, name, String::new(), move |root, db| {
        Ok(api::ok(Value::Array(
            paths
                .into_iter()
                .map(|path| match entries(&root, db, &path) {
                    Ok(rows) => json!({"path":path,"entries":rows}),
                    Err(e) => json!({"path":path,"error":e.1}),
                })
                .collect(),
        )))
    })
    .await
}

async fn raw(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    req: axum::extract::Request,
) -> Result<axum::response::Response, Failure> {
    download::check(&s, &q, &name)?;
    let path = q
        .get("path")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| bad("Missing query parameter: path"))?
        .clone();
    let source = path.clone();
    let file = in_project(s, name, path.clone(), move |root, _| root.file(&source)).await?;
    let download = q.get("download").is_some_and(|v| v == "true");
    raw_response(file, &path, download, req).await
}
fn content_disposition(path: &str, download: bool) -> String {
    let filename = std::path::Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    if download {
        format!(
            "attachment; filename=\"{}\"",
            filename
                .chars()
                .map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' {
                    c
                } else {
                    '_'
                })
                .collect::<String>()
        )
    } else {
        "inline".to_owned()
    }
}

/// Streams an already-open `std::fs::File` directly from its descriptor/handle without ever
/// reopening it by pathname. Required for anonymous/unlinked tempfiles (`tempfile::tempfile()`),
/// whose `F_GETPATH` on macOS points at an unlinked path (ENOENT) and whose delete-on-close handle
/// on Windows cannot safely be reopened by path.
pub(crate) async fn stream_file_response(
    mut file: std::fs::File,
    path: &str,
    content_type: &str,
    download: bool,
    method: &axum::http::Method,
) -> Result<axum::response::Response, Failure> {
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(0))
        .map_err(|e| bad(e.to_string()))?;
    let len = file.metadata().map_err(|e| bad(e.to_string()))?.len();
    let disposition = content_disposition(path, download);
    let body = if *method == axum::http::Method::HEAD {
        axum::body::Body::empty()
    } else {
        let stream = futures_util::stream::try_unfold(file, |mut f| async move {
            tokio::task::spawn_blocking(move || -> std::io::Result<Option<(bytes::Bytes, std::fs::File)>> {
                let mut buf = vec![0u8; 64 * 1024];
                let n = f.read(&mut buf)?;
                if n == 0 {
                    Ok(None)
                } else {
                    buf.truncate(n);
                    Ok(Some((bytes::Bytes::from(buf), f)))
                }
            })
            .await
            .map_err(std::io::Error::other)?
        });
        axum::body::Body::from_stream(stream)
    };
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, content_type)
        .header(axum::http::header::CONTENT_LENGTH, len.to_string())
        .header(axum::http::header::CONTENT_DISPOSITION, disposition)
        .body(body)
        .map_err(|e| bad(e.to_string()))
}

pub(crate) async fn raw_response(
    file: std::fs::File,
    path: &str,
    download: bool,
    req: axum::extract::Request,
) -> Result<axum::response::Response, Failure> {
    use axum::response::IntoResponse;
    let mime = if download {
        mime_guess::mime::APPLICATION_OCTET_STREAM
    } else {
        mime_guess::from_path(&path).first_or_octet_stream()
    };
    let mut svc = tower_http::services::ServeFile::new_with_mime(descriptor_path(&file), &mime);
    let mut response = svc
        .try_call(req)
        .await
        .map_err(|e| bad(e.to_string()))?
        .into_response();
    let disposition = content_disposition(path, download);
    response.headers_mut().insert(
        axum::http::header::CONTENT_DISPOSITION,
        disposition.parse().map_err(|_| bad("Invalid filename"))?,
    );
    Ok(response)
}
