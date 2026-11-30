use super::{index, public, redact, status};
use crate::{api, chat::prepare, Server};
use axum::{extract::State, http::StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub(super) async fn run(State(s): State<Server>) -> api::Reply {
    let projects = api::db(s.clone(), |db| {
        if public(&prepare::config(db)?)["enabled"] != true {
            return Err(api::Failure(
                StatusCode::CONFLICT,
                "PPM memory is off".into(),
            ));
        }
        let mut q = db.prepare("SELECT path FROM projects ORDER BY sort_order,rowid")?;
        let projects = q
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(projects)
    })
    .await?;
    let mut result = status::dispatch(&s, json!({"projects":projects})).await?;
    if let Some(events) = result.0["data"]
        .as_object_mut()
        .and_then(|v| v.remove("events"))
    {
        for event in events.as_array().into_iter().flatten() {
            let _ = s.events.send(event.to_string());
        }
    }
    Ok(result)
}
fn read(path: &Path) -> Result<String> {
    let file = fs::File::options()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err("not a regular file".into());
    }
    let mut text = String::new();
    file.take(50 * 1024 * 1024 + 1).read_to_string(&mut text)?;
    if text.len() > 50 * 1024 * 1024 {
        return Err("Memory exceeds 50 MiB".into());
    }
    Ok(text)
}
fn atomic(path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().ok_or("missing parent")?;
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(text.as_bytes())?;
    temp.persist(path)?;
    Ok(())
}
fn document(fields: &Value, body: &str) -> Result<String> {
    Ok(format!(
        "---\n{}---\n{}\n",
        serde_yaml_ng::to_string(fields)?,
        body.trim_end_matches('\n')
    ))
}
fn files(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(vec![])
        }
        Err(e) => return Err(e.into()),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file()
            && path
                .extension()
                .is_some_and(|v| v.eq_ignore_ascii_case("md"))
        {
            files.push(path)
        }
    }
    files.sort();
    Ok(files)
}
struct Copies<'a> {
    dest: &'a Path,
    source: &'a str,
    now: &'a str,
    seen: HashSet<String>,
    skipped: Vec<String>,
    redacted: usize,
    written: usize,
}
impl<'a> Copies<'a> {
    fn new(dest: &'a Path, source: &'a str, now: &'a str) -> Self {
        Self {
            dest,
            source,
            now,
            seen: HashSet::new(),
            skipped: Vec::new(),
            redacted: 0,
            written: 0,
        }
    }
    fn put(
        &mut self,
        id: &str,
        mut record: Value,
        body: &str,
        hash: &str,
        origin: &str,
        updated: &str,
    ) -> Result<()> {
        if Path::new(id).file_name().and_then(|v| v.to_str()) != Some(id) {
            return Err("Invalid memory id".into());
        }
        if !self.seen.insert(id.into()) {
            return Ok(());
        }
        let (body, n) = redact::clean(body);
        self.redacted += n;
        for field in ["name", "description"] {
            let (v, n) = redact::clean(record[field].as_str().unwrap_or(""));
            record[field] = json!(v);
            self.redacted += n;
        }
        let target = self.dest.join(format!("{id}.md"));
        let prior = match fs::symlink_metadata(&target) {
            Ok(_) => index::parse(&read(&target)?, &id).0,
            Err(e) if e.kind() == ErrorKind::NotFound => Value::Null,
            Err(e) => return Err(e.into()),
        };
        if !prior.is_null() && prior["source"] != self.source {
            self.skipped.push(format!(
                "{id}: a {} memory already has this id",
                prior["source"].as_str().unwrap_or("ppm")
            ));
            return Ok(());
        }
        if prior["origin_hash"] == hash && prior["archived"] != true {
            return Ok(());
        }
        record["created"] = json!(prior["created"].as_str().unwrap_or(self.now));
        record["source"] = json!(self.source);
        record["updated"] = json!(updated);
        record["origin"] = json!(origin);
        record["origin_hash"] = json!(hash);
        record.as_object_mut().unwrap().remove("archived");
        atomic(&target, &document(&record, &body)?)?;
        self.written += 1;
        Ok(())
    }
    fn finish(self, error: Option<String>) -> Result<(Value, usize, usize)> {
        let mut archived = 0;
        if error.is_none() {
            for path in files(self.dest)? {
                let Some(id) = path.file_stem().and_then(|v| v.to_str()) else {
                    continue;
                };
                if self.seen.contains(id) {
                    continue;
                }
                let text = read(&path)?;
                let (mut record, body) = index::parse(&text, id);
                if record["source"] == self.source && record["archived"] != true {
                    record["archived"] = json!(true);
                    record["updated"] = json!(self.now);
                    atomic(&path, &document(&record, body)?)?;
                    archived += 1;
                }
            }
        }
        Ok((
            json!({"count":self.seen.len(),"syncedAt":self.now,"redacted":self.redacted,"skipped":self.skipped,"error":error}),
            self.written,
            archived,
        ))
    }
}
fn claude(copies: &mut Copies<'_>, project: &str) -> Result<()> {
    let home = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".claude"));
    let absolute = fs::canonicalize(project).unwrap_or_else(|_| PathBuf::from(project));
    let slug: String = absolute
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let paths = files(&home.join("projects").join(slug).join("memory"))?;
    for path in paths {
        let Some(stem) = path.file_stem().and_then(|v| v.to_str()) else {
            continue;
        };
        if stem.eq_ignore_ascii_case("memory") {
            continue;
        }
        let id = format!("claude-{stem}");

        let text = match read(&path) {
            Ok(t) => t,
            Err(e) => {
                copies.skipped.push(format!("{stem}.md: {e}"));
                copies.seen.insert(id);
                continue;
            }
        };
        let hash = format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_owned();
        let (record, body) = index::parse(&text, stem);
        let updated = jiff::Timestamp::try_from(fs::metadata(&path)?.modified()?)?.to_string();
        copies.put(&id, record, body, &hash, &path.to_string_lossy(), &updated)?;
    }
    Ok(())
}
mod antigravity;
mod codex;
fn codex_homes() -> Result<Vec<PathBuf>> {
    let mut homes =
        vec![PathBuf::from(std::env::var_os("HOME").ok_or("HOME missing")?).join(".codex")];
    if let Some(path) = std::env::var_os("CODEX_HOME").map(PathBuf::from) {
        if !homes.contains(&path) {
            homes.push(path)
        }
    }
    Ok(homes)
}
fn codex_summary(copies: &mut Copies<'_>) -> Result<()> {
    let homes = codex_homes()?;
    let mut texts = Vec::new();
    let mut paths = Vec::new();
    for home in homes {
        for store in ["memories", "memories_v2"] {
            let source = home.join(store).join("memory_summary.md");
            match fs::symlink_metadata(&source) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
                Ok(_) => {}
            }
            let text = read(&source)?;
            let text = text.trim_start_matches('\u{feff}');
            let body = text
                .split_once('\n')
                .filter(|(header, _)| {
                    header
                        .trim_end()
                        .strip_prefix('v')
                        .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
                })
                .map_or(text, |(_, rest)| rest)
                .trim();
            if !body.is_empty() && !texts.iter().any(|t| t == body) {
                texts.push(body.to_owned());
                paths.push(source.to_string_lossy().into_owned());
            }
        }
    }
    if !texts.is_empty() {
        let body = texts.join("\n\n");
        let description = body
            .lines()
            .find_map(|line| {
                line.strip_prefix('#')
                    .and_then(|v| v.trim_start_matches('#').strip_prefix(' '))
                    .map(str::trim)
            })
            .or_else(|| body.lines().next())
            .unwrap_or("Codex memory summary");
        let record =
            json!({"name":"Codex memory summary","description":description,"type":"project"});
        copies.put(
            "codex-summary",
            record,
            &body,
            &format!("{:x}", Sha256::digest(body.as_bytes())),
            &paths.join(", "),
            copies.now,
        )?;
    }
    Ok(())
}
pub(super) fn all(root: &Path, projects: &[Value]) -> Result<Value> {
    let path = root.join("sync-status.json");
    let mut file = match fs::symlink_metadata(&path) {
        Ok(_) => serde_json::from_str(&read(&path)?)?,
        Err(e) if e.kind() == ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e.into()),
    };
    let mut results = Vec::new();
    let mut events = Vec::new();
    for project in projects.iter().filter_map(Value::as_str) {
        let now = jiff::Timestamp::now().to_string();
        let key = status::project_key(project);
        let dest = root.join("projects").join(&key);
        atomic(
            &dest.join("project.json"),
            &json!({"path":project}).to_string(),
        )?;
        let mut copies = Copies::new(&dest, "claude", &now);
        let error = claude(&mut copies, project).err().map(|e| e.to_string());
        let (status, mut written, mut archived) = copies.finish(error)?;
        file["projects"][&key]["path"] = json!(project);
        file["projects"][&key]["providers"]["claude"] = status.clone();
        file["providers"]["claude"] = status;
        let mut copies = Copies::new(&dest, "codex", &now);
        let error = codex::project(&mut copies, project)
            .err()
            .map(|e| e.to_string());
        let (pstatus, w, a) = copies.finish(error)?;
        file["projects"][&key]["providers"]["codex"] = pstatus.clone();
        written += w;
        archived += a;
        let project_changes = written + archived;
        let mut scopes = Vec::new();
        if project_changes > 0 {
            scopes.push("project");
        }
        let global = results.is_empty();
        if global {
            let dir = root.join("global");
            let mut copies = Copies::new(&dir, "antigravity", &now);
            let error = antigravity::import(&mut copies)
                .err()
                .map(|e| e.to_string());
            let (status, w, a) = copies.finish(error)?;
            file["global"]["providers"]["antigravity"] = status.clone();
            file["providers"]["antigravity"] = status;
            written += w;
            archived += a;
            let mut copies = Copies::new(&dir, "codex", &now);
            let error = codex_summary(&mut copies).err().map(|e| e.to_string());
            let (status, w, a) = copies.finish(error)?;
            file["global"]["providers"]["codex"] = status.clone();
            file["providers"]["codex"] = status;
            written += w;
            archived += a;
        }
        file["providers"]["codex"] =
            status::merged(&pstatus, &file["global"]["providers"]["codex"]);
        if written + archived > project_changes {
            scopes.push("global");
        }
        if !scopes.is_empty() {
            events.push(json!({"type":"memory:changed","projectPath":project,"scopes":scopes}));
        }
        atomic(&path, &file.to_string())?;
        results.push(json!({"projectPath":project,"written":written,"archived":archived,"ran":{"project":true,"global":global}}));
    }
    index::reconcile(root)?;
    Ok(json!({"results":results,"events":events}))
}
