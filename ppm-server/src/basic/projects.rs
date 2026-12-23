//! Project edits: rename/move, delete, colour, avatar, order, folder suggestions, last clone folder.
use super::{json_body, not_found, resolve};
use crate::api::{bad, db, ok, Failure, Reply};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{FromRequest, Path, RawQuery, Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, patch},
    Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::Path as FsPath,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/projects/reorder", patch(reorder))
        // `PATCH /api/projects/:name` also takes these two one-segment paths, as the reference's router does.
        .route(
            "/api/projects/suggest-dirs",
            get(suggest_dirs).patch(|s: State<Server>, body: Bytes| update(s, Path("suggest-dirs".into()), body)),
        )
        .route(
            "/api/projects/last-clone-dir",
            get(last_clone_dir).patch(|s: State<Server>, body: Bytes| update(s, Path("last-clone-dir".into()), body)),
        )
        .route("/api/projects/{name}", patch(update).delete(remove))
        .route("/api/projects/{name}/color", patch(color))
        .route(
            "/api/projects/{name}/image",
            // The app-wide 128 MiB (Bun.serve's default) applies: a bigger body is a 413 (`image_failure`).
            get(image).post(upload_image).delete(delete_image),
        )
}

/// A project as the TypeScript `ProjectConfig` spells it: colour and image only when set.
pub(crate) fn project_json(c: &Connection, name: &str) -> Result<Option<Value>, Failure> {
    Ok(c.query_row("SELECT name,path,color,image FROM projects WHERE name=?1", [name], |r| {
        let mut v = json!({"name":r.get::<_,String>(0)?,"path":r.get::<_,String>(1)?});
        if let Some(x) = r.get::<_, Option<String>>(2)?.filter(|x| !x.is_empty()) {
            v["color"] = json!(x);
        }
        if let Some(x) = r.get::<_, Option<String>>(3)?.filter(|x| !x.is_empty()) {
            v["image"] = json!(x);
        }
        Ok(v)
    })
    .optional()?)
}

fn changed(s: &Server) {
    let _ = s.events.send(json!({"type":"projects:changed"}).to_string());
}

pub(crate) fn reserved(name: &str) -> Result<(), Failure> {
    match name {
        "__assistant__" => Err(bad("\"__assistant__\" is reserved for the PPM Assistant")),
        crate::chat::internal::PROJECT => Err(bad("\"__internal__\" is reserved for PPM's own chats")),
        "reorder" => Err(bad("\"reorder\" is reserved by PPM's project routes; choose another name")),
        _ => Ok(()),
    }
}

