use rusqlite::{params, Connection, Transaction};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{ErrorKind, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, UNIX_EPOCH},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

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
    let mut q = tx.prepare("SELECT id,rid,mtime,size FROM memories WHERE project_key=?")?;
    let mut known = q
        .query_map([key], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (
                    r.get::<_, i64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, i64>(3)? as u64,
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
        let file = match fs::File::options()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            )
            .open(&path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified()?.duration_since(UNIX_EPOCH)?.as_secs_f64() * 1000.;
        let had = known.remove(id);
        if had.is_some_and(|(_, m, n)| m == mtime && n == meta.len()) {
            continue;
        }
        const LIMIT: u64 = 50 * 1024 * 1024;
        if meta.len() > LIMIT {
            return Err("Memory file exceeds 50 MiB".into());
        }
        let mut text = String::new();
        file.take(LIMIT + 1).read_to_string(&mut text)?;
        if text.len() as u64 > LIMIT {
            return Err("Memory file exceeds 50 MiB".into());
        }
        let (record, body) = parse(&text, id);
        let revision = format!("{:x}", Sha256::digest(text.as_bytes()))[..12].to_owned();
        let scope = if key == "global" { "global" } else { "project" };
        let rid:i64=tx.query_row("INSERT INTO memories(id,scope,project_key,path,name,description,type,source,updated,archived,mtime,size,revision) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(project_key,id) DO UPDATE SET name=excluded.name, description=excluded.description,type=excluded.type,source=excluded.source,updated=excluded.updated,archived=excluded.archived,mtime=excluded.mtime,size=excluded.size,revision=excluded.revision RETURNING rid",params![id,scope,key,path.to_string_lossy(),record["name"].as_str(),record["description"].as_str(),record["type"].as_str(),record["source"].as_str(),record["updated"].as_str(),record["archived"].as_bool(),mtime,meta.len() as i64,revision],|r|r.get(0))?;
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
    for (id, (rid, _, _)) in known {
        tx.execute("DELETE FROM memories_fts WHERE rowid=?", [rid])?;
        tx.execute(
            "DELETE FROM vectors WHERE project_key=? AND id=?",
            params![key, id],
        )?;
        tx.execute("DELETE FROM memories WHERE rid=?", [rid])?;
    }
    Ok(())
}
pub(super) fn reconcile(root: &Path) -> Result<()> {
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
