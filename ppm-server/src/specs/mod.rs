pub(crate) mod manager_actions;
pub(crate) mod manager_hold;
pub(crate) mod mcp;
mod mcp_failure;
pub(crate) mod read;
mod tasks;
pub(crate) mod testing;
mod submit;
pub(crate) mod scheduler;
#[cfg(test)]
mod manager_review_tests;
#[cfg(test)]
mod stale_binding_tests;
use crate::{
    api::{self, Failure},
    files::project::Project,
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Write,
    path::PathBuf,
};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/specs/{slug}/suite/check",post(testing::suite_route))
        .route("/api/assistant/managers/{name}/spec-actions/{id}/undo", post(submit::undo_action))
        .route("/api/project/{name}/specs/{slug}/undo-manager-approval/{phase}", post(submit::undo_manager))
        .route("/api/project/{name}/specs/{slug}/approve/{phase}", post(submit::approve))
        .route("/api/project/{name}/specs/{slug}/submit/{phase}", post(submit::route))
        .route("/api/project/{name}/specs/{slug}/tasks/{id}/{action}",post(testing::task_route))
        .route("/api/project/{name}/specs/{slug}/tasks/{id}/done", post(tasks::done))
        .route("/api/project/{name}/specs/{slug}/tasks/{id}/start", post(tasks::start))
        .route("/api/project/{name}/specs/{slug}/tasks/{id}/run", post(tasks::run))
        .route("/api/project/{name}/specs/{slug}/request-changes/{phase}", post(request_changes))
        .route("/api/project/{name}/specs/{slug}/checks", axum::routing::put(checks))
        .route("/api/project/{name}/specs/{slug}/run",post(scheduler::run))
        .route("/api/project/{name}/specs/{slug}/stop", post(tasks::stop))
        .route("/api/project/{name}/specs/{slug}/tasks/{id}/reset", post(tasks::reset))
        .route("/api/project/{name}/specs/{slug}/session", post(attach))
        .route("/api/project/{name}/specs", post(create).get(read::list))
        .route(
            "/api/project/{name}/specs/{slug}",
            axum::routing::get(read::get),
        )
}
fn internal(e: impl std::fmt::Display) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}
pub(crate) fn valid(s: &str) -> bool {
    s.len() <= 63
        && s.bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn slug(title: &str) -> String {
    let folded = icu_normalizer::DecomposingNormalizer::new_nfkd().normalize(title);
    let mut out = String::new();
    let mut space = false;
    for c in folded
        .chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
    {
        let c = if matches!(c, 'đ' | 'Đ') {
            'd'
        } else {
            c.to_ascii_lowercase()
        };
        if c.is_ascii_alphanumeric() {
            if space && !out.is_empty() {
                out.push('-');
            }
            out.push(c);
            space = false;
        } else {
            space = true;
        }
    }
    out.truncate(out.len().min(63));
    let v = out.trim_end_matches('-');
    if v.is_empty() {
        "spec".into()
    } else {
        v.into()
    }
}
fn directory(parent: &File, name: &str) -> Result<File, Failure> {
    crate::platform::openat_dir_nofollow(parent, name).map_err(internal)
}
fn reserve(parent: &File, base: &str) -> Result<(String, File), Failure> {
    for n in 1..=1000 {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!("-{n}")
        };
        let candidate = format!("{}{}", &base[..base.len().min(63 - suffix.len())], suffix);
        match crate::platform::mkdirat_mode(parent, candidate.as_str(), 0o755) {
            Ok(()) => {
                let dir = directory(parent, &candidate)?;
                return Ok((candidate, dir));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(internal(e)),
        }
    }
    Err(Failure(
        StatusCode::CONFLICT,
        "No available spec name".into(),
    ))
}
fn field<'a>(b: &'a Value, k: &str) -> &'a str {
    b[k].as_str().unwrap_or("").trim()
}
async fn ensure_project(s: &Server, name: &str) -> Result<(), Failure> {
    let project = name.to_owned();
    api::db(s.clone(), move |db| api::project_path(db, &project).map(|_| ())).await
}

