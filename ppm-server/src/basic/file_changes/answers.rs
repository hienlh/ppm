use super::{comparison, now, record_name, Session};
use crate::{api::Failure, files::project::Project};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::{Path, PathBuf}};

pub(super) fn dir(s: &Session) -> PathBuf {
    s.home.join("session-baselines").join(&s.id)
}

fn files(s: &Session, path: &str) -> [PathBuf;2] {
    let mark = dir(s).join("reviewed").join(record_name(path));
    let blocks = mark.with_extension("blocks.json");
    [mark,blocks]
}

pub(super) fn kept(s: &Session, path: &str, base: &str) -> BTreeSet<String> {
    let key = Path::new(&record_name(path)).with_extension("blocks.json");
    for id in &s.chain {
        let file = s.home.join("session-baselines").join(id).join("reviewed").join(&key);
        let Some(value) = fs::read(file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else {continue};
        if let (Some(hash),Some(keys)) = (value["baseHash"].as_str(),value["kept"].as_array()) {
            if hash != base {break;}
            return keys.iter().filter_map(|v|v.as_str().map(str::to_owned)).collect();
        }
    }
    BTreeSet::new()
}

pub(super) fn records(s: &Session, path: &str) -> Value {
    json!(files(s,path).map(|p|fs::read_to_string(p).ok()))
}

pub(super) fn write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(data)?;
    tmp.persist(path)?;
    Ok(())
}

fn current(s: &Session, reader: &Project, path: &str) -> Value {
    comparison::compare(s,reader,Path::new(path),false).ok().flatten().unwrap_or(Value::Null)
}

pub(super) fn keep(s: &Session, reader: &Project, path: &str, input: &Value, keep: bool, entries: &mut Vec<Value>) -> Value {
    let mut mark = Value::Null;
    let Some(mut file) = comparison::evaluate(s,reader,Path::new(path),true,Some(&mut mark)).ok().flatten() else {
        return json!({"path":path,"stale":true,"file":null});
    };
    let original = file.as_object_mut().unwrap().remove("original").unwrap();
    file.as_object_mut().unwrap().remove("modified");
    let stale = ||json!({"path":path,"stale":true,"file":file});
    let failed = ||json!({"path":path,"error":"Could not save the answer","file":file});
    if file["version"] != input["version"] { return stale(); }
    let before = records(s,path);
    if let Some(blocks) = file["blocks"].as_array() {
        let all: BTreeSet<_> = blocks.iter().filter_map(|b|b["key"].as_str()).collect();
        let keys: Vec<_> = input["keys"].as_array().map(|a|a.iter().take(super::MAX_KEYS).filter_map(Value::as_str).filter(|s|!s.is_empty()).collect()).unwrap_or_else(||all.iter().copied().collect());
        if keep && keys.iter().any(|k|!all.contains(k)) {return stale();}
        let mut kept: BTreeSet<_> = blocks.iter().filter(|b|b["kept"]==true).filter_map(|b|b["key"].as_str()).collect();
        for k in keys { if keep {kept.insert(k);} else {kept.remove(k);} }
        if !keep && file["reviewed"] == true {super::clear_mark(s,path);}
        let hash = format!("{:x}",Sha256::digest(original.as_str().unwrap_or("")));
        let answer = json!({"path":path,"baseHash":hash,"kept":kept,"at":now()});
        if write(&files(s,path)[1],answer.to_string().as_bytes()).is_err() {return failed();}
        if !all.is_empty() && all == kept && !super::write_mark(s,path,&mark) {return failed();}
    } else {
        if input.get("keys").is_some() {return stale();}
        if keep && !super::write_mark(s,path,&mark) {return failed();}
        if !keep {super::clear_mark(s,path);}
    }
    entries.push(json!({"path":path,"records":{"before":before,"after":records(s,path)}}));
    json!({"path":path,"file":current(s,reader,path)})
}

pub(super) fn journal(s: &Session,entries: &[Value]) -> Option<String> {
    if entries.is_empty() {return None;}
    let id = uuid::Uuid::new_v4().to_string();
    let value = json!({"id":id,"entries":entries,"createdAt":now()});
    write(&dir(s).join("undo").join(format!("{id}.json")),value.to_string().as_bytes()).ok()?;
    Some(id)
}

