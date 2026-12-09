//! Where a design's comments live and the one door every change goes through.
//!
//! `designs/<slug>/.design/comments.json` is `{ "version": 1, "comments": [...] }`. It sits in a
//! folder an agent can write to, so it is read as untrusted: every entry is re-validated and
//! capped, and a file that does not parse reads as empty after a copy is kept as
//! `comments.json.bak`.
//!
//! Every change runs under the design's lock ([`with_design`]) so two devices commenting at once
//! cannot lose each other's write. Restore-journal recovery (TS `withRecoveredDesign`) is not
//! here yet: the restore feature lands in its own slice, and `with_design` is the single entry
//! point where `recover_restore_journal(design_dir)` belongs (marked below).
use super::model::{parse_stored, refuse, refuse_plain, Comment, Refusal, MAX_COMMENTS};
use crate::{api::Failure, design_preview::slug_ok, files::project::Project, Server};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_STORED_ROOTS: usize = MAX_COMMENTS + super::model::MAX_GUEST;
pub const COMMENTS_FILE: &str = "comments.json";

impl From<Failure> for Refusal {
    fn from(f: Failure) -> Self {
        refuse_plain(f.0.as_u16(), "EFS", f.1)
    }
}
impl From<std::io::Error> for Refusal {
    fn from(e: std::io::Error) -> Self {
        let status = match e.kind() {
            std::io::ErrorKind::NotFound => 404,
            std::io::ErrorKind::PermissionDenied => 403,
            _ => 500,
        };
        refuse_plain(status, "EFS", e.to_string())
    }
}