async fn create(
    State(s): State<Server>,
    Path(name): Path<String>,
    raw: Bytes,
) -> Result<(StatusCode, Json<Value>), Failure> {
    let b: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let title: String = field(&b, "title").chars().take(120).collect();
    let view = api::db(s.clone(), move |db| {
        let path = api::project_path(db, &name)?;
        if title.is_empty() {
            return Err(api::bad("A spec needs a title"));
        }
        create_in_project(db, &s, &name, &path, &b, &title)
    })
    .await?;
    Ok((StatusCode::CREATED, api::ok(view)))
}

async fn request_changes(
    State(s): State<Server>,
    Path((name, slug, phase)): Path<(String, String, String)>,
    raw: Bytes,
) -> api::Reply {
    ensure_project(&s, &name).await?;
    if !matches!(phase.as_str(), "requirements" | "design" | "tasks" | "drawing") {
        return Err(api::bad("Unknown phase"));
    }
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let note: String = field(&body, "note").chars().take(4000).collect();
    if note.is_empty() {
        return Err(api::bad("Say what should change"));
    }
    let tell = body["continue"] == true;
    Ok(api::ok(
        request_changes_and_tell(s, name, slug, phase, note, tell).await?,
    ))
}

pub(super) async fn request_changes_and_tell(
    s: Server,
    name: String,
    slug: String,
    phase: String,
    note: String,
    tell: bool,
) -> Result<Value, Failure> {
    let note: String = note.chars().take(4000).collect();
    let entry = json!({"phase":phase,"note":note,"at":format!("{:.3}", jiff::Timestamp::now())});
    let view = tasks::update(s.clone(), name.clone(), slug, move |state| {
        if !state["changeRequests"].is_array() {
            state["changeRequests"] = json!([]);
        }
        let notes = state["changeRequests"].as_array_mut().unwrap();
        notes.push(entry);
        notes.drain(..notes.len().saturating_sub(20));
        true
    })
    .await?;
    if tell {
        if let Some(session) = view["sessionId"].as_str() {
            let file = match phase.as_str() {
                "drawing" => "the UI drawing".to_owned(),
                "requirements" if view["kind"] == "bugfix" => "bugfix.md".to_owned(),
                _ => format!("{phase}.md"),
            };
            let message = format!("Please change {file}: {note}\n\nSubmit it again when it is done.");
            let session = session.to_owned();
            tokio::spawn(async move {
                let _ = crate::chat::socket::send_project_turn(s, name, session, message).await;
            });
        }
    }
    Ok(view)
}

async fn checks(
    State(s): State<Server>,
    Path((name, slug)): Path<(String, String)>,
    raw: Bytes,
) -> api::Reply {
    ensure_project(&s, &name).await?;
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let checks = match body["checks"].as_str() {
        Some("standard") => "standard",
        Some("thorough") => "thorough",
        _ => return Err(api::bad("checks must be standard or thorough")),
    };
    Ok(api::ok(set_checks(s, name, slug, checks).await?))
}

pub(super) async fn set_checks(
    s: Server,
    name: String,
    slug: String,
    checks: &'static str,
) -> Result<Value, Failure> {
    let changed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let changed_flag = changed.clone();
    let view = tasks::update(s.clone(), name.clone(), slug.clone(), move |state| {
        if state["checks"] == checks {
            return false;
        }
        state["checks"] = json!(checks);
        changed_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        true
    })
    .await?;
    if changed.load(std::sync::atomic::Ordering::SeqCst)
        && checks == "thorough"
        && view["current"] == "execution"
        && view["baseline"].is_null()
        && !view["testCommand"].is_null()
    {
        let proj = name.clone();
        if let Ok(path) = api::db(s.clone(), move |db| api::project_path(db, &proj)).await {
            testing::baseline(&s, &name, &slug, &path, &view);
        }
    }
    Ok(view)
}

