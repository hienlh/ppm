use crate::{
    api::{bad, Failure},
    design_preview::slug_ok,
    files::project::{descriptor_path, Project},
    Server,
};
use axum::http::StatusCode;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs, io::Read, path::Path};

const MAX_BYTES: u64 = 50 * 1024 * 1024;
fn io(e: std::io::Error) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}
fn large() -> Failure {
    Failure(
        StatusCode::CONFLICT,
        "The design is too large to snapshot, so it cannot be shared".into(),
    )
}

pub(crate) fn root(s: &Server, project: &str, slug: &str) -> Result<Project, Failure> {
    if !slug_ok(slug) {
        return Err(bad("Invalid design slug"));
    }
    Project::open(
        Path::new(project).join("designs").join(slug),
        &s.home,
        slug,
        s.protected.clone(),
    )
    .map(Project::confined)
}
#[derive(Default)]
pub(crate) struct Tree {
    files: Vec<(String, Vec<u8>)>,
    bytes: u64,
}
impl Tree {
    fn walk(&mut self, root: &Project, rel: &str, depth: usize) -> Result<(), Failure> {
        if depth > 32 {
            return Err(Failure(
                StatusCode::FORBIDDEN,
                "Design tree nests deeper than 32 levels".into(),
            ));
        }
        let dir = root.directory(rel)?;
        let mut entries = fs::read_dir(descriptor_path(&dir))
            .map_err(io)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io)?;
        entries.sort_by_cached_key(|e| {
            e.file_name()
                .to_string_lossy()
                .encode_utf16()
                .collect::<Vec<_>>()
        });
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if depth == 0 && name == ".design" {
                continue;
            }
            let path = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            let kind = e.file_type().map_err(io)?;
            if kind.is_dir() {
                self.walk(root, &path, depth + 1)?;
            }
            if kind.is_file() {
                let file = root.file(&path)?;
                if self.files.len() >= 5000
                    || file.metadata().map_err(io)?.len() > MAX_BYTES - self.bytes
                {
                    return Err(large());
                }
                let mut bytes = Vec::new();
                file.take(MAX_BYTES - self.bytes + 1)
                    .read_to_end(&mut bytes)
                    .map_err(io)?;
                self.bytes += bytes.len() as u64;
                if self.bytes > MAX_BYTES {
                    return Err(large());
                }
                self.files.push((path, bytes));
            }
        }
        Ok(())
    }
    pub(crate) fn read(root: &Project) -> Result<Self, Failure> {
        let mut tree = Self::default();
        tree.walk(root, "", 0)?;
        Ok(tree)
    }
    fn hash(&self) -> String {
        let mut hash = Sha256::new();
        for (name, bytes) in &self.files {
            hash.update(format!(
                "{name}\0{}\0{:x}\n",
                bytes.len(),
                Sha256::digest(bytes)
            ));
        }
        format!("{:x}", hash.finalize())
    }
    pub(super) fn write(&self, to: &Path) -> Result<(), Failure> {
        fs::create_dir(to).map_err(io)?;
        for (rel, data) in &self.files {
            let path = to.join(rel);
            fs::create_dir_all(path.parent().unwrap()).map_err(io)?;
            fs::write(path, data).map_err(io)?;
        }
        Ok(())
    }
    pub(super) fn diff(&self, new: &Self) -> Value {
        let before: HashMap<_, _> = self.files.iter().map(|(n, b)| (n, b)).collect();
        let after: HashMap<_, _> = new.files.iter().map(|(n, b)| (n, b)).collect();
        let mut changes = Vec::new();
        for (key, data) in &after {
            match before.get(key) {
                None => changes.push((0, *key)),
                Some(old) if old != data => changes.push((1, *key)),
                _ => {}
            }
        }
        for key in before.keys() {
            if !after.contains_key(key) {
                changes.push((2, *key));
            }
        }
        changes.sort_by(|(a, x), (b, y)| {
            (*a == 2)
                .cmp(&(*b == 2))
                .then_with(|| x.encode_utf16().cmp(y.encode_utf16()))
        });
        let truncated = changes.len() > 200;
        let mut groups = [Vec::new(), Vec::new(), Vec::new()];
        for (k, n) in changes.into_iter().take(200) {
            groups[k].push(n);
        }
        json!({"added":groups[0],"changed":groups[1],"removed":groups[2],"truncated":truncated})
    }
}
pub(super) fn history(root: &Project) -> Result<Vec<Value>, Failure> {
    let dir = match root.directory(".design/history") {
        Ok(d) => d,
        Err(e) if e.0 == StatusCode::NOT_FOUND => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let valid = regex::Regex::new(r"^\d{8}-\d{6}-[0-9a-f]{4}$").unwrap();
    let mut out = Vec::new();
    for item in fs::read_dir(descriptor_path(&dir)).map_err(io)? {
        let item = item.map_err(io)?;
        let id = item.file_name().to_string_lossy().into_owned();
        if !valid.is_match(&id) || !item.file_type().map_err(io)?.is_dir() {
            continue;
        }
        let Some(v) =
            super::links::read_json(root, &format!(".design/history/{id}/meta.json"), 65536)
        else {
            continue;
        };
        if v["id"] == id
            && v["createdAt"]
                .as_str()
                .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                .is_some()
            && matches!(
                v["reason"].as_str(),
                Some("manual" | "pre-restore" | "turn" | "before-edit")
            )
            && v["fileCount"].is_number()
            && v["bytes"].is_number()
            && v["treeHash"].as_str().is_some_and(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
        {
            out.push(v);
        }
    }
    out.sort_by_cached_key(|v| {
        std::cmp::Reverse((
            v["createdAt"]
                .as_str()
                .unwrap()
                .parse::<jiff::Timestamp>()
                .unwrap(),
            v["id"].as_str().unwrap().to_owned(),
        ))
    });
    Ok(out)
}
pub(crate) fn take(
    db: &rusqlite::Connection,
    project: &str,
    slug: &str,
    root: &Project,
    tree: &Tree,
    reason: &str,
    source: Option<&str>,
) -> Result<String, Failure> {
    let hash = tree.hash();
    let prev = history(root)?;
    let mut millis = jiff::Timestamp::now().as_millisecond();
    if let Some(last) = prev.first() {
        if last["treeHash"] == hash && last["reason"] != "before-edit" {
            return Ok(last["id"].as_str().unwrap().into());
        }
        millis = millis.max(
            last["createdAt"]
                .as_str()
                .unwrap()
                .parse::<jiff::Timestamp>()
                .unwrap()
                .as_millisecond()
                + 1,
        );
    }
    for dir in [".design", ".design/history"] {
        if let Err(e) = root.create(dir, true) {
            root.directory(dir).map_err(|_| e)?;
        }
    }
    let dot = root.directory(".design")?;
    let ignore = descriptor_path(&dot).join(".gitignore");
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(ignore)
    {
        Ok(mut f) => std::io::Write::write_all(&mut f, b"*\n").map_err(io)?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(io(e)),
    }
    let dir = root.directory(".design/history")?;
    let hist = descriptor_path(&dir);
    let stamp = jiff::Timestamp::from_millisecond(millis).map_err(|e| bad(e.to_string()))?;
    let id = loop {
        let id = format!(
            "{}-{}",
            stamp.strftime("%Y%m%d-%H%M%S"),
            &uuid::Uuid::new_v4().simple().to_string()[..4]
        );
        if !hist.join(&id).try_exists().map_err(io)? {
            break id;
        }
    };
    let staging = tempfile::Builder::new()
        .prefix(".tmp-")
        .tempdir_in(&hist)
        .map_err(io)?;
    tree.write(&staging.path().join("files"))?;
    // Written the way TS prints it: this key order, two-space indent, a trailing newline.
    let mut fields: Vec<(&str, Value)> = vec![("id", json!(id)), ("reason", json!(reason)), ("createdAt", json!(format!("{stamp:.3}")))];
    if let Some(target) = source {
        fields.push((if reason == "turn" { "sessionId" } else { "restoreOf" }, json!(target)));
    }
    fields.extend([("fileCount", json!(tree.files.len())), ("bytes", json!(tree.bytes)), ("treeHash", json!(hash))]);
    let body: Vec<String> = fields.iter().map(|(k, v)| format!("  {}: {}", json!(k), v)).collect();
    fs::write(staging.path().join("meta.json"), format!("{{\n{}\n}}\n", body.join(",\n"))).map_err(io)?;
    fs::rename(staging.path(), hist.join(&id)).map_err(io)?;
    super::links::schema(db)?;
    let mut stmt=db.prepare("SELECT DISTINCT snapshot_id FROM design_share_links WHERE project_path=? AND slug=? AND revoked_at IS NULL")?;
    let mut keep = stmt
        .query_map(rusqlite::params![project, slug], |r| r.get::<_, String>(0))?
        .collect::<Result<std::collections::HashSet<_>, _>>()?;
    if let Some(id) = source.filter(|_|reason=="pre-restore") {
        keep.insert(id.to_owned());
    }
    let mut normal = 1;
    let mut edits = 0;
    for meta in prev {
        let over = if meta["reason"] == "before-edit" {
            edits += 1;
            edits > 30
        } else {
            normal += 1;
            normal > 100
        };
        let old = meta["id"].as_str().unwrap();
        if over && !keep.contains(old) {
            root.remove(&format!(".design/history/{old}"))?;
        }
    }
    Ok(id)
}

pub(crate) async fn after_turn(s:Server, project:String, slug:String, session:String) {
    let guard=s.design_comments.lock(&project,&slug).await;
    let state=s.clone();
    let path=project.clone();
    let design=slug.clone();
    let snapshot=crate::api::db(s.clone(),move|db|{
        crate::design_comments::resolve_design_dir(&state,&path,&design)
            .map_err(|e|Failure(StatusCode::from_u16(e.status).unwrap_or(StatusCode::BAD_REQUEST),e.message))?;
        let root=root(&state,&path,&design)?;
        super::restore::recover(&root)?;
        let tree=Tree::read(&root)?;
        take(db,&path,&design,&root,&tree,"turn",Some(&session))
    }).await;
    drop(guard);
    if let Err(e)=snapshot {plog!(Warn, "design-share", "", "Design turn snapshot failed: {}", e.1);}
    crate::design_crud::after_turn(&s,&project,&slug).await;
}
