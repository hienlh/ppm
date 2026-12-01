//! A chat session's file changes: the list, one file's diff, reviewed marks, answers, undo, turn reverts and the turn list.
//!
//! ppm-rs keeps no "before" copy of a file when a tool writes it (see docs/deviations.md), so every session it runs has an empty
//! list and nothing to answer. The routes answer exactly what the reference answers for such a session: the checks on the
//! session and the body, then "no change" for every file. A file that WOULD be compared (a "before" copy somebody placed in the
//! session's folder, or a path inside a git repository) needs the reference's line diff, change blocks and edit history, which
//! are not ported: that request is answered 501 rather than with a guess. So are an Undo whose journal exists and a turn list or
//! revert for a session that has a transcript. Review marks are the one write done here: unmarking a file.
use super::resolve;
use crate::api::{bad, db, ok, project_path, Failure};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::path::{Path as FsPath, PathBuf};

const MAX_PATHS: usize = 500;
const MAX_KEYS: usize = 2000;
const MAX_ANCESTORS: usize = 20;
const CRASH: &str = "\0crash";
const ANSWER_ERROR: &str = "answer must be keep, open or revert, and files must name each file's path and version";
mod turn_calls;
mod comparison;

pub fn routes() -> Router<Server> {
    const B: &str = "/api/project/{name}/chat/sessions/{id}/file-changes";
    Router::new()
        .route(B, post(list))
        .route(&format!("{B}/diff"), get(diff))
        .route(&format!("{B}/reviewed"), post(reviewed))
        .route(&format!("{B}/answer"), post(answer))
        .route(&format!("{B}/undo"), post(undo))
        .route(&format!("{B}/revert-turn"), post(revert_turn))
        .route(&format!("{B}/turns"), get(turns))
}

fn unsupported() -> Failure {
    Failure(StatusCode::NOT_IMPLEMENTED, "Feature unavailable in this build".into())
}

/// Hono's answer to a handler that threw: a bare 500.
fn crash() -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, CRASH.into())
}

fn finish(result: Result<Value, Failure>) -> Response {
    match result {
        Ok(v) => ok(v).into_response(),
        Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, m)) if m == CRASH => (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response(),
        Err(f) => f.into_response(),
    }
}

/// What `await c.req.json().catch(() => default)` leaves: the default object for a body that does not parse, and a crash on the
/// first property read when it parses to `null`.
fn body_of(bytes: &Bytes) -> Result<Map<String, Value>, Failure> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Null) => Err(crash()),
        Ok(Value::Object(map)) => Ok(map),
        _ => Ok(Map::new()),
    }
}

fn valid(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id != "." && id != ".." && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn record_name(path: &str) -> String {
    format!("{:x}.json", Sha256::digest(path.as_bytes()))
}

fn keeps_writes(home: &FsPath, id: &str) -> bool {
    std::fs::read_dir(home.join("session-baselines").join(id))
        .map(|dir| dir.flatten().any(|e| e.file_name() == "history" || e.file_name().as_encoded_bytes().ends_with(b".json")))
        .unwrap_or(false)
}

struct Session {
    project_path: String,
    id: String,
    chain: Vec<String>,
    home: PathBuf,
    codex: bool,
}

/// The session as this project's, or the refusal: invalid id 400, another project's 404, and one PPM has no record of passes only
/// while PPM keeps nothing of its writes (nor of a session it was branched from).
fn session(c: &rusqlite::Connection, home: &FsPath, name: &str, id: &str) -> Result<Session, Failure> {
    let project_path = project_path(c, name)?;
    if !valid(id) {
        return Err(bad("Invalid session id"));
    }
    let owner: Option<String> = c.query_row("SELECT project FROM chat_sessions WHERE id=?", [id], |r| r.get(0)).optional()?;
    let mut chain = vec![id.to_string()];
    for depth in 0..MAX_ANCESTORS {
        let parent: Option<String> = c.query_row("SELECT parent FROM chat_branches WHERE child=?", [&chain[depth]], |r| r.get(0)).optional()?;
        match parent {
            Some(parent) if valid(&parent) && !chain.contains(&parent) => chain.push(parent),
            _ => break,
        }
    }
    let missing = || Failure(StatusCode::NOT_FOUND, "Session not found".into());
    match &owner {
        Some(project) if project != name => return Err(missing()),
        None if chain.iter().any(|i| keeps_writes(home, i)) => return Err(missing()),
        _ => (),
    }
    let codex: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?)", [id], |r| r.get(0))?;
    Ok(Session { project_path, id: id.to_string(), chain, home: home.to_path_buf(), codex })
}

fn resolve_in(project: &str, raw: &str) -> PathBuf {
    resolve(&PathBuf::from(project).join(raw).to_string_lossy())
}

fn inside(project: &str, path: &FsPath) -> bool {
    path.starts_with(resolve(project))
}