async fn attach(
    State(s): State<Server>,
    Path((name, slug)): Path<(String, String)>,
    raw: Bytes,
) -> api::Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let session: String = field(&body, "sessionId").chars().take(200).collect();
    Ok(api::ok(attach_session(s, name, slug, session).await?))
}

pub(super) async fn attach_session(
    s: Server,
    name: String,
    slug: String,
    session: String,
) -> Result<Value, Failure> {
    api::db(s.clone(), move |db| {
        let path = api::project_path(db, &name)?;
        if session.is_empty() {
            return Err(api::bad("sessionId is required"));
        }
        let state_lock = lock_state();
        let mut input = read::load(&s, &name, &path, &slug)?;
        let state_dir = state_dir(&s, &path);
        fs::create_dir_all(&state_dir).map_err(internal)?;
        let target = state_dir.join(format!("{slug}.json"));
        let mut previous = match File::open(&target) {
            Ok(mut source) => {
                let mut backup = tempfile::NamedTempFile::new_in(&state_dir).map_err(internal)?;
                std::io::copy(&mut source, &mut backup).map_err(internal)?;
                Some(backup)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(internal(e)),
        };
        input["state"]["sessionId"] = json!(session);
        input["state"]["updatedAt"] = json!(format!("{:.3}", jiff::Timestamp::now()));
        let mut temp = tempfile::NamedTempFile::new_in(&state_dir).map_err(internal)?;
        serde_json::to_writer(&mut temp, &input["state"]).map_err(internal)?;
        let view = tokio::runtime::Handle::current().block_on(read::view(input))?;
        // The binding and the state file go together, in a transaction that holds no render.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO spec_session_bindings(session_id,project,slug,task_id) VALUES(?,?,?,NULL) ON CONFLICT(session_id) DO UPDATE SET project=excluded.project,slug=excluded.slug,task_id=NULL", rusqlite::params![session, name, slug])?;
        temp.persist(&target).map_err(internal)?;
        if let Err(e) = tx.commit() {
            if let Some(backup) = previous.take() {
                backup.persist(&target).map_err(internal)?;
            } else {
                fs::remove_file(&target).map_err(internal)?;
            }
            return Err(e.into());
        }
        drop(state_lock);
        let _ = s.events.send(json!({"type":"spec:changed","projectName":name,"slug":slug}).to_string());
        Ok(view)
    }).await
}

pub(crate) fn create_in_project(
    db: &mut rusqlite::Connection,
    s: &Server,
    name: &str,
    path: &str,
    b: &Value,
    title: &str,
) -> Result<Value, Failure> {
    let project = Project::open(PathBuf::from(&path), &s.home, &name, s.protected.clone())?;
    let project_fd = project.directory(".")?;
    match crate::platform::mkdirat_mode(&project_fd, "specs", 0o755) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(internal(e)),
    }
    let parent = directory(&project_fd, "specs").map_err(|_| {
        Failure(
            StatusCode::FORBIDDEN,
            "specs/ must be a real directory".into(),
        )
    })?;
    let base: String = field(&b, "slug").chars().take(63).collect();
    let base = if valid(&base) { base } else { slug(&title) };
    let kind = match field(&b, "kind") {
        "bugfix" => "bugfix",
        "quick" => "quick",
        _ => "feature",
    };
    let design_first = kind != "bugfix" && field(&b, "workflow") == "design-first";
    let (first, workflow) = if design_first {
        ("design", "design-first")
    } else {
        ("requirements", "requirements-first")
    };
    let checks = if field(&b, "checks") == "thorough" {
        "thorough"
    } else {
        "standard"
    };
    let session: String = field(&b, "sessionId").chars().take(200).collect();
    let state_dir = state_dir(s, path);
    fs::create_dir_all(&state_dir).map_err(internal)?;
    let state_lock = lock_state();
    let binding = if session.is_empty() {
        false
    } else {
        let previous=db.query_row("SELECT slug FROM spec_session_bindings WHERE project=? AND session_id IN (?,(SELECT id FROM codex_sessions WHERE thread_id=?),(SELECT thread_id FROM codex_sessions WHERE id=?))",rusqlite::params![name,session,session,session],|r|r.get::<_,String>(0)).optional()?;
        // Still "driving" a spec only while the spec exists the way `read::load` finds it: its folder
        // is gone when the user deleted it, and the state file in the PPM home outlives that.
        if let Some(bound) = previous.filter(|v| {
            valid(v) && state_dir.join(format!("{v}.json")).is_file() && directory(&parent, v).is_ok()
        }) {
            return Err(Failure(
                StatusCode::CONFLICT,
                format!("This chat already drives the spec \"{bound}\""),
            ));
        }
        true
    };
    let (slug, dir) = reserve(&parent, &base)?;
    let mut reservation = Reservation {
        parent: &parent,
        dir: Some(dir),
        slug: &slug,
        created: Vec::new(),
        committed: false,
    };
    let now = format!("{:.3}", jiff::Timestamp::now());
    let mut state = json!({"version":1,"slug":slug,"title":title,"kind":kind,"workflow":workflow,"checks":checks,"createdAt":now,"updatedAt":now,"approvals":{},"tasks":{}});
    if !session.is_empty() {
        state["sessionId"] = json!(session);
    }
    let mut docs = json!({});
    for phase in ["requirements", "design", "tasks"] {
        let file = if phase == "requirements" && kind == "bugfix" {
            "bugfix"
        } else {
            phase
        };
        let present = phase == first || (kind == "quick" && phase != "requirements");
        let text = if present {
            let template = match file {
                "bugfix" => include_str!("bugfix.md"),
                "requirements" => include_str!("requirements.md"),
                "design" => include_str!("design.md"),
                _ => include_str!("tasks.md"),
            };
            let body = template.replace("${title}", &title);
            let dir_ref = reservation
                .dir
                .as_ref()
                .ok_or_else(|| internal("missing reserved spec directory"))?;
            let mut f = crate::platform::create_new_file_at(dir_ref, &format!("{file}.md"), 0o644)
                .map_err(internal)?;
            reservation.created.push(format!("{file}.md"));
            f.write_all(body.as_bytes()).map_err(internal)?;
            Some(body)
        } else {
            None
        };
        docs[phase] = json!(text);
    }
    let view = tokio::runtime::Handle::current()
        .block_on(read::view(json!({"state": state, "docs": docs})))?;
    let mut temp = tempfile::NamedTempFile::new_in(&state_dir).map_err(internal)?;
    serde_json::to_writer(&mut temp, &state).map_err(internal)?;
    temp.persist(state_dir.join(format!("{slug}.json")))
        .map_err(internal)?;
    if binding {
        let result=db.execute("INSERT INTO spec_session_bindings(session_id,project,slug,task_id) VALUES(?,?,?,NULL) ON CONFLICT(session_id) DO UPDATE SET project=excluded.project,slug=excluded.slug,task_id=NULL",rusqlite::params![session,name,slug]);
        if let Err(e) = result {
            fs::remove_file(state_dir.join(format!("{slug}.json"))).map_err(internal)?;
            return Err(e.into());
        }
    }
    reservation.committed = true;
    drop(state_lock);
    let _ = s
        .events
        .send(json!({"type":"spec:changed","projectName":name,"slug":slug}).to_string());
    Ok(view)
}