pub(super) fn state(reader:&Project,path:&str) -> Result<Option<Vec<u8>>,Failure> {
    use std::io::Read;
    let f = match reader.file(path) {
        Ok(f)=>f,
        Err(Failure(axum::http::StatusCode::NOT_FOUND,_))=>return Ok(None),
        Err(e)=>return Err(e),
    };
    let mut bytes = Vec::new();
    const LIMIT:u64 = 64*1024*1024;
    f.take(LIMIT+1).read_to_end(&mut bytes).map_err(|e|Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR,e.to_string()))?;
    if bytes.len() as u64 > LIMIT {return Err(crate::api::bad("This file is too large to revert."));}
    Ok(Some(bytes))
}

pub(super) fn revert(s:&Session,reader:&Project,named:&[(String,&Value)]) -> Value {
    let undo = dir(s).join("undo");
    let id = uuid::Uuid::new_v4().to_string();
    let mut entries = Vec::new();
    let mut indices = Vec::new();
    let mut results = Vec::new();
    let mut blob_paths = Vec::new();
    let mut journal_ok = true;
    for (path,input) in named {
        let Some(mut file) = comparison::compare(s,reader,Path::new(path),true).ok().flatten() else {
            results.push(json!({"path":path,"stale":true,"file":null})); continue;
        };
        let base = file.as_object_mut().unwrap().remove("original").unwrap();
        let now = file.as_object_mut().unwrap().remove("modified").unwrap();
        let old = base.as_str().unwrap();
        let new = now.as_str().unwrap();
        let at = results.len();
        results.push(json!({"path":path,"file":file}));
        if file["version"] != input["version"] {results[at]["stale"] = json!(true);continue;}
        let target = if let Some(keys) = input["keys"].as_array() {
            let Some(blocks) = file["blocks"].as_array() else {results[at]["error"] = json!("This file can only be reverted whole.");continue;};
            let Some(text) = comparison::revert_text(old,new,blocks,keys) else {results[at]["stale"]=json!(true);continue;};
            (file["status"]!="added" || !text.is_empty()).then(||text.into_bytes())
        } else if file["status"]=="added" { None }
        else if file["binary"]==true || file["tooLarge"]==true {
            results[at]["error"]=json!("There is no copy of this file from before to put back.");continue;
        } else {Some(old.as_bytes().to_vec())};
        if old.contains('\u{fffd}') || input.get("keys").is_some() && new.contains('\u{fffd}') {
            results[at]["error"]=json!("This file is not plain UTF-8 text, so it can only be reverted by hand.");continue;
        }
        let before = match state(reader,path) { Ok(b)=>b,Err(e)=>{results[at]["error"]=json!(e.1);continue;} };
        if file["binary"]!=true && file["tooLarge"]!=true && before.as_deref().unwrap_or_default()!=new.as_bytes() {results[at]["stale"]=json!(true);continue;}
        let i=entries.len();
        for (suffix,bytes) in [("before",&before),("after",&target)] {
            if let Some(bytes)=bytes {
                let p=undo.join(format!("{id}.{i}.{suffix}"));
                journal_ok &= write(&p,bytes).is_ok();
                blob_paths.push(p);
            }
        }
        let rec=records(s,path);
        indices.push(at);
        entries.push(json!({"path":path,"records":{"before":rec,"after":rec},"revert":{"blob":i,"before":before.is_some(),"after":target.is_some()}}));
    }
    if entries.is_empty() {return json!({"files":results});}
    let record_path=undo.join(format!("{id}.json"));
    let record=|entries:&[Value]|json!({"id":id,"entries":entries,"createdAt":now()}).to_string();
    if !journal_ok || write(&record_path,record(&entries).as_bytes()).is_err() {
        for p in blob_paths {let _=fs::remove_file(p);}
        for at in indices {results[at]["error"]=json!("What Undo needs could not be saved, so nothing was written.");}
        return json!({"files":results});
    }
    let mut written=Vec::new();
    for (i,(at,e)) in indices.into_iter().zip(entries.iter()).enumerate() {
        let path=e["path"].as_str().unwrap();
        let read=|suffix:&str| -> std::io::Result<Option<Vec<u8>>> {
            (e["revert"][suffix]==true).then(||fs::read(undo.join(format!("{id}.{i}.{suffix}")))).transpose()
        };
        let (Ok(before),Ok(after))=(read("before"),read("after")) else {results[at]["error"]=json!("Could not read Undo journal");continue;};
        if state(reader,path).ok()!=Some(before) {results[at]["stale"]=json!(true);continue;}
        match reader.replace_reviewed_file(path,after.as_deref()) {
            Ok(())=>{written.push(e.clone());results[at]["file"]=current(s,reader,path);}
            Err(e)=>results[at]["error"]=json!(e.1),
        }
    }
    if written.is_empty() {
        let _=fs::remove_file(record_path);
        for p in blob_paths {let _=fs::remove_file(p);}
        return json!({"files":results});
    }
    if written.len()!=entries.len() {let _=write(&record_path,record(&written).as_bytes());}
    json!({"files":results,"undoId":id})
}