/// Whether the session changed `path`. `Ok(false)` is the reference's "no change"; a file that would need a comparison is not ported.
fn changed(s: &Session, path: &FsPath) -> Result<bool, Failure> {
    let text = path.to_string_lossy();
    let kept = s.chain.iter().any(|id| s.home.join("session-baselines").join(id).join(record_name(&text)).exists());
    if kept {
        return Err(unsupported());
    }
    if !inside(&s.project_path, path) {
        return Ok(false);
    }
    let mut dir = path.parent().map(FsPath::to_path_buf);
    while let Some(d) = dir {
        if d.join(".git").exists() {
            return Err(unsupported());
        }
        dir = d.parent().map(FsPath::to_path_buf);
    }
    Ok(false)
}

fn recorded_paths(s: &Session) -> Vec<String> {
    let mut out = Vec::new();
    for id in s.chain.iter().rev() {
        let Ok(dir) = std::fs::read_dir(s.home.join("session-baselines").join(id)) else { continue };
        for entry in dir.flatten() {
            if !entry.file_name().as_encoded_bytes().ends_with(b".json") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
            if let Some(path) = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("path")?.as_str().map(str::to_string)) {
                out.push(path);
            }
        }
    }
    out
}

fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items.iter().filter_map(|v| v.as_str().map(str::to_string)).take(MAX_PATHS).collect(),
        _ => Vec::new(),
    }
}