struct Reservation<'a> {
    parent: &'a File,
    dir: Option<File>,
    slug: &'a str,
    created: Vec<String>,
    committed: bool,
}
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if let Some(dir) = self.dir.take() {
            for file in &self.created {
                let _ = crate::platform::unlinkat_file(&dir, file.as_str());
            }
            drop(dir);
        }
        let _ = crate::platform::unlinkat_dir(self.parent, self.slug);
    }
}

fn state_dir(s: &Server, path: &str) -> PathBuf {
    s.home
        .join("specs")
        .join(&format!("{:x}", Sha256::digest(path.as_bytes()))[..16])
}

/// When a spec closed: every task it started is done and tasks.md has no required box left unticked; the time is the
/// state's last change. `None` while it is open. The state file names only started tasks, hence the second half.
pub(crate) fn closed_at(s: &Server, path: &str, slug: &str) -> Option<i64> {
    let text = std::fs::read_to_string(state_dir(s, path).join(format!("{slug}.json"))).ok()?;
    let state: serde_json::Value = serde_json::from_str(&text).ok()?;
    let tasks = state["tasks"].as_object().filter(|t| !t.is_empty())?;
    if tasks.values().any(|t| t["status"] != "done") {
        return None;
    }
    let doc = std::fs::read_to_string(std::path::Path::new(path).join("specs").join(slug).join("tasks.md")).ok()?;
    if doc.lines().any(|line| line.trim_start().starts_with("- [ ] ")) {
        return None;
    }
    state["updatedAt"].as_str()?.parse::<jiff::Timestamp>().ok().map(|t| t.as_millisecond())
}

