use crate::{
    api::{self, bad, Failure},
    design_preview::slug_ok,
    files::project::Project,
    Server,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::PathBuf,
};

fn now() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}
fn code(s: &Server, id: &str, v: i64) -> Result<String, Failure> {
    let path = s.home.join("design-share.key");
    if !path.exists() {
        let mut tmp = tempfile::NamedTempFile::new_in(&*s.home).map_err(|e| bad(e.to_string()))?;
        for _ in 0..2 {
            tmp.write_all(uuid::Uuid::new_v4().as_bytes())
                .map_err(|e| bad(e.to_string()))?;
        }
        if let Err(e) = tmp.persist_noclobber(&path) {
            if e.error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(bad(e.error.to_string()));
            }
        }
    }
    let file = crate::platform::open_regular_nofollow(&path).map_err(|e| bad(e.to_string()))?;
    let meta = file.metadata().map_err(|e| bad(e.to_string()))?;
    let nlink = crate::platform::file_nlink(&file).map_err(|e| bad(e.to_string()))?;
    if !meta.is_file() || nlink != 1 || meta.len() != 32 {
        return Err(bad("Invalid design share key"));
    }
    let mut key = [0; 32];
    file.take(32)
        .read_exact(&mut key)
        .map_err(|e| bad(e.to_string()))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).unwrap();
    mac.update(format!("{id}.{v}").as_bytes());
    Ok(URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}
fn hash(code: &str) -> String {
    format!("{:x}", Sha256::digest(code.as_bytes()))
}
pub(crate) fn schema(db: &Connection) -> Result<(), Failure> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS design_share_links(id TEXT PRIMARY KEY,code_hash TEXT NOT NULL UNIQUE,code_version INTEGER NOT NULL,project_path TEXT NOT NULL,slug TEXT NOT NULL,snapshot_id TEXT NOT NULL,label TEXT NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,expires_at INTEGER,revoked_at INTEGER)")?;
    Ok(())
}
fn refusal(status: StatusCode, msg: &str, code: &str) -> Response {
    (status, Json(json!({"ok":false,"error":msg,"code":code}))).into_response()
}
pub(super) fn read_json(root: &Project, name: &str, max: u64) -> Option<Value> {
    let f = root.file(name).ok()?;
    if f.metadata().ok()?.len() > max {
        return None;
    }
    serde_json::from_reader(f.take(max)).ok()
}
#[derive(Clone)]
pub(crate) struct Pin {
    pub designs: PathBuf,
    pub slug: String,
    pub files: PathBuf,
    pub system: String,
    pub created: String,
}
pub(crate) fn pin(s: &Server, project: &str, slug: &str, id: &str) -> Option<Pin> {
    if !slug_ok(slug)
        || !regex::Regex::new(r"^[0-9]{8}-[0-9]{6}-[0-9a-f]{4}$")
            .ok()?
            .is_match(id)
    {
        return None;
    }
    let designs = PathBuf::from(project).join("designs");
    let dir = designs.join(slug).join(".design/history").join(id);
    let snap = Project::open(dir.clone(), &s.home, id, s.protected.clone())
        .ok()?
        .confined();
    let info = read_json(&snap, "meta.json", 65536)?;
    let created = info["createdAt"].as_str()?.to_owned();
    if info["id"] != id
        || created.parse::<jiff::Timestamp>().is_err()
        || !["turn", "manual", "pre-restore", "before-edit"].contains(&info["reason"].as_str()?)
        || !info["bytes"].is_number()
        || !info["fileCount"].is_number()
        || !regex::Regex::new("^[0-9a-f]{64}$")
            .ok()?
            .is_match(info["treeHash"].as_str()?)
    {
        return None;
    }
    let files = dir.join("files");
    let root = Project::open(files.clone(), &s.home, id, s.protected.clone())
        .ok()?
        .confined();
    let meta = read_json(&root, "design.json", 262144).unwrap_or(Value::Null);
    let system = meta["system"]
        .as_str()
        .filter(|s| slug_ok(s))
        .unwrap_or("default")
        .to_owned();
    Some(Pin {
        designs,
        slug: slug.into(),
        files,
        system,
        created,
    })
}
/// A share link as the routes under `/s` use it. The reviewer comment routes also need the
/// design folder and the link row's code, to recheck inside a design lock that it still opens.
#[derive(Clone)]
pub(crate) struct Resolved {
    pub pin: Pin,
    pub id: String,
    pub version: String,
    pub expiry: Option<i64>,
    pub project_path: String,
    pub slug: String,
    pub design_dir: PathBuf,
    pub code_version: i64,
    pub code_hash: String,
}
pub(crate) struct Row {
    pub code_hash: String,
    pub code_version: i64,
    pub project_path: String,
    pub snapshot_id: String,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
}
pub(crate) fn row_by_id(db: &Connection, id: &str) -> rusqlite::Result<Option<Row>> {
    schema(db).map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.1.into()))?;
    db.query_row("SELECT code_hash,code_version,project_path,snapshot_id,expires_at,revoked_at FROM design_share_links WHERE id=?",[id],|r|Ok(Row{code_hash:r.get(0)?,code_version:r.get(1)?,project_path:r.get(2)?,snapshot_id:r.get(3)?,expires_at:r.get(4)?,revoked_at:r.get(5)?})).optional()
}
pub(crate) fn project_registered(db: &Connection, path: &str) -> bool {
    db.query_row("SELECT 1 FROM projects WHERE path=?",[path],|_|Ok(())).optional().ok().flatten().is_some()
}
pub(crate) async fn resolve(s: Server, token: String) -> Option<Resolved> {
    if token.len() != 43
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let state = s.clone();
    api::db(s,move|db|{schema(db)?;
        let row=db.query_row("SELECT l.id,l.code_version,l.project_path,l.slug,l.snapshot_id,l.expires_at,l.code_hash FROM design_share_links l WHERE l.code_hash=? AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>?) AND EXISTS(SELECT 1 FROM projects p WHERE p.path=l.project_path)",params![hash(&token),now()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,Option<i64>>(5)?,r.get::<_,String>(6)?))).optional()?;
        let Some((id,v,path,slug,version,expiry,code_hash))=row else{return Ok(None)};
        if code(&state,&id,v)?!=token{return Ok(None);}
        let Ok(design_dir)=crate::design_comments::resolve_design_dir(&state,&path,&slug) else{return Ok(None)};
        Ok(pin(&state,&path,&slug,&version).map(|pin| Resolved{pin,id,version,expiry,project_path:path,slug,design_dir,code_version:v,code_hash}))
    }).await.ok().flatten()
}