async fn update(State(s): State<Server>, Path(name): Path<String>, body: Bytes) -> Reply {
    let body = json_body(&body)?;
    let events = s.clone();
    let reply = db(s, move |c| {
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current = project_json(&tx, &name)?.ok_or_else(|| bad(format!("Project not found: {name}")))?;
        let new_name = body["name"].as_str().map(str::trim).filter(|x| !x.is_empty()).unwrap_or(&name).to_owned();
        let old_path = current["path"].as_str().unwrap_or_default().to_owned();
        let asked_path = body["path"].as_str().filter(|x| !x.is_empty());
        let new_path = asked_path.map(|p| resolve(p).to_string_lossy().into_owned()).unwrap_or_else(|| old_path.clone());
        if new_name != name {
            reserved(&new_name)?;
        }
        if asked_path.is_some() && !FsPath::new(&new_path).exists() {
            return Err(bad(format!("Path does not exist: {new_path}")));
        }
        if new_name != name && tx.prepare("SELECT 1 FROM projects WHERE name=?1")?.exists([&new_name])? {
            return Err(bad(format!("Project \"{new_name}\" already exists")));
        }
        if new_path != old_path {
            let mut st = tx.prepare("SELECT path FROM projects WHERE name<>?1")?;
            let others = st.query_map([&name], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            if others.iter().any(|p| resolve(p).to_string_lossy() == new_path.as_str()) {
                return Err(bad(format!("Path \"{new_path}\" already registered")));
            }
        }
        tx.execute("UPDATE projects SET name=?1,path=?2 WHERE name=?3", params![new_name, new_path, name])?;
        if new_name != name {
            // The reference keys the saved layout by name and leaves it behind: the renamed project opens with none.
            tx.execute("DELETE FROM workspace WHERE project=?1", [&new_name])?;
        }
        crate::project_key::rekey_after_change(&tx, cfg!(windows))?;
        let updated = project_json(&tx, &new_name)?.ok_or_else(|| bad("Project vanished"))?;
        tx.commit()?;
        Ok(ok(updated))
    })
    .await?;
    changed(&events);
    Ok(reply)
}

async fn remove(State(s): State<Server>, Path(name): Path<String>) -> Result<axum::Json<Value>, Failure> {
    let events = s.clone();
    let home = s.home.clone();
    let (reply, stopped_watchers) = db(s, move |c| {
        let abs = resolve(&name).to_string_lossy().into_owned();
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let rows = {
            let mut st = tx.prepare("SELECT rowid,name,path,image FROM projects")?;
            let all = st
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            all
        };
        let Some((pid, found, _, image)) = rows.into_iter().find(|(_, n, p, _)| *n == name || resolve(p).to_string_lossy() == abs) else {
            return Err(not_found(format!("Project not found: {name}")));
        };
        let watcher_ids: Vec<i64> = {
            let mut st = tx.prepare("SELECT w.id FROM jira_watchers w JOIN jira_config jc ON jc.id = w.jira_config_id WHERE jc.project_id = ?1")?;
            let out = st.query_map([pid], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            out
        };
        tx.execute("DELETE FROM jira_config WHERE project_id=?1", [pid])?;
        tx.execute("DELETE FROM projects WHERE name=?1", [&found])?;
        crate::learn::forget_project(&tx, &found)?;
        tx.commit()?;
        drop_avatar(c, &home, image.as_deref());
        Ok((ok(json!({"removed":name})), watcher_ids))
    })
    .await?;
    events.jira.watchers.stop_many(&stopped_watchers);
    changed(&events);
    Ok(reply)
}

async fn color(State(s): State<Server>, Path(name): Path<String>, body: Bytes) -> Reply {
    let body = json_body(&body)?;
    let events = s.clone();
    let reply = db(s, move |c| {
        let color = body["color"].as_str().filter(|x| !x.is_empty()).map(str::to_owned);
        if c.execute("UPDATE projects SET color=?1 WHERE name=?2", params![color, name])? == 0 {
            return Err(not_found(format!("Project not found: {name}")));
        }
        Ok(ok(project_json(c, &name)?.unwrap_or(Value::Null)))
    })
    .await?;
    changed(&events);
    Ok(reply)
}

async fn reorder(State(s): State<Server>, body: Bytes) -> Reply {
    let body = json_body(&body)?;
    let events = s.clone();
    let reply = db(s, move |c| {
        let order: Vec<String> = body["order"]
            .as_array()
            .ok_or_else(|| bad("Missing required field: order (string[])"))?
            .iter()
            .map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()))
            .collect();
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let names = {
            let mut st = tx.prepare("SELECT name FROM projects ORDER BY sort_order,rowid")?;
            let all = st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            all
        };
        // The last position a name is listed at wins (a Map built from entries); unlisted names keep their order, at the end.
        let rank: HashMap<&str, usize> = order.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
        let mut sorted = names.clone();
        sorted.sort_by_key(|n| rank.get(n.as_str()).copied().unwrap_or(usize::MAX));
        for (i, n) in sorted.iter().enumerate() {
            tx.execute("UPDATE projects SET sort_order=?1 WHERE name=?2", params![i as i64, n])?;
        }
        tx.commit()?;
        Ok(ok(json!({"reordered":sorted.len()})))
    })
    .await?;
    changed(&events);
    Ok(reply)
}