/// One change of a spec's state at a time: each tool reads the state file, renders it (`read::view` runs bun, up to
/// 10 s), and writes it back. This used to be the database's write lock (`BEGIN IMMEDIATE` around the whole step), which
/// made every other write in PPM wait behind a render. Every writer of spec state and of `spec_session_bindings` lives
/// in this module, so an in-process lock keeps them in turn as before; a step's own database writes take a short
/// transaction of their own. Never take it twice on one thread (a step that calls another step drops it first).
static STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(super) fn lock_state() -> std::sync::MutexGuard<'static, ()> {
    STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservation_create_and_rollback_stay_pinned_when_parent_is_swapped() {
        let tmp = tempfile::tempdir().unwrap();
        let orig_specs = tmp.path().join("specs");
        let moved_specs = tmp.path().join("specs_moved");
        fs::create_dir(&orig_specs).unwrap();

        let parent = crate::platform::open_dir_readonly(&orig_specs).unwrap();
        let (slug, dir) = reserve(&parent, "demo").unwrap();
        assert_eq!(slug, "demo");
        let mut reservation = Reservation {
            parent: &parent,
            dir: Some(dir),
            slug: &slug,
            created: Vec::new(),
            committed: false,
        };
        let mut req = crate::platform::create_new_file_at(
            reservation.dir.as_ref().unwrap(),
            "requirements.md",
            0o644,
        )
        .unwrap();
        reservation.created.push("requirements.md".into());
        req.write_all(b"# Spec\n").unwrap();
        drop(req);

        // Rename `specs` away and put a different `specs/demo/requirements.md` at the old path.
        fs::rename(&orig_specs, &moved_specs).unwrap();
        fs::create_dir_all(orig_specs.join("demo")).unwrap();
        fs::write(orig_specs.join("demo/requirements.md"), b"innocent-victim").unwrap();
        fs::write(orig_specs.join("demo/tasks.md"), b"innocent-tasks").unwrap();

        // A second created file before rollback must land in the original moved directory.
        let mut design = crate::platform::create_new_file_at(
            reservation.dir.as_ref().unwrap(),
            "design.md",
            0o644,
        )
        .unwrap();
        reservation.created.push("design.md".into());
        design.write_all(b"# Design\n").unwrap();
        drop(design);
        assert!(moved_specs.join("demo/design.md").is_file());
        assert!(!orig_specs.join("demo/design.md").exists());

        // Dropping an uncommitted Reservation rolls back ONLY inside `specs_moved`, never `specs`.
        drop(reservation);
        assert!(!moved_specs.join("demo").exists());
        assert_eq!(
            fs::read(orig_specs.join("demo/requirements.md")).unwrap(),
            b"innocent-victim"
        );
        assert_eq!(
            fs::read(orig_specs.join("demo/tasks.md")).unwrap(),
            b"innocent-tasks"
        );
    }
}
