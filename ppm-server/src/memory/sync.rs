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
    let result = status::dispatch(&s, json!({"projects":projects})).await?;
    for row in result.0["data"]["results"].as_array().into_iter().flatten() {
        if row["written"].as_u64().unwrap_or(0) + row["archived"].as_u64().unwrap_or(0) > 0 {
            let _=s.events.send(json!({"type":"memory:changed","projectPath":row["projectPath"],"scopes":["project"]}).to_string());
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
fn claude(root: &Path, project: &str, now: &str) -> Result<(Value, usize, usize)> {
    let key = status::project_key(project);
    let dest = root.join("projects").join(key);
    atomic(
        &dest.join("project.json"),
        &json!({"path":project}).to_string(),
    )?;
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
    let mut seen = HashSet::new();
    let mut skipped = Vec::new();
    let (mut redacted, mut written, mut archived) = (0, 0, 0);
    for path in paths {
        let Some(stem) = path.file_stem().and_then(|v| v.to_str()) else {
            continue;
        };
        if stem.eq_ignore_ascii_case("memory") {
            continue;
        }
        let id = format!("claude-{stem}");
        seen.insert(id.clone());
        let text = match read(&path) {
            Ok(t) => t,
            Err(e) => {
                skipped.push(format!("{stem}.md: {e}"));
                continue;
            }
        };
        let hash = format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_owned();
        let (mut record, body) = index::parse(&text, stem);
        let (body, n) = redact::clean(body);
        redacted += n;
        for field in ["name", "description"] {
            let (v, n) = redact::clean(record[field].as_str().unwrap_or(""));
            record[field] = json!(v);
            redacted += n;
        }
        let target = dest.join(format!("{id}.md"));
        let prior = match fs::symlink_metadata(&target) {
            Ok(_) => index::parse(&read(&target)?, &id).0,
            Err(e) if e.kind() == ErrorKind::NotFound => Value::Null,
            Err(e) => return Err(e.into()),
        };
        if !prior.is_null() && prior["source"] != "claude" {
            skipped.push(format!(
                "{id}: a {} memory already has this id",
                prior["source"].as_str().unwrap_or("ppm")
            ));
            continue;
        }
        if prior["origin_hash"] == hash && prior["archived"] != true {
            continue;
        }
        record["created"] = json!(prior["created"].as_str().unwrap_or(now));
        record["source"] = json!("claude");
        record["updated"] =
            json!(jiff::Timestamp::try_from(fs::metadata(&path)?.modified()?)?.to_string());
        record["origin"] = json!(path);
        record["origin_hash"] = json!(hash);
        record.as_object_mut().unwrap().remove("archived");
        atomic(&target, &document(&record, &body)?)?;
        written += 1;
    }
    for path in files(&dest)? {
        let Some(id) = path.file_stem().and_then(|v| v.to_str()) else {
            continue;
        };
        if seen.contains(id) {
            continue;
        }
        let text = read(&path)?;
        let (mut record, body) = index::parse(&text, id);
        if record["source"] == "claude" && record["archived"] != true {
            record["archived"] = json!(true);
            record["updated"] = json!(now);
            atomic(&path, &document(&record, body)?)?;
            archived += 1;
        }
    }
    Ok((
        json!({"count":seen.len(),"syncedAt":now,"redacted":redacted,"skipped":skipped,"error":null}),
        written,
        archived,
    ))
}
pub(super) fn all(root: &Path, projects: &[Value]) -> Result<Value> {
    let path = root.join("sync-status.json");
    let mut file = match fs::symlink_metadata(&path) {
        Ok(_) => serde_json::from_str(&read(&path)?)?,
        Err(e) if e.kind() == ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e.into()),
    };
    let mut results = Vec::new();
    for project in projects.iter().filter_map(Value::as_str) {
        let now = jiff::Timestamp::now().to_string();
        match claude(root,project,&now){
            Ok((status,written,archived))=>{
                let key=status::project_key(project);
                file["projects"][&key]["path"]=json!(project);
                file["projects"][&key]["providers"]["claude"]=status.clone();
                file["providers"]["claude"]=status;
                atomic(&path,&file.to_string())?;
                results.push(json!({"projectPath":project,"written":written,"archived":archived,"ran":{"project":true,"global":false}}));
            }
            Err(e)=>results.push(json!({"projectPath":project,"written":0,"archived":0,"ran":{"project":false,"global":false},"error":e.to_string()}))
        }
    }
    index::reconcile(root)?;
    Ok(json!({"results":results}))
}