#[derive(Default)]
struct Inner {
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    revisions: Mutex<HashMap<String, u64>>,
    pub(super) parsed: Mutex<Vec<(PathBuf, Stamp, Arc<Vec<Comment>>)>>,
    pub(super) boot: String,
    notifier: super::notify::Notifier,
}
#[derive(Clone)]
pub struct State(Arc<Inner>);
impl Default for State {
    fn default() -> Self {
        Self(Arc::new(Inner {
            boot: uuid::Uuid::new_v4().simple().to_string()[..16].to_owned(),
            ..Default::default()
        }))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Stamp {
    pub mtime_ns: i128,
    pub size: i64,
    pub ino: u64,
    pub revision: u64,
}

fn key(project: &str, slug: &str) -> String {
    format!("{project}::{slug}")
}
impl State {
    pub fn revision(&self, project: &str, slug: &str) -> u64 {
        *self.0.revisions.lock().unwrap().get(&key(project, slug)).unwrap_or(&0)
    }
    fn bump(&self, project: &str, slug: &str) {
        *self.0.revisions.lock().unwrap().entry(key(project, slug)).or_default() += 1;
    }
    pub fn notifier(&self) -> &super::notify::Notifier {
        &self.0.notifier
    }
    pub fn boot(&self) -> &str {
        &self.0.boot
    }
    pub fn parsed(&self) -> &Mutex<Vec<(PathBuf, Stamp, Arc<Vec<Comment>>)>> {
        &self.0.parsed
    }
    /// The design's one lock, shared by comments, snapshots, restore and share-link
    /// re-pinning, so none of them reads a design another is rewriting. Take it BEFORE any
    /// database transaction, never while holding one.
    pub async fn lock(&self, project: &str, slug: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let m = {
            let mut map = self.0.locks.lock().unwrap();
            // An entry nobody holds or waits for is dropped, so the map tracks designs in use.
            map.retain(|_, v| Arc::strong_count(v) > 1);
            map.entry(key(project, slug)).or_default().clone()
        };
        m.lock_owned().await
    }
}

pub(crate) fn private(s: &Server, p: &Path) -> bool {
    crate::storage::platform_win::path_starts_with(p, &s.home)
        || p.components().any(|c| {
            let s = c.as_os_str().to_string_lossy();
            if cfg!(windows) {
                matches!(
                    s.to_ascii_lowercase().as_str(),
                    ".ppm" | ".ppm-rs" | ".ppm-backups" | ".ppm-rs-backups" | ".cloudflared"
                )
            } else {
                matches!(
                    s.as_ref(),
                    ".ppm" | ".ppm-rs" | ".ppm-backups" | ".ppm-rs-backups" | ".cloudflared"
                )
            }
        })
}
pub(crate) fn design_path_refusal(m: &str) -> Refusal {
    refuse(403, "EDESIGNPATH", m)
}
pub(crate) fn lstat(p: &Path) -> Result<Option<fs::Metadata>, Refusal> {
    match fs::symlink_metadata(p) {
        Ok(m) => Ok(Some(m)),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) || (cfg!(unix) && e.raw_os_error() == Some(20)) =>
        {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

/// `designs/<slug>/` as a real path: valid slug, no symlinked `designs/` or design folder,
/// real paths inside the project and outside the PPM directory.
pub fn resolve_design_dir(s: &Server, project: &str, slug: &str) -> Result<PathBuf, Refusal> {
    if !slug_ok(slug) {
        return Err(refuse(400, "EBADSLUG", "Invalid design slug"));
    }
    let project = PathBuf::from(project);
    if !project.is_absolute() || private(s, &project) {
        return Err(refuse(403, "EFS", "Access denied"));
    }
    let missing = || refuse(404, "ENOENT", format!("Design not found: {slug}"));
    let root = project.join("designs");
    let st = lstat(&root)?.ok_or_else(missing)?;
    if crate::storage::platform_win::is_symlink_or_reparse(&st) || !st.is_dir() {
        return Err(design_path_refusal("designs/ must be a real directory"));
    }
    let (real_project, real_root) = (fs::canonicalize(&project)?, fs::canonicalize(&root)?);
    if !crate::storage::platform_win::path_starts_with(&real_root, &real_project)
        || private(s, &real_root)
    {
        return Err(design_path_refusal("designs/ resolves outside the project"));
    }
    let dir = real_root.join(slug);
    let st = lstat(&dir)?.ok_or_else(missing)?;
    if crate::storage::platform_win::is_symlink_or_reparse(&st) {
        return Err(design_path_refusal("A design folder may not be a symlink"));
    }
    if !st.is_dir() {
        return Err(missing());
    }
    let real = fs::canonicalize(&dir)?;
    if real == real_root || !crate::storage::platform_win::path_starts_with(&real, &real_root) {
        return Err(design_path_refusal("Design folder resolves outside designs/"));
    }
    if private(s, &real) {
        return Err(design_path_refusal("Design folder is not allowed"));
    }
    Ok(real)
}

/// Runs `f` on a design under its lock, after resolving (and guarding) its folder. The entry
/// point for every operation that changes a design's `.design/` data.
pub async fn with_design<T: Send + 'static>(
    s: &Server,
    project: &str,
    slug: &str,
    f: impl FnOnce(&Server, &Path) -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    let _held = s.design_comments.lock(project, slug).await;
    let (server, project, slug) = (s.clone(), project.to_owned(), slug.to_owned());
    tokio::task::spawn_blocking(move || {
        let dir = resolve_design_dir(&server, &project, &slug)?;
        // TS `withRecoveredDesign`: finish a restore that was interrupted before reading anything.
        let root = crate::design_share::snapshots::root(&server, &project, &slug).map_err(|e| refuse(e.0.as_u16(), "EFS", e.1))?;
        crate::design_share::restore::recover(&root).map_err(|e| refuse(e.0.as_u16(), "EFS", e.1))?;
        f(&server, &dir)
    })
    .await
    .map_err(|e| refuse(500, "EFAIL", e.to_string()))?
}

/// The design's lock for a request that knows the project by name (snapshots, restore and
/// share links). Looked up before the caller opens its transaction.
pub async fn lock_by_name(s: &Server, name: &str, slug: &str) -> Result<tokio::sync::OwnedMutexGuard<()>, crate::api::Failure> {
    let n = name.to_owned();
    let path = crate::api::db(s.clone(), move |c| crate::api::project_path(c, &n)).await?;
    Ok(s.design_comments.lock(&path, slug).await)
}

/// A comment change was made: bump the revision and tell every open PPM.
pub async fn changed(s: &Server, project: &str, slug: &str) {
    s.design_comments.bump(project, slug);
    let path = project.to_owned();
    let name = crate::api::db(s.clone(), move |c| {
        Ok(c.query_row("SELECT name FROM projects WHERE path=?1", [path], |r| r.get::<_, String>(0)).ok())
    })
    .await
    .ok()
    .flatten();
    if let Some(name) = name {
        let _ = s.events.send(
            json!({"type":"design:comments_changed","projectName":name,"slug":slug}).to_string(),
        );
    }
}

fn dot_design(s: &Server, dir: &Path) -> Result<Option<PathBuf>, Refusal> {
    let _ = s;
    let dot = dir.join(".design");
    match lstat(&dot)? {
        None => Ok(None),
        Some(m) if crate::storage::platform_win::is_symlink_or_reparse(&m) || !m.is_dir() => {
            Err(design_path_refusal(".design must be a real directory"))
        }
        Some(_) => Ok(Some(dot)),
    }
}
fn project_of(s: &Server, dir: &Path) -> Result<Project, Refusal> {
    Ok(Project::open(dir.to_path_buf(), &s.home, ".design", s.protected.clone())?.confined())
}

pub fn read_comments(s: &Server, dir: &Path) -> Result<Vec<Comment>, Refusal> {
    let Some(dot) = dot_design(s, dir)? else { return Ok(vec![]) };
    let path = dot.join(COMMENTS_FILE);
    if lstat(&path)?.is_none() {
        return Ok(vec![]);
    }
    let parsed = (|| -> Result<Value, String> {
        let file = project_of(s, dir)
            .map_err(|r| r.message)?
            .file(".design/comments.json")
            .map_err(|f| f.1)?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if meta.len() > MAX_FILE_BYTES {
            return Err("file too large".into());
        }
        let mut bytes = vec![];
        file.take(MAX_FILE_BYTES).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        let text = String::from_utf8(bytes).map_err(|_| "not UTF-8".to_string())?;
        serde_json::from_str(&text).map_err(|e| e.classify_name())
    })();
    let value = match parsed {
        Ok(v) => v,
        Err(why) => {
            log_warn!("design", "{} is unreadable ({why}); keeping a .bak and starting empty", path.display());
            let bak = path.with_extension("json.bak");
            if let Err(e) = fs::copy(&path, &bak) {
                log_error!("design", "could not back up {}: {e}; the next comment saved replaces it", path.display());
            }
            return Ok(vec![]);
        }
    };
    let list = value.get("comments").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut out: Vec<Comment> = vec![];
    for raw in list.iter().take(MAX_STORED_ROOTS) {
        if let Some(c) = parse_stored(raw) {
            if !out.iter().any(|x| x.id == c.id) {
                out.push(c);
            }
        }
    }
    Ok(out)
}

trait Classify {
    fn classify_name(&self) -> String;
}
impl Classify for serde_json::Error {
    fn classify_name(&self) -> String {
        format!("{:?}", self.classify())
    }
}

pub fn write_comments(s: &Server, dir: &Path, comments: &[Comment]) -> Result<(), Refusal> {
    let text = format!("{}\n", serde_json::to_string_pretty(&json!({"version":1,"comments":comments}))?);
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(refuse(409, "ETOOMANY", "This design's comments are at their size limit; delete resolved threads first"));
    }
    let project = project_of(s, dir)?;
    if dot_design(s, dir)?.is_none() {
        project.create(".design", true)?;
    }
    if lstat(&dir.join(".design/.gitignore"))?.is_none() {
        project.write(".design/.gitignore", "*\n".as_bytes())?;
    }
    project.write(".design/comments.json", text.as_bytes())?;
    Ok(())
}
impl From<serde_json::Error> for Refusal {
    fn from(e: serde_json::Error) -> Self {
        refuse(500, "EFAIL", e.to_string())
    }
}

/// The file's stamp for ETag and cache decisions (`stat` only).
pub fn stamp(s: &Server, project: &str, slug: &str, dir: &Path) -> Stamp {
    let revision = s.design_comments.revision(project, slug);
    let path = dir.join(".design").join(COMMENTS_FILE);
    match fs::symlink_metadata(&path) {
        Ok(m) => {
            #[cfg(unix)]
            let ino = {
                use std::os::unix::fs::MetadataExt;
                m.ino()
            };
            #[cfg(not(unix))]
            let ino = crate::storage::platform_win::file_stat_nofollow(&path)
                .map(|st| st.ino)
                .unwrap_or(0);
            Stamp {
                mtime_ns: crate::storage::platform_win::mtime_ns_i128(&m),
                size: m.len() as i64,
                ino,
                revision,
            }
        }
        Err(_) => Stamp { mtime_ns: 0, size: -1, ino: 0, revision },
    }
}