pub(super) fn undo(s: &Session, reader: &Project, id: &str) -> Result<Value,Failure> {
    let path = dir(s).join("undo").join(format!("{id}.json"));
    let Some(record) = fs::read(&path).ok().and_then(|b|serde_json::from_slice::<Value>(&b).ok()) else {return Ok(json!({"stale":true,"files":[]}));};
    let Some(entries) = record["entries"].as_array() else {
        let message = if record.get("entries").is_none() {
            "undefined is not an object (evaluating 'record.entries.entries')"
        } else if record["entries"].is_null() {
            "null is not an object (evaluating 'record.entries.entries')"
        } else {
            "record.entries.entries is not a function"
        };
        return Err(Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR,message.into()));
    };
    let states = || entries.iter().map(|e| {
        let p=e["path"].as_str().unwrap_or("");
        json!({"path":p,"file":current(s,reader,p)})
    }).collect::<Vec<_>>();
    if entries.iter().any(|e|!e["revert"].is_object() && e["path"].as_str().is_none_or(|p|records(s,p)!=e["records"]["after"])) {
        return Ok(json!({"stale":true,"files":states()}));
    }
    let error = |e:std::io::Error|Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR,e.to_string());
    let mut writes=Vec::new();
    for (n,e) in entries.iter().enumerate().filter(|(_,e)|e["revert"].is_object()) {
        let p=e["path"].as_str().ok_or_else(||crate::api::bad("Invalid undo journal"))?;
        let index=e["revert"]["blob"].as_u64().unwrap_or(n as u64);
        let blob=|suffix:&str| (e["revert"][suffix]==true).then(||fs::read(dir(s).join("undo").join(format!("{id}.{index}.{suffix}")))).transpose().map_err(error);
        let (before,after)=(blob("before")?,blob("after")?);
        let actual=state(reader,p)?;
        if actual==before {continue;}
        if actual!=after {return Ok(json!({"stale":true,"files":states()}));}
        writes.push((p,after,before));
    }
    for (i,(p,after,before)) in writes.iter().enumerate() {
        let result = if state(reader,p).ok()==Some(after.clone()) {reader.replace_reviewed_file(p,before.as_deref())} else {Err(crate::api::bad("File changed during Undo"))};
        if let Err(err)=result {
            for (p,after,before) in writes[..i].iter().rev() {
                if state(reader,p).ok()==Some(before.clone()) { reader.replace_reviewed_file(p,after.as_deref())?; }
            }
            return Err(err);
        }
    }
    for e in entries {
        if records(s,e["path"].as_str().unwrap())!=e["records"]["after"] {continue;}
        for (i,p) in files(s,e["path"].as_str().unwrap()).iter().enumerate() {
            if let Some(text) = e["records"]["before"][i].as_str() {write(p,text.as_bytes()).map_err(error)?;}
            else if let Err(err) = fs::remove_file(p) {if err.kind()!=std::io::ErrorKind::NotFound {return Err(error(err));}}
        }
    }
    fs::remove_file(path).map_err(error)?;
    for entry in fs::read_dir(dir(s).join("undo")).map_err(error)?.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&format!("{id}.")) {fs::remove_file(entry.path()).map_err(error)?;}
    }
    Ok(json!({"files":states()}))
}