async fn last_clone_dir(State(s): State<Server>) -> Reply {
    db(s, |c| {
        let raw: Option<String> = c.query_row("SELECT value FROM settings WHERE key='lastCloneDir'", [], |r| r.get(0)).optional()?;
        let dir = raw.and_then(|r| serde_json::from_str::<Value>(&r).ok()).filter(|v| v.is_string()).unwrap_or(Value::Null);
        Ok(ok(json!({"dir":dir})))
    })
    .await
}

// ---- suggest-dirs: every folder holding a `.git` under a root, cached five minutes per root ----

const SKIP: &[&str] = &[
    "node_modules", ".git", ".hg", ".svn", "vendor", "dist", "build", ".cache", ".npm", ".pnpm", ".yarn", "__pycache__", ".venv", "venv",
    ".Trash", "Library", "Applications", ".local", ".config",
];
type GitDirs = Vec<(String, String)>;
fn cache() -> &'static Mutex<HashMap<String, (Instant, GitDirs)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, GitDirs)>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn walk(dir: &FsPath, depth: usize, max: usize, out: &mut GitDirs) {
    if depth > max {
        return;
    }
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut names: Vec<_> = read.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    for name in names {
        if name.starts_with('.') || SKIP.contains(&name.as_str()) {
            continue;
        }
        let full = dir.join(&name);
        let Ok(link) = std::fs::symlink_metadata(&full) else { continue };
        if link.file_type().is_symlink() || !link.is_dir() {
            continue;
        }
        if full.join(".git").exists() {
            out.push((full.to_string_lossy().into_owned(), name));
        } else {
            walk(&full, depth + 1, max, out);
        }
    }
}

