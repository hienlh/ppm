use rusqlite::{params, params_from_iter, Connection, Transaction};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::Path,
    time::{Duration, UNIX_EPOCH},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Clone)]
pub(crate) struct IndexRow {
    pub project_key: String,
    pub id: String,
    pub scope: String,
    pub path: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub revision: String,
}

#[derive(Debug, Clone)]
pub(crate) struct StoredVector {
    pub project_key: String,
    pub id: String,
    pub revision: String,
    pub vector: Vec<f32>,
}

/// Encodes `f32` vector as little-endian bytes (exact match with JS `Float32Array` buffer).
pub(crate) fn encode_vector(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for &x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

/// Decodes little-endian `f32` bytes written by PPM (TS or Rust).
pub(crate) fn decode_vector(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

pub(crate) fn all_project_keys(root: &Path) -> Vec<String> {
    let mut keys = vec!["global".to_owned()];
    if let Ok(entries) = fs::read_dir(root.join("projects")) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                if let Some(name) = entry.file_name().to_str() {
                    keys.push(name.to_owned());
                }
            }
        }
    }
    keys
}

pub(crate) fn list_active(db: &Connection, keys: &[String]) -> rusqlite::Result<Vec<IndexRow>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; keys.len()].join(",");
    let mut q = db.prepare(&format!(
        "SELECT project_key,id,scope,path,name,description,source,revision FROM memories \
         WHERE archived=0 AND project_key IN ({marks}) ORDER BY updated DESC, id"
    ))?;
    let rows = q.query_map(params_from_iter(keys), |r| {
        Ok(IndexRow {
            project_key: r.get(0)?,
            id: r.get(1)?,
            scope: r.get(2)?,
            path: r.get(3)?,
            name: r.get(4)?,
            description: r.get(5)?,
            source: r.get(6)?,
            revision: r.get(7)?,
        })
    })?;
    rows.collect()
}

pub(crate) fn get_vectors(
    db: &Connection,
    keys: &[String],
    model: &str,
) -> rusqlite::Result<Vec<StoredVector>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; keys.len()].join(",");
    let mut q = db.prepare(&format!(
        "SELECT project_key,id,revision,data FROM vectors WHERE model=? AND project_key IN ({marks})"
    ))?;
    let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(keys.len() + 1);
    args.push(model.to_owned().into());
    args.extend(keys.iter().cloned().map(Into::into));
    let rows = q.query_map(params_from_iter(args), |r| {
        let project_key: String = r.get(0)?;
        let id: String = r.get(1)?;
        let revision: String = r.get(2)?;
        let data: Vec<u8> = r.get(3)?;
        Ok((project_key, id, revision, data))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (project_key, id, revision, data) = row?;
        if let Some(vector) = decode_vector(&data) {
            out.push(StoredVector {
                project_key,
                id,
                revision,
                vector,
            });
        }
    }
    Ok(out)
}

pub(crate) fn put_vector(
    root: &Path,
    project_key: &str,
    id: &str,
    scope: &str,
    model: &str,
    revision: &str,
    vector: &[f32],
) -> Result<()> {
    fs::create_dir_all(root)?;
    let db = Connection::open(root.join("index.db"))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(include_str!("index.sql"))?;
    let data = encode_vector(vector);
    db.execute(
        "INSERT OR REPLACE INTO vectors(id,scope,project_key,model,revision,dims,data) VALUES(?,?,?,?,?,?,?)",
        params![id, scope, project_key, model, revision, vector.len() as i64, data],
    )?;
    Ok(())
}

/// One part of a long note, with the vector of its text.
pub(crate) struct StoredChunk {
    pub project_key: String,
    pub id: String,
    pub revision: String,
    /// Where it starts in the body, in the UTF-16 units `memory_read` counts.
    pub offset: usize,
    pub text: String,
    pub vector: Vec<f32>,
}