async fn list(State(server): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Response {
    let home = server.home.clone();
    let guard = server.protected.clone();
    finish(
        db(server, move |c| {
            let s = session(c, &home, &name, &id)?;
            let body = body_of(&body)?;
            let mut seen = std::collections::HashSet::new();
            let mut candidates = recorded_paths(&s);
            candidates.extend(strings(body.get("paths")));
            let reader = crate::files::project::Project::system(&home,guard)?;
            let mut files = Vec::new();
            for raw in candidates.iter().filter(|p| !p.is_empty()) {
                let path = resolve_in(&s.project_path, raw);
                if seen.insert(path.clone()) {
                    if let Ok(Some(change)) = comparison::compare(&s,&reader,&path,false) {
                        files.push(change);
                    }
                }
            }
            Ok(json!({"files":files}))
        })
        .await,
    )
}

async fn diff(State(server): State<Server>, Path((name, id)): Path<(String, String)>, RawQuery(raw): RawQuery) -> Response {
    let home = server.home.clone();
    let guard = server.protected.clone();
    finish(
        db(server, move |c| {
            let s = session(c, &home, &name, &id)?;
            let query = super::query_first(raw.as_deref());
            let Some(path) = query.get("path").filter(|p| !p.is_empty()) else { return Err(bad("path is required")) };
            let reader = crate::files::project::Project::system(&home,guard)?;
            comparison::compare(&s,&reader,&resolve_in(&s.project_path,path),true)?
                .ok_or_else(|| Failure(StatusCode::NOT_FOUND,"This session has no change to that file".into()))
        })
        .await,
    )
}

fn now() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Unmark a file: only when a mark is in force along the lineage; writes a `cleared` record so a parent's mark stays hidden.
fn clear_mark(s: &Session, path: &str) -> bool {
    let Some(mark) = s.chain.iter().find_map(|id| has_record_in(s, id, path)) else { return false };
    if mark.get("cleared").is_some_and(|c| !c.is_null() && c != &Value::Bool(false)) {
        return false;
    }
    let record = json!({"path":path,"existed":false,"cleared":true,"markedAt":now()});
    write_mark(s,path,&record)
}

fn write_mark(s: &Session,path: &str,record: &Value) -> bool {
    let dir = s.home.join("session-baselines").join(&s.id).join("reviewed");
    if std::fs::create_dir_all(&dir).is_err() { return false; }
    let Ok(mut tmp) = tempfile::NamedTempFile::new_in(&dir) else { return false };
    serde_json::to_writer(&mut tmp,record).is_ok() && tmp.persist(dir.join(record_name(path))).is_ok()
}

fn has_record_in(s: &Session, id: &str, path: &str) -> Option<Value> {
    let text = std::fs::read_to_string(s.home.join("session-baselines").join(id).join("reviewed").join(record_name(path))).ok()?;
    let record: Value = serde_json::from_str(&text).ok()?;
    (record.get("path").is_some_and(Value::is_string) && record.get("existed").is_some_and(Value::is_boolean)).then_some(record)
}

async fn reviewed(State(server): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Response {
    let home = server.home.clone();
    let guard = server.protected.clone();
    finish(
        db(server, move |c| {
            let s = session(c, &home, &name, &id)?;
            let body = body_of(&body)?;
            let (Some(Value::Array(files)), Some(Value::Bool(mark))) = (body.get("files"), body.get("reviewed")) else {
                return Err(bad("files and reviewed are required"));
            };
            let reader = crate::files::project::Project::system(&home,guard)?;
            let named: Vec<_> = files
                .iter()
                .filter_map(|f| {
                    let (path, version) = (f.get("path")?.as_str()?, f.get("version")?);
                    (!path.is_empty()).then_some((path,version.as_str()?))
                })
                .take(MAX_PATHS)
                .collect();
            let (mut updated, mut stale) = (Vec::new(), Vec::new());
            for (raw,version) in named {
                let path = resolve_in(&s.project_path, raw).to_string_lossy().into_owned();
                if !*mark {
                    if clear_mark(&s, &path) {
                        updated.push(path);
                    }
                    continue;
                }
                let mut record = Value::Null;
                let compared = comparison::evaluate(&s,&reader,FsPath::new(&path),false,Some(&mut record));
                if compared.ok().flatten().is_some_and(|v| v["version"] == version) && write_mark(&s,&path,&record) {
                    updated.push(path);
                } else { stale.push(path); }
            }
            Ok(json!({"updated":updated,"stale":stale}))
        })
        .await,
    )
}

/// The files of an answer, or None when one of them does not name a file and a version.
fn answer_files(value: Option<&Value>) -> Option<Vec<String>> {
    let Some(Value::Array(files)) = value else { return None };
    if files.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for f in files.iter().take(MAX_PATHS) {
        let path = f.get("path").and_then(Value::as_str).filter(|p| !p.is_empty())?;
        f.get("version")?.as_str()?;
        match f.get("keys") {
            None => (),
            Some(Value::Array(keys)) => {
                if !keys.iter().take(MAX_KEYS).any(|k| k.as_str().is_some_and(|k| !k.is_empty())) {
                    return None;
                }
            }
            Some(_) => return None,
        }
        out.push(path.to_string());
    }
    Some(out)
}

async fn answer(State(server): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Response {
    let home = server.home.clone();
    finish(
        db(server, move |c| {
            let s = session(c, &home, &name, &id)?;
            let body = body_of(&body)?;
            let files = answer_files(body.get("files"));
            let kind = body.get("answer").and_then(Value::as_str).filter(|a| ["keep", "open", "revert"].contains(a));
            let (Some(_), Some(files)) = (kind, files) else { return Err(bad(ANSWER_ERROR)) };
            let mut named: Vec<String> = Vec::new();
            for raw in files {
                let path = resolve_in(&s.project_path, &raw).to_string_lossy().into_owned();
                if !named.contains(&path) {
                    named.push(path);
                }
            }
            let mut out = Vec::new();
            for path in named {
                changed(&s, FsPath::new(&path))?;
                out.push(json!({"path":path,"stale":true,"file":null}));
            }
            Ok(json!({"files":out}))
        })
        .await,
    )
}

async fn undo(State(server): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Response {
    let home = server.home.clone();
    finish(
        db(server, move |c| {
            let s = session(c, &home, &name, &id)?;
            let body = body_of(&body)?;
            let Some(undo_id) = body.get("undoId").and_then(Value::as_str).filter(|u| !u.is_empty()) else { return Err(bad("undoId is required")) };
            let shaped = undo_id.len() == 36 && undo_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-');
            if shaped && home.join("session-baselines").join(&s.id).join("undo").join(format!("{undo_id}.json")).exists() {
                return Err(unsupported());
            }
            Ok(json!({"stale":true,"files":[]}))
        })
        .await,
    )
}

async fn revert_turn(State(server): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Response {
    let home = server.home.clone();
    finish(
        db(server, move |c| {
            let s = session(c, &home, &name, &id)?;
            let body = body_of(&body)?;
            let calls = strings(body.get("calls")).into_iter().filter(|c| !c.is_empty()).count();
            let apply_ok = match body.get("apply") {
                None => true,
                Some(Value::Array(files)) => files.iter().take(MAX_PATHS).all(|f| f.get("path").and_then(Value::as_str).is_some_and(|p| !p.is_empty()) && f.get("version").is_some_and(Value::is_string)),
                Some(_) => false,
            };
            if calls == 0 || !apply_ok {
                return Err(bad("calls must name the turn's calls, and apply each file's path and version"));
            }
            let history = home.join("session-baselines").join(&s.id).join("history");
            if history.read_dir().is_ok_and(|mut entries| entries.any(|entry| {
                entry.is_ok_and(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
            })) {
                return Err(unsupported());
            }
            Ok(json!({"files":[]}))
        })
        .await,
    )
}

async fn turns(State(server): State<Server>, Path((name, id)): Path<(String, String)>, RawQuery(raw): RawQuery) -> Response {
    let (home, shared) = (server.home.clone(), server.clone());
    finish(
        db(server, move |c| {
            let s = session(c, &home, &name, &id)?;
            let query = super::query_first(raw.as_deref());
            let provider = query.get("providerId").filter(|p| !p.is_empty()).cloned().unwrap_or_else(|| (if s.codex { "codex" } else { "claude" }).to_string());
            let messages=match provider.as_str() {
                "claude"=>super::turns::session_file(&s.project_path,&s.id).ok()
                    .map(|p|crate::chat::history::parse_transcript(&shared,&p,&s.id)).transpose()?
                    .flatten().map(|(messages,_)|messages).unwrap_or_default(),
                "codex"=>crate::chat::rollout::read(&shared,&name,&s.id)?,
                _=>Vec::new(),
            };
            let limit=query.get("limit").and_then(|s|s.trim().parse::<f64>().ok())
                .filter(|n|n.is_finite() && *n>=1. && n.fract()==0.).map_or(20,|n|n.min(50.) as usize);
            Ok(turn_calls::summarize(&messages,limit))
        })
        .await,
    )
}
