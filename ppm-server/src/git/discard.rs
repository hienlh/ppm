use super::*;
use axum::response::{IntoResponse, Response};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{OpenOptionsExt, PermissionsExt},
    },
    path::Path as Dir,
};
const FILE_LIMIT: u64 = 20 * 1024 * 1024;
fn failure(e: impl ToString) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}
fn conflict(e: impl Into<String>) -> Failure {
    Failure(StatusCode::CONFLICT, e.into())
}

// Keep the directory open while reading or replacing its final entry.
struct Target {
    _parent: fs::File,
    path: PathBuf,
}
fn target(root: &Dir, name: &str) -> Result<Option<Target>, Failure> {
    hunks::check_path(name)?;
    if name.split(['/', '\\']).next() == Some(".git") {
        return Err(failure(format!("Refusing to touch \"{name}\".")));
    }
    let full = root.join(name);
    let parent = match fs::File::open(full.parent().ok_or_else(|| failure("Missing parent"))?) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failure(e)),
    };
    let fd = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()));
    let real = fs::read_link(&fd).map_err(failure)?;
    if !real.starts_with(root) || real.starts_with(root.join(".git")) {
        return Err(failure(format!("\"{name}\" is outside the repository.")));
    }
    let basename = full
        .file_name()
        .ok_or_else(|| failure("Missing filename"))?;
    Ok(Some(Target {
        path: fd.join(basename),
        _parent: parent,
    }))
}
fn snapshot(root: &Dir, name: &str) -> Result<(Value, Option<Vec<u8>>), Failure> {
    let missing = || Ok((json!({"kind":"missing"}), None));
    let Some(slot) = target(root, name)? else {
        return missing();
    };
    let meta = match fs::symlink_metadata(&slot.path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return missing(),
        Err(e) => return Err(failure(e)),
    };
    if meta.is_symlink() {
        return Ok((
            json!({"kind":"link","target":fs::read_link(slot.path).map_err(failure)?}),
            None,
        ));
    }
    if !meta.is_file() || meta.len() > FILE_LIMIT {
        return Ok((Value::Null, None));
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(
            rustix::fs::OFlags::NOFOLLOW.bits() as i32 | rustix::fs::OFlags::NONBLOCK.bits() as i32,
        )
        .open(slot.path)
        .map_err(failure)?;
    let meta = file.metadata().map_err(failure)?;
    if !meta.is_file() {
        return Ok((Value::Null, None));
    }
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(failure)?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Ok((Value::Null, None));
    }
    Ok((
        json!({"kind":"file","mode":meta.permissions().mode()&0o777,"sha":format!("{:x}",Sha256::digest(&bytes))}),
        Some(bytes),
    ))
}
fn summary(entry: &Value) -> Value {
    let mut v = entry["summary"].clone();
    if let Some(h) = entry.get("hunks") {
        v["hunks"] = h.clone()
    }
    v
}
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
async fn save(s: Server, path: &Dir, entry: &Value) -> Result<(), Failure> {
    let repo = path.to_string_lossy().into_owned();
    let id = entry["summary"]["id"].as_str().unwrap().to_owned();
    let at = entry["summary"]["createdAt"].as_i64().unwrap();
    let raw = entry.to_string();
    api::db(s,move|db|{let tx=db.transaction()?;tx.execute("INSERT INTO git_discards(repo,id,at,entry) VALUES(?,?,?,?) ON CONFLICT(repo,id) DO UPDATE SET entry=excluded.entry",rusqlite::params![repo,id,at,raw])?;
        tx.execute("DELETE FROM git_discards WHERE repo=?1 AND (at<?2 OR id IN (SELECT id FROM git_discards WHERE repo=?1 ORDER BY at DESC,rowid DESC LIMIT -1 OFFSET 100))",rusqlite::params![repo,now().saturating_sub(86400000)])?;
        tx.commit()?;Ok(())}).await
}
async fn forget(s: Server, path: &Dir, id: &str) -> Result<(), Failure> {
    let path = path.to_string_lossy().into_owned();
    let id = id.to_owned();
    api::db(s, move |db| {
        db.execute(
            "DELETE FROM git_discards WHERE repo=? AND id=?",
            rusqlite::params![path, id],
        )?;
        Ok(())
    })
    .await
}
pub(super) async fn list(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s.clone(), name, &q)
        .await?
        .to_string_lossy()
        .into_owned();
    api::db(s, move |db| {
        db.execute(
            "DELETE FROM git_discards WHERE repo=? AND at<?",
            rusqlite::params![path, now().saturating_sub(86400000)],
        )?;
        let mut st =
            db.prepare("SELECT entry FROM git_discards WHERE repo=? ORDER BY at DESC,rowid DESC")?;
        let mut out = vec![];
        for r in st.query_map([path], |r| r.get::<_, String>(0))? {
            out.push(summary(&serde_json::from_str(&r?)?))
        }
        Ok(api::ok(json!(out)))
    })
    .await
}
async fn discard_files(path: &Dir, files: &[&str]) -> Result<(), Failure> {
    let list = git(path, &["ls-files", "--others", "--exclude-standard", "-z"]).await?;
    let untracked = list
        .split_terminator('\0')
        .collect::<std::collections::HashSet<_>>();
    let (mut tracked, mut new) = (
        vec!["--literal-pathspecs", "checkout", "--"],
        vec!["--literal-pathspecs", "clean", "-f", "-e", "!.*", "--"],
    );
    for f in files {
        if untracked.contains(*f) {
            new.push(f)
        } else {
            tracked.push(f)
        }
    }
    if tracked.len() > 3 {
        git(path, &tracked).await?;
    }
    if new.len() > 6 {
        git(path, &new).await?;
    }
    Ok(())
}
pub(super) async fn discard(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
    Json(b): Json<Value>,
) -> Result<Response, Failure> {
    let path = repo(s.clone(), name.clone(), &q)
        .await?
        .canonicalize()
        .map_err(failure)?;
    let _lock = s.discards.lock().await;
    let by_hunk = uri.path().ends_with("/discard-hunks");
    let files = if by_hunk {
        vec![b["path"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| bad("Missing: path"))?]
    } else {
        b["files"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| bad("Missing: files"))?
            .iter()
            .map(|v| v.as_str().ok_or_else(|| bad("Invalid file path")))
            .collect::<Result<Vec<_>, _>>()?
    };
    let result=async{
        let mut entries=vec![];let mut skipped=vec![];let mut total=0usize;
        for file in &files{
            let (before,data)=snapshot(&path,file)?;
            if before.is_null() || data.as_ref().is_some_and(|v|v.len()+total>100*1024*1024){skipped.push(*file);continue}
            total+=data.as_ref().map_or(0,Vec::len);
            entries.push(json!({"path":file,"before":before,"bytes":data.map(|d|STANDARD.encode(d))}));
        }
        let id=uuid::Uuid::new_v4().to_string();
        let sum=json!({"id":id,"kind":if by_hunk{"hunks"}else{"files"},"createdAt":now(),"paths":entries.iter().map(|r|&r["path"]).collect::<Vec<_>>()});
        let mut entry=json!({"summary":sum,"files":entries});
        if !skipped.is_empty(){entry["summary"]["skipped"]=json!(skipped)}
        let patch=if by_hunk{let (bytes,lines)=hunks::discard_patch(&path,files[0],&b).await?;entry["hunks"]=lines;Some(bytes)}else{None};
        save(s.clone(),&path,&entry).await?;
        let outcome=if let Some(bytes)=patch{hunks::apply_bytes(&path,&bytes,false,true).await}else{discard_files(&path,&files).await};
        let mut changed=false;
        for f in entry["files"].as_array_mut().unwrap(){
            let (after,_)=snapshot(&path,f["path"].as_str().unwrap())?;changed|=after!=f["before"];f["after"]=after;
        }
        if let Err(e)=outcome{
            if changed{save(s.clone(),&path,&entry).await?}else{forget(s.clone(),&path,&id).await?}
            return Ok((e.0,Json(json!({"ok":false,"error":e.1,"undo":if changed{summary(&entry)}else{Value::Null}}))).into_response())
        }
        save(s.clone(),&path,&entry).await?;
        Ok(api::ok(json!({"discarded":if by_hunk{json!(files[0])}else{json!(files)},"undo":summary(&entry)})).into_response())
    }.await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":path}).to_string());
    result
}
pub(super) async fn undo(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    Json(b): Json<Value>,
) -> Reply {
    let path = repo(s.clone(), name.clone(), &q)
        .await?
        .canonicalize()
        .map_err(failure)?;
    let _lock = s.discards.lock().await;
    let id = b["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Missing: id"))?;
    if uuid::Uuid::parse_str(id).is_err() {
        return Err(conflict("Unknown discard."));
    }
    let key = path.to_string_lossy().into_owned();
    let key_id = id.to_owned();
    let entry = api::db(s.clone(), move |db| {
        Ok(db
            .query_row(
                "SELECT entry FROM git_discards WHERE repo=? AND id=? AND at>=?",
                rusqlite::params![key, key_id, now().saturating_sub(86400000)],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    })
    .await?
    .ok_or_else(|| conflict("This discard can no longer be undone."))?;
    let entry: Value = serde_json::from_str(&entry)?;
    let result=async{
        let mut restore=vec![];
        for f in entry["files"].as_array().unwrap(){
            let file=f["path"].as_str().unwrap();let (current,_)=snapshot(&path,file)?;
            if current==f["before"] && (!entry["summary"]["kind"].eq("hunks")){continue}
            let safe=if let Some(after)=f.get("after"){!current.is_null() && *after==current}else{
                current["kind"]=="missing" || git(&path,&["--literal-pathspecs","status","--porcelain","--untracked-files=all","--ignored","--",file]).await?.lines().all(|l|l.as_bytes().get(1)==Some(&b' '))
            };
            if !safe{return Err(conflict(if entry["summary"]["kind"]=="hunks"{format!("{file} was edited after this change was discarded, so it cannot be put back.")}else{format!("{file} changed after it was discarded, so Undo would overwrite that. Nothing was restored.")}))}
            restore.push((file,f));
        }
        for (file,f) in restore{
            let slot=target(&path,file)?.ok_or_else(||conflict(format!("Parent of {file} is missing.")))?;
            match f["before"]["kind"].as_str(){
                Some("missing")=>{if let Err(e)=fs::remove_file(&slot.path){if e.kind()!=std::io::ErrorKind::NotFound{return Err(failure(e))}}}
                Some("file")=>{
                    let bytes=STANDARD.decode(f["bytes"].as_str().unwrap_or("")).map_err(failure)?;
                    let mut tmp=tempfile::NamedTempFile::new_in(slot.path.parent().unwrap()).map_err(failure)?;
                    tmp.write_all(&bytes).map_err(failure)?;
                    tmp.as_file().set_permissions(fs::Permissions::from_mode(f["before"]["mode"].as_u64().unwrap() as u32)).map_err(failure)?;
                    tmp.persist(&slot.path).map_err(failure)?;
                }
                Some("link")=>{
                    let tmp=slot.path.with_file_name(uuid::Uuid::new_v4().to_string());
                    std::os::unix::fs::symlink(f["before"]["target"].as_str().unwrap(),&tmp).map_err(failure)?;
                    if let Err(e)=fs::rename(&tmp,&slot.path){let _=fs::remove_file(tmp);return Err(failure(e))}
                }
                _=>return Err(failure("Invalid discard record"))
            }
        }
        forget(s.clone(),&path,id).await?;
        Ok(api::ok(json!({"paths":entry["summary"]["paths"]})))
    }.await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":path}).to_string());
    result
}