/// Replaces a note's parts in one transaction, so a revision is either cut whole or not at all.
pub(crate) fn put_chunks(
    root: &Path,
    project_key: &str,
    id: &str,
    model: &str,
    revision: &str,
    parts: &[(usize, String, Vec<f32>)],
) -> Result<()> {
    fs::create_dir_all(root)?;
    let mut db = Connection::open(root.join("index.db"))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(include_str!("index.sql"))?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM chunks WHERE project_key=? AND id=? AND model=?", params![project_key, id, model])?;
    for (offset, text, vector) in parts {
        tx.execute(
            "INSERT INTO chunks(project_key,id,model,start,text,data) VALUES(?,?,?,?,?,?)",
            params![project_key, id, model, *offset as i64, text, encode_vector(vector)],
        )?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO chunk_sets(project_key,id,model,revision) VALUES(?,?,?,?)",
        params![project_key, id, model, revision],
    )?;
    tx.commit()?;
    Ok(())
}

/// The revision each note was last cut at.
pub(crate) fn chunked(db: &Connection, keys: &[String], model: &str) -> rusqlite::Result<HashMap<(String, String), String>> {
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let marks = vec!["?"; keys.len()].join(",");
    let mut q = db.prepare(&format!(
        "SELECT project_key,id,revision FROM chunk_sets WHERE model=? AND project_key IN ({marks})"
    ))?;
    let args = std::iter::once(model).chain(keys.iter().map(String::as_str));
    let rows = q.query_map(params_from_iter(args), |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?;
    rows.collect()
}

pub(crate) fn get_chunks(db: &Connection, keys: &[String], model: &str) -> rusqlite::Result<Vec<StoredChunk>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; keys.len()].join(",");
    let mut q = db.prepare(&format!(
        "SELECT c.project_key,c.id,s.revision,c.start,c.text,c.data FROM chunks c \
         JOIN chunk_sets s ON s.project_key=c.project_key AND s.id=c.id AND s.model=c.model \
         WHERE c.model=? AND c.project_key IN ({marks}) ORDER BY c.start"
    ))?;
    let args = std::iter::once(model).chain(keys.iter().map(String::as_str));
    let rows = q.query_map(params_from_iter(args), |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)?, r.get(4)?, r.get::<_, Vec<u8>>(5)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (project_key, id, revision, start, text, data) = row?;
        if let Some(vector) = decode_vector(&data) {
            out.push(StoredChunk { project_key, id, revision, offset: start.max(0) as usize, text, vector });
        }
    }
    Ok(out)
}

pub(crate) fn delete_vectors_by_model(root: &Path, model: &str) -> Result<usize> {
    let path = root.join("index.db");
    if !path.is_file() {
        return Ok(0);
    }
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(include_str!("index.sql"))?;
    db.execute("DELETE FROM chunks WHERE model=?", [model])?;
    db.execute("DELETE FROM chunk_sets WHERE model=?", [model])?;
    Ok(db.execute("DELETE FROM vectors WHERE model=?", [model])?)
}

/// `đ`/`Đ` to `d`/`D`: FTS's `remove_diacritics` leaves `đ` alone (it is a letter, not a `d` with a mark), so "đồng bộ" would never
/// meet "dong bo" without it. Applied to indexed text and to queries (`fold` in `memory-index.ts`).
pub(super) fn fold(text: &str) -> String {
    text.replace('đ', "d").replace('Đ', "D")
}