pub(crate) async fn create(
    State(s): State<Server>,
    Path((name, slug)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Response, Failure> {
    let _held = crate::design_comments::store::lock_by_name(&s, &name, &slug).await?;
    let state = s.clone();
    api::db(s,move|db|{
        let project=api::project_path(db,&name)?;
        if !body.is_object(){return Err(bad("Expected a JSON object"));}
        let fail=|msg:&str|Ok(refusal(StatusCode::BAD_REQUEST,msg,"bad-input"));
        let time=now();
        let label=match label(&body["label"]){Ok(v)=>v,Err(msg)=>return fail(msg)};
        let exp=match expiry(body.get("expiresAt"),time){Ok(v)=>v,Err(msg)=>return fail(msg)};
        schema(db)?;
        // No database write lock: the design's own lock (`_held`) keeps its links in turn, and taking a snapshot copies
        // the whole tree, which must not hold up every other write in PPM.
        let count:i64=db.query_row("SELECT count(*) FROM design_share_links WHERE project_path=? AND slug=?",params![project,slug],|r|r.get(0))?;
        if count>=20{return Ok(refusal(StatusCode::CONFLICT,"This design already has 20 share links; delete one first","limit"));}
        let version=body["version"].as_str().unwrap_or("");
        let current;
        let version=if version=="current" {
            let root=super::snapshots::root(&state,&project,&slug)?;
            super::restore::recover(&root)?;
            let tree=super::snapshots::Tree::read(&root)?;
            current=super::snapshots::take(db,&project,&slug,&root,&tree,"manual",None)?;
            &current
        }else{version};
        if !regex::Regex::new(r"^[0-9]{8}-[0-9]{6}-[0-9a-f]{4}$").unwrap().is_match(version){return fail("version must be \"current\" or a snapshot id");}
        let Some(pin)=pin(&state,&project,&slug,version)else{return Ok(refusal(StatusCode::NOT_FOUND,&format!("Snapshot not found: {version}"),"not-found"));};
        let id=uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
        let token=code(&state,&id,1)?;
        db.execute("INSERT INTO design_share_links VALUES(?,?,1,?,?,?,?,?,?,?,NULL)",params![id,hash(&token),project,slug,version,label,time,time,exp])?;
        Ok((StatusCode::CREATED,api::ok(json!({"link":{"id":id,"path":format!("/s/{token}"),"label":label,"snapshotId":version,"snapshotCreatedAt":pin.created,"createdAt":time,"updatedAt":time,"expiresAt":exp,"revokedAt":null,"status":"active"}}))).into_response())
    }).await
}

pub(crate) async fn delete(
    State(s): State<Server>,
    Path((name, slug, id)): Path<(String, String, String)>,
) -> Result<Response, Failure> {
    api::db(s, move |db| {
        let project = api::project_path(db, &name)?;
        schema(db)?;
        let removed = db.execute(
            "DELETE FROM design_share_links WHERE project_path=? AND slug=? AND id=?",
            params![project, slug, id],
        )?;
        if removed == 0 {
            return Ok(refusal(
                StatusCode::NOT_FOUND,
                "Share link not found",
                "not-found",
            ));
        }
        Ok(api::ok(json!({"deleted": id})).into_response())
    })
    .await
}

pub(crate) async fn list(
    State(s): State<Server>,
    Path((name, slug)): Path<(String, String)>,
) -> Result<Response, Failure> {
    let state = s.clone();
    api::db(s, move |db| {
        let project = api::project_path(db, &name)?;
        if !slug_ok(&slug) {
            return Ok(refusal(StatusCode::BAD_REQUEST, "Invalid design slug", "bad-input"));
        }
        schema(db)?;
        let mut stmt = db.prepare("SELECT id,code_hash,code_version,snapshot_id,label,created_at,updated_at,expires_at,revoked_at FROM design_share_links WHERE project_path=? AND slug=? ORDER BY created_at,id")?;
        let mut rows = stmt.query(params![project,slug])?;
        let mut links = Vec::new();
        while let Some(row) = rows.next()? {
            links.push(view(&state, &project, &slug, row)?);
        }
        Ok(api::ok(json!({"links":links})).into_response())
    }).await
}

fn view(state: &Server, project: &str, slug: &str, row: &rusqlite::Row) -> Result<Value, Failure> {
    let id: String = row.get(0)?;
    let token = code(&state, &id, row.get(2)?)?;
    let current = hash(&token) == row.get::<_, String>(1)?;
    let version: String = row.get(3)?;
    let snapshot = pin(&state, &project, &slug, &version);
    let exp: Option<i64> = row.get(7)?;
    let rev: Option<i64> = row.get(8)?;
    let status = if rev.is_some() {
        "revoked"
    } else if !current {
        "needs-new-code"
    } else if snapshot.is_none() {
        "design-missing"
    } else if exp.is_some_and(|t| t <= now()) {
        "expired"
    } else {
        "active"
    };
    Ok(
        json!({"id":id,"label":row.get::<_,String>(4)?,"snapshotId":version,
                "snapshotCreatedAt":snapshot.map(|v|v.created),"createdAt":row.get::<_,i64>(5)?,
                "updatedAt":row.get::<_,i64>(6)?,"expiresAt":exp,"revokedAt":rev,"status":status,
                "path":(current && rev.is_none()).then(||format!("/s/{token}"))}),
    )
}

pub(super) fn label(value: &Value) -> Result<&str, &'static str> {
    let label = match value {
        Value::Null => "",
        Value::String(v) => v.trim(),
        _ => return Err("The label must be text"),
    };
    if label.chars().any(|c| {
        c.is_control()
            || matches!(c,'\u{2028}'|'\u{2029}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    }) {
        return Err("The label may not contain control characters");
    }
    if label.chars().count() > 60 {
        return Err("The label may be at most 60 characters");
    }
    Ok(label)
}

fn expiry(value: Option<&Value>, time: i64) -> Result<Option<i64>, &'static str> {
    let exp = match value {
        None => return Err("expiresAt is required (null for never)"),
        Some(Value::Null) => None,
        Some(v) => match v.as_i64() {
            Some(n) if n <= time => return Err("The expiry must be in the future"),
            Some(n) if n > time + 366 * 86400000 => {
                return Err("The expiry may be at most a year ahead")
            }
            Some(n) => Some(n),
            None => return Err("expiresAt must be null or a time in milliseconds"),
        },
    };
    Ok(exp)
}
pub(crate) async fn update(
    State(s): State<Server>,
    Path((name, slug, id)): Path<(String, String, String)>,
    Json(body): Json<Value>,
) -> Result<Response, Failure> {
    let _held = crate::design_comments::store::lock_by_name(&s, &name, &slug).await?;
    let state = s.clone();
    api::db(s,move|db| {
        let project=api::project_path(db,&name)?;
        schema(db)?;
        let row=db.query_row("SELECT code_version,revoked_at,snapshot_id FROM design_share_links WHERE project_path=? AND slug=? AND id=?",params![project,slug,id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<i64>>(1)?,r.get::<_,String>(2)?))).optional()?;
        let Some((version,revoked,old_pin))=row else{return Ok(refusal(StatusCode::NOT_FOUND,"Share link not found","not-found"))};
        let invalid=|msg:&str|Ok(refusal(StatusCode::BAD_REQUEST,msg,"bad-input"));
        for flag in ["revoke","repin","newCode"] {
            if body.get(flag).is_some_and(|v| v!=true) {return invalid(&format!("{flag} must be true when given"));}
        }
        let time=now();
        let label=match body.get("label").map(label).transpose(){Ok(v)=>v,Err(msg)=>return invalid(msg)};
        let expiry=match body.get("expiresAt").map(|v|expiry(Some(v),time)).transpose(){Ok(v)=>v,Err(msg)=>return invalid(msg)};
        let revoke=body["revoke"]==true;
        let rotate=body["newCode"]==true;
        let repin=body["repin"]==true;
        if !(revoke||rotate||repin||label.is_some()||expiry.is_some()){return invalid("Nothing to change");}
        if (repin||rotate)&&(revoke||revoked.is_some()){return Ok(refusal(StatusCode::CONFLICT,"A revoked link cannot be re-pinned or given a new code","revoked"));}
        let mut changed=Value::Null;
        let mut repinned=None;
        // The snapshot and the diff read and copy whole trees: done before the transaction, under the design's own lock.
        if repin {
            let root=super::snapshots::root(&state,&project,&slug)?;
            super::restore::recover(&root)?;
            let tree=super::snapshots::Tree::read(&root)?;
            let previous=pin(&state,&project,&slug,&old_pin);
            let snapshot=super::snapshots::take(db,&project,&slug,&root,&tree,"manual",None)?;
            if let Some(old)=previous {
                let before=Project::open(old.files,&state.home,&slug,state.protected.clone())?.confined();
                changed=super::snapshots::Tree::read(&before)?.diff(&tree);
            }
            repinned=Some(snapshot);
        }
        let new_hash=if rotate {Some(hash(&code(&state,&id,version+1)?))}else{None};
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(snapshot)=&repinned {
            tx.execute("UPDATE design_share_links SET snapshot_id=? WHERE id=?",params![snapshot,id])?;
        }
        tx.execute("UPDATE design_share_links SET label=coalesce(?,label),expires_at=CASE WHEN ? THEN ? ELSE expires_at END,revoked_at=coalesce(revoked_at,?),code_version=code_version+?,code_hash=coalesce(?,code_hash),updated_at=? WHERE id=?",params![label,expiry.is_some(),expiry.flatten(),revoke.then_some(time),rotate,new_hash,time,id])?;
        let link={
            let mut stmt=tx.prepare("SELECT id,code_hash,code_version,snapshot_id,label,created_at,updated_at,expires_at,revoked_at FROM design_share_links WHERE id=?")?;
            let mut rows=stmt.query([&id])?;
            view(&state,&project,&slug,rows.next()?.ok_or_else(||bad("Missing updated link"))?)?
        };
        tx.commit()?;
        let mut result=json!({"link":link}); if repin{result["changedFiles"]=changed;} Ok(api::ok(result).into_response())
    }).await
}

pub(crate) async fn changes(State(s):State<Server>, Path((name,slug,id)):Path<(String,String,String)>)->Result<Response,Failure>{
    let _held = crate::design_comments::store::lock_by_name(&s, &name, &slug).await?;
    let state=s.clone();
    api::db(s,move |db|{
        schema(db)?;
        let project=api::project_path(db,&name)?;
        // Reads only; the design's own lock (`_held`) keeps it in turn with changes to the design.
        let row=db.query_row("SELECT snapshot_id,revoked_at FROM design_share_links WHERE id=? AND project_path=? AND slug=?",params![id,project,slug],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<i64>>(1)?))).optional()?;
        let Some((version,revoked))=row else{return Ok(refusal(StatusCode::NOT_FOUND,"Share link not found","not-found"));};
        if revoked.is_some(){return Ok(refusal(StatusCode::CONFLICT,"A revoked link cannot be re-pinned","revoked"));}
        let changes=if let Some(pinned)=pin(&state,&project,&slug,&version){
            let before=Project::open(pinned.files,&state.home,&slug,state.protected.clone())?.confined();
            let live=super::snapshots::root(&state,&project,&slug)?;
            let after=match super::snapshots::Tree::read(&live){
                Err(Failure(StatusCode::CONFLICT,_))=>return Ok(refusal(StatusCode::CONFLICT,"The design is too large to snapshot, so it cannot be re-pinned","too-large")),
                v=>v?,
            };
            super::snapshots::Tree::read(&before)?.diff(&after)
        }else{Value::Null};
        Ok(api::ok(json!({"changedFiles":changes})).into_response())
    }).await
}