fn git_dirs(root: &str) -> GitDirs {
    let root = resolve(root);
    if !root.is_dir() {
        return vec![];
    }
    let key = root.to_string_lossy().into_owned();
    if let Some((at, dirs)) = cache().lock().unwrap().get(&key) {
        if at.elapsed() < Duration::from_secs(300) {
            return dirs.clone();
        }
    }
    let mut dirs = vec![];
    if root.join(".git").exists() {
        dirs.push((key.clone(), root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    } else {
        walk(&root, 0, 4, &mut dirs);
    }
    cache().lock().unwrap().insert(key, (Instant::now(), dirs.clone()));
    dirs
}

async fn suggest_dirs(RawQuery(raw): RawQuery) -> Reply {
    let q = super::query_first(raw.as_deref());
    let root = q.get("path").filter(|p| !p.is_empty()).cloned().or_else(|| std::env::var("HOME").ok()).unwrap_or_else(|| "/".into());
    let needle = q.get("q").map(|x| x.to_lowercase()).unwrap_or_default();
    let found = tokio::task::spawn_blocking(move || git_dirs(&root))
        .await
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rows: Vec<Value> = found
        .into_iter()
        .filter(|(p, n)| needle.is_empty() || p.to_lowercase().contains(&needle) || n.to_lowercase().contains(&needle))
        .map(|(path, name)| json!({"path":path,"name":name}))
        .collect();
    Ok(ok(json!(rows)))
}

// ---- avatars: content-addressed `<sha256>.webp` files in `<home>/avatars` ----

fn is_avatar_name(name: &str) -> bool {
    name.strip_suffix(".webp").is_some_and(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// Delete the file once no project row names it. Called after the change that dropped the reference is saved.
fn drop_avatar(c: &Connection, home: &FsPath, name: Option<&str>) {
    let Some(name) = name.filter(|n| is_avatar_name(n)) else { return };
    if c.query_row("SELECT 1 FROM projects WHERE image=?1 LIMIT 1", [name], |_| Ok(())).optional().map(|r| r.is_some()).unwrap_or(true) {
        return;
    }
    let _ = std::fs::remove_file(home.join("avatars").join(name));
}

/// A body over the route's limit is a 413, as Bun.serve answers; a form that does not parse stays a 400.
fn image_failure(e: axum::extract::multipart::MultipartError) -> Failure {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        Failure(StatusCode::PAYLOAD_TOO_LARGE, e.body_text())
    } else {
        bad(e.to_string())
    }
}

async fn upload_image(State(s): State<Server>, Path(name): Path<String>, req: Request) -> Reply {
    let check = name.clone();
    db(s.clone(), move |c| {
        project_json(c, &check)?.map(|_| ()).ok_or_else(|| not_found(format!("Project not found: {check}")))
    })
    .await?;
    let mut form = axum::extract::Multipart::from_request(req, &()).await.map_err(|e| bad(e.to_string()))?;
    let mut bytes: Option<Vec<u8>> = None;
    while let Some(mut field) = form.next_field().await.map_err(image_failure)? {
        // Only a file part counts, as in `form.get("file") instanceof File`.
        if field.name() != Some("file") || field.file_name().is_none() {
            continue;
        }
        let mut data = Vec::new();
        while let Some(chunk) = field.chunk().await.map_err(image_failure)? {
            data.extend_from_slice(&chunk);
            if data.len() > 2_000_000 {
                return Err(bad("Image too large (max 2MB)"));
            }
        }
        bytes = Some(data);
        break;
    }
    let bytes = bytes.ok_or_else(|| bad("Missing file"))?;
    let file = format!("{:x}.webp", <sha2::Sha256 as sha2::Digest>::digest(&bytes));
    let home = s.home.clone();
    let events = s.clone();
    let reply = db(s, move |c| {
        let old: Option<String> = c
            .query_row("SELECT image FROM projects WHERE name=?1", [&name], |r| r.get(0))
            .optional()?
            .ok_or_else(|| not_found(format!("Project not found: {name}")))?;
        let dir = home.join("avatars");
        std::fs::create_dir_all(&dir).map_err(|e| bad(e.to_string()))?;
        let dest = dir.join(&file);
        if !dest.exists() {
            std::fs::write(&dest, &bytes).map_err(|e| bad(e.to_string()))?;
        }
        c.execute("UPDATE projects SET image=?1 WHERE name=?2", params![file, name])?;
        if old.as_deref() != Some(file.as_str()) {
            drop_avatar(c, &home, old.as_deref());
        }
        Ok(ok(project_json(c, &name)?.unwrap_or(Value::Null)))
    })
    .await?;
    changed(&events);
    Ok(reply)
}

async fn delete_image(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    let home = s.home.clone();
    let events = s.clone();
    let reply = db(s, move |c| {
        let old: Option<String> = c
            .query_row("SELECT image FROM projects WHERE name=?1", [&name], |r| r.get(0))
            .optional()?
            .ok_or_else(|| not_found(format!("Project not found: {name}")))?;
        c.execute("UPDATE projects SET image=NULL WHERE name=?1", [&name])?;
        drop_avatar(c, &home, old.as_deref());
        Ok(ok(project_json(c, &name)?.unwrap_or(Value::Null)))
    })
    .await?;
    changed(&events);
    Ok(reply)
}

async fn image(State(s): State<Server>, Path(name): Path<String>) -> Result<Response, Failure> {
    let home = s.home.clone();
    let file = db(s, move |c| {
        Ok(c.query_row("SELECT image FROM projects WHERE name=?1", [&name], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    })
    .await?
    .filter(|f| !f.is_empty())
    .ok_or_else(|| not_found("No image"))?;
    if !is_avatar_name(&file) {
        return Err(bad("Invalid filename"));
    }
    let bytes = tokio::fs::read(home.join("avatars").join(&file)).await.map_err(|_| not_found("No image"))?;
    Ok((
        [(header::CONTENT_TYPE, "image/webp"), (header::CACHE_CONTROL, "public, max-age=31536000, immutable")],
        bytes,
    )
        .into_response())
}