pub(super) fn parse<'a>(text: &'a str, id: &str) -> (Value, &'a str) {
    let text = text.trim_start_matches('\u{feff}');
    let mut fields = serde_json::json!({});
    let mut body = text;
    let mut lines = text.split_inclusive('\n');
    if let Some(open) = lines.next().filter(|s| s.trim_end() == "---") {
        let mut offset = open.len();
        let mut header = String::new();
        for line in lines {
            offset += line.len();
            if line.trim_end() == "---" {
                body = &text[offset..];
                fields = serde_yaml_ng::from_str(&header).unwrap_or(Value::Null);
                break;
            }
            header.push_str(line);
        }
    }
    let name = fields["name"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or(id);
    let description = fields["description"].as_str().unwrap_or_else(|| {
        body.lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("")
    });
    let ty = [&fields["type"], &fields["metadata"]["type"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|v| matches!(*v, "user" | "project" | "feedback" | "reference"))
        .unwrap_or("project");
    let source = fields["source"]
        .as_str()
        .filter(|v| matches!(*v, "claude" | "codex" | "antigravity" | "ppm"))
        .unwrap_or("ppm");
    (
        serde_json::json!({"name":name,"description":description,"type":ty,"source":source,"created":fields["created"],"origin":fields["origin"],"origin_hash":fields["origin_hash"],"updated":fields["updated"].as_str().unwrap_or(""),"archived":fields["archived"]==true || fields["archived"]=="true"}),
        body.trim_end_matches(['\r', '\n']),
    )
}
fn scan(tx: &Transaction<'_>, dir: &Path, key: &str) -> Result<()> {
    let mut q = tx.prepare("SELECT id,rid,mtime,size,path FROM memories WHERE project_key=?")?;
    let mut known = q
        .query_map([key], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (
                    r.get::<_, i64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, i64>(3)? as u64,
                    r.get::<_, String>(4)?,
                ),
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let files = match fs::read_dir(dir) {
        Ok(x) => Some(x),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    for entry in files.into_iter().flatten() {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        let Some(id) = path
            .file_name()
            .and_then(|v| v.to_str())
            .and_then(|v| v.strip_suffix(".md"))
        else {
            continue;
        };
        let Some((file, meta)) = super::bounded::open_regular(&path)? else { continue };
        let mtime = meta.modified()?.duration_since(UNIX_EPOCH)?.as_secs_f64() * 1000.;
        let had = known.remove(id);
        // The path counts too: an index copied from another folder keeps naming the old files.
        if had.as_ref().is_some_and(|(_, m, n, p)| *m == mtime && *n == meta.len() && Path::new(p) == path) {
            continue;
        }
        let text = match super::bounded::read_bounded(file, &meta) {
            Ok(text) => text,
            // A file over the limit is left out of the index (and a row it had goes): one hand-placed giant must not fail every search.
            Err(e) if e.to_string() == super::bounded::TOO_BIG => {
                if let Some(old) = had {
                    known.insert(id.to_owned(), old);
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let (record, body) = parse(&text, id);
        let revision = format!("{:x}", Sha256::digest(text.as_bytes()))[..12].to_owned();
        let scope = if key == "global" { "global" } else { "project" };
        let rid:i64=tx.query_row("INSERT INTO memories(id,scope,project_key,path,name,description,type,source,updated,archived,mtime,size,revision) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(project_key,id) DO UPDATE SET scope=excluded.scope,path=excluded.path,name=excluded.name, description=excluded.description,type=excluded.type,source=excluded.source,updated=excluded.updated,archived=excluded.archived,mtime=excluded.mtime,size=excluded.size,revision=excluded.revision RETURNING rid",params![id,scope,key,path.to_string_lossy(),record["name"].as_str(),record["description"].as_str(),record["type"].as_str(),record["source"].as_str(),record["updated"].as_str(),record["archived"].as_bool(),mtime,meta.len() as i64,revision],|r|r.get(0))?;
        tx.execute("DELETE FROM memories_fts WHERE rowid=?", [rid])?;
        tx.execute(
            "INSERT INTO memories_fts(rowid,name,description,body) VALUES(?,?,?,?)",
            params![
                rid,
                fold(record["name"].as_str().unwrap_or("")),
                fold(record["description"].as_str().unwrap_or("")),
                fold(body)
            ],
        )?;
    }
    for (id, (rid, ..)) in known {
        tx.execute("DELETE FROM memories_fts WHERE rowid=?", [rid])?;
        tx.execute(
            "DELETE FROM vectors WHERE project_key=? AND id=?",
            params![key, id],
        )?;
        tx.execute("DELETE FROM chunks WHERE project_key=? AND id=?", params![key, id])?;
        tx.execute("DELETE FROM chunk_sets WHERE project_key=? AND id=?", params![key, id])?;
        tx.execute("DELETE FROM memories WHERE rid=?", [rid])?;
    }
    Ok(())
}
pub(crate) fn reconcile(root: &Path) -> Result<()> {
    fs::create_dir_all(root)?;
    let mut index = Connection::open(root.join("index.db"))?;
    index.busy_timeout(Duration::from_secs(5))?;
    let tx = index.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch(include_str!("index.sql"))?;
    scan(&tx, &root.join("global"), "global")?;
    match fs::read_dir(root.join("projects")) {
        Ok(dirs) => {
            for dir in dirs {
                let dir = dir?;
                if dir.file_type()?.is_dir() {
                    if let Some(key) = dir.file_name().to_str() {
                        scan(&tx, &dir.path(), key)?;
                    }
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    tx.commit()?;
    Ok(())
}
