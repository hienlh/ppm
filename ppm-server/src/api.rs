use crate::{storage, Server};
use axum::{
    extract::{Path, Request, State},
    http::{StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

pub type Reply = std::result::Result<Json<Value>, Failure>;
#[derive(Debug)]
pub struct Failure(pub(crate) StatusCode, pub(crate) String);
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"ok":false,"error":self.1}))).into_response()
    }
}
impl From<rusqlite::Error> for Failure {
    fn from(e: rusqlite::Error) -> Self {
        // SQLite's own words, as bun:sqlite gives them, without the statement and offset rusqlite appends.
        let message = match &e {
            rusqlite::Error::SqlInputError { msg, .. } => msg.clone(),
            other => other.to_string(),
        };
        Self(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}
impl From<serde_json::Error> for Failure {
    fn from(e: serde_json::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}
pub(crate) fn bad(s: impl Into<String>) -> Failure {
    Failure(StatusCode::BAD_REQUEST, s.into())
}
fn missing(name: &str) -> Failure {
    Failure(StatusCode::NOT_FOUND, format!("Project not found: {name}"))
}
pub fn ok(v: Value) -> Json<Value> {
    Json(json!({"ok":true,"data":v}))
}
/// The access token as it stands now: a password change swaps it while the server runs, so every check reads it afresh.
#[derive(Clone)]
pub struct LiveToken(std::sync::Arc<std::sync::RwLock<String>>);
impl LiveToken {
    pub fn new(token: String) -> Self {
        Self(std::sync::Arc::new(std::sync::RwLock::new(token)))
    }
    pub fn get(&self) -> String {
        self.0.read().unwrap().clone()
    }
    pub fn set(&self, token: String) {
        *self.0.write().unwrap() = token;
    }
    /// True when `offered` is the token.
    pub fn is(&self, offered: Option<&str>) -> bool {
        offered == Some(self.0.read().unwrap().as_str())
    }
}
pub async fn protect(State(s): State<Server>, req: Request, next: Next) -> Response {
    let path=req.uri().path();
    let query=axum::extract::Query::<std::collections::HashMap<String,String>>::try_from_uri(req.uri()).ok();
    let get=req.method()==axum::http::Method::GET;
    let media=path.strip_prefix("/api/card-files/").is_some_and(crate::card_files::valid_id) || path=="/api/system/resources/stream" || path.starts_with("/api/system/app-icon/") || matches!(path,"/api/fs/raw"|"/api/fs/transcode") || (path.starts_with("/api/project/") && (path.ends_with("/files/raw") || path.ends_with("/files/transcode")));
    let stream_token=get && media && s.token.is(query.as_ref().and_then(|q|q.get("token")).map(String::as_str));
    let ticket_route=path=="/api/fs/raw" || (path.starts_with("/api/project/") && (path.ends_with("/files/raw")||path.ends_with("/files/download/zip")));
    let ticket=get && ticket_route && query.as_ref().and_then(|q|q.get("dl_token")).is_some_and(|v|s.downloads.valid(v));
    let export_ticket=path.strip_prefix("/api/db/grid-export/").is_some_and(crate::database::valid_export_ticket);
    let wb_ticket=get && path.strip_prefix("/api/web-browser/download/").is_some_and(|t|crate::web_browser::is_download_ticket(&s, t));
    if !stream_token && !ticket && !export_ticket && !wb_ticket && !s.token.is(req
        .headers()
        .get("Authorization")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.strip_prefix("Bearer ")))
    {
        return Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
    next.run(req).await
}
pub(crate) async fn db<T: Send + 'static>(
    s: Server,
    action: impl FnOnce(&mut rusqlite::Connection) -> std::result::Result<T, Failure> + Send + 'static,
) -> std::result::Result<T, Failure> {
    tokio::task::spawn_blocking(move || {
        let mut conn = storage::open_known(&s.home,Some(s.db_id))
            .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        action(&mut conn)
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}
pub async fn list(State(s): State<Server>) -> Reply {
    db(s, |c| {
        let mut st = c.prepare("SELECT name,path,color,image FROM projects ORDER BY sort_order,rowid")?;
        let rows = st
            .query_map([], |r| {
                let mut v = json!({"name":r.get::<_,String>(0)?,"path":r.get::<_,String>(1)?});
                if let Some(c) = r.get::<_, Option<String>>(2)?.filter(|c| !c.is_empty()) {
                    v["color"] = json!(c);
                }
                if let Some(i) = r.get::<_, Option<String>>(3)? {
                    v["image"] = json!(i);
                }
                Ok(v)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ok(json!(rows)))
    })
    .await
}
pub async fn add(
    State(s): State<Server>,
    Json(v): Json<Value>,
) -> std::result::Result<(StatusCode, Json<Value>), Failure> {
    let sender = s.events.clone();
    db(s,move|c|{
        let p=v["path"].as_str().filter(|x|!x.is_empty()).ok_or_else(||bad("Missing required field: path"))?;
        let p=std::path::absolute(p).map_err(|e|bad(e.to_string()))?;
        if !p.exists(){return Err(bad(format!("Path does not exist: {}",p.display())));}
        let name=v["name"].as_str().or_else(||p.file_name().and_then(|v|v.to_str())).ok_or_else(||bad("Missing project name"))?;
        crate::basic::projects::reserved(name)?;
        let path=p.to_string_lossy();
        let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (sql,k,msg) in [("SELECT 1 FROM projects WHERE name=?1",name,format!("Project \"{name}\" already exists")),("SELECT 1 FROM projects WHERE path=?1",path.as_ref(),format!("Path \"{path}\" already registered"))]{
            if tx.prepare(sql)?.exists([k])?{return Err(bad(msg));}
        }
        tx.execute("INSERT INTO projects(name,path,sort_order) SELECT ?1,?2,coalesce(max(sort_order),-1)+1 FROM projects",params![name,path])?;
        for (order,(tag,color)) in [("Todo","#22c55e"),("In Progress","#3b82f6"),("Review","#f59e0b"),("Done","#8b5cf6")].iter().enumerate(){
            tx.execute("INSERT INTO project_tags(project,name,color,position) VALUES(?1,?2,?3,?4)",params![name,tag,color,order as i64])?;
        }
        tx.commit()?;
        let _=sender.send(json!({"type":"projects:changed"}).to_string());
        Ok((StatusCode::CREATED,ok(json!({"path":path,"name":name}))))
    }).await
}
pub async fn workspace(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    db(s, move |c| {
        if !c
            .prepare("SELECT 1 FROM projects WHERE name=?1")?
            .exists([&name])?
        {
            return Err(missing(&name));
        }
        let row = c
            .query_row(
                "SELECT layout,updated FROM workspace WHERE project=?1",
                [name],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        Ok(ok(match row {
            Some((raw, at)) => {
                json!({"layout":serde_json::from_str::<Value>(&raw)?,"updatedAt":at})
            }
            None => Value::Null,
        }))
    })
    .await
}
pub async fn save_workspace(
    State(s): State<Server>,
    Path(name): Path<String>,
    Json(v): Json<Value>,
) -> Reply {
    db(s,move|c|{
        if !c.prepare("SELECT 1 FROM projects WHERE name=?1")?.exists([&name])?{return Err(missing(&name));}
        let layout=v.get("layout").filter(|x|!x.is_null()).ok_or_else(||bad("Missing layout"))?;
        let at:String=c.query_row("INSERT INTO workspace VALUES(?1,?2,strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(project) DO UPDATE SET layout=excluded.layout,updated=excluded.updated RETURNING updated",params![name,layout.to_string()],|r|r.get(0))?;
        Ok(ok(json!({"updatedAt":at})))
    }).await
}
pub async fn setting(State(s): State<Server>, Path(key): Path<String>) -> Reply {
    db(s, move |c| {
        let (k, default) = match key.as_str() {
            "ui-prefs" => ("ui_prefs", json!({})),
            "theme" => ("theme", json!({"style":"aurora","mode":"system"})),
            "themes" => ("themes", json!([])),
            "keybindings" => ("keybindings", json!({})),
            _ => return Err(Failure(StatusCode::NOT_FOUND, "Unknown setting".into())),
        };
        let raw: Option<String> = c
            .query_row("SELECT value FROM settings WHERE key=?1", [k], |r| r.get(0))
            .optional()?;
        let v = match raw {
            Some(r) => serde_json::from_str(&r)?,
            None => default,
        };
        Ok(ok(if k == "theme" { json!({"theme":v}) } else { v }))
    })
    .await
}
pub async fn prefs(State(s): State<Server>, Json(v): Json<Value>) -> Reply {
    db(s, move |c| {
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let raw: Option<String> = tx
            .query_row("SELECT value FROM settings WHERE key='ui_prefs'", [], |r| {
                r.get(0)
            })
            .optional()?;
        let mut current: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
        let filtered = crate::import::config("ui_prefs", v);
        for (k, val) in filtered.as_object().unwrap() {
            if k == "recentOpen" {
                for (name, at) in val.as_object().unwrap() {
                    if at.as_f64() > current[k][name].as_f64() {
                        current[k][name] = at.clone();
                    }
                }
            } else {
                current[k] = val.clone();
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES('ui_prefs',?1)",
            [current.to_string()],
        )?;
        tx.commit()?;
        Ok(ok(current))
    })
    .await
}

pub async fn socket(
    State(s): State<Server>,

    ws: axum::extract::WebSocketUpgrade,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    use axum::extract::ws::Message;

    if !s.token.is(q.get("token").map(String::as_str)) {
        return Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
    ws.on_upgrade(move|mut ws|async move{
        let mut events=s.events.subscribe();
        let mut watch:Option<(String,std::sync::Arc<crate::files::watch::Subscription>)>=None;
        // Logs live tail: this socket's own cursor, polled once a second while it is subscribed.
        let mut tail:Option<crate::logs::live::Tail>=None;
        let mut tail_tick=tokio::time::interval(std::time::Duration::from_secs(1));
        tail_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        if ws.send(Message::Text(json!({"type":"global_ready"}).to_string().into())).await.is_err(){return;}
        loop{tokio::select!{
            event=events.recv()=>match event{Ok(text)=>{if ws.send(Message::Text(text.into())).await.is_err(){break;}},Err(_)=>break},
            _=tail_tick.tick(), if tail.is_some() => {
                // `/ws/global` checks its token at upgrade only: check again before every push.
                if !s.token.is(q.get("token").map(String::as_str)) { tail=None; continue; }
                let line=match tail.as_mut(){Some(t)=>t.poll(&s).await,None=>None};
                if let Some(text)=line { if ws.send(Message::Text(text.into())).await.is_err(){break;} }
            },
            msg=ws.recv()=>match msg{Some(Ok(Message::Text(t)))=>{if let Ok(msg)=serde_json::from_str::<Value>(&t) {
                    match msg["type"].as_str() {
                        Some("presence:input") => s.presence.record(),
                        Some("watch") => {
                            let name=msg["projectName"].as_str().unwrap_or("");
                            if watch.as_ref().map(|(current,_)| current.as_str()) != Some(name) {
                                watch=None;
                                if !name.is_empty() {
                                    if let Ok(handle)=crate::files::watch::subscribe(s.clone(),name.to_owned()).await {
                                        watch=Some((name.to_owned(),handle));
                                    }
                                }
                            }
                        },
                        Some("logs:subscribe") => if !s.minimal_mode && tail.is_none() && s.token.is(q.get("token").map(String::as_str)) {
                            // The first look only takes the current ends, so the first push is what comes after.
                            let mut t=crate::logs::live::Tail::new();
                            t.poll(&s).await;
                            tail=Some(t);
                            tail_tick.reset();
                        },
                        Some("logs:unsubscribe") => tail=None,
                        Some("ping") => if ws.send(Message::Text(json!({"type":"pong"}).to_string().into())).await.is_err(){break;},
                        _=>()
                    }
                }},Some(Ok(Message::Close(_)))|Some(Err(_))|None=>break,_=>()}
        }}
    })
}

pub async fn tags(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    db(s,move |c|{
        let path=project_path(c,&name)?;
        let mut query=c.prepare("SELECT id,name,color,position FROM project_tags WHERE project=?1 ORDER BY position,id")?;
        let tags=query.query_map([&name],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"projectPath":path,"name":crate::basic::tags::value_json(r.get(1)?),"color":crate::basic::tags::value_json(r.get(2)?),"sortOrder":crate::basic::tags::value_json(r.get(3)?)})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut counts=serde_json::Map::new();
        let mut per=c.prepare("SELECT tag_id,count(*) FROM session_tags WHERE project=?1 GROUP BY tag_id")?;
        for row in per.query_map([&name],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?)))?{let (tag,n)=row?;counts.insert(tag.to_string(),json!(n));}
        let default:Option<i64>=c.query_row("SELECT default_tag_id FROM projects WHERE name=?1",[&name],|r|r.get(0))?;
        Ok(ok(json!({"tags":tags,"counts":counts,"defaultTagId":default})))
    }).await
}

pub(crate) fn project_path(c: &rusqlite::Connection, name: &str) -> std::result::Result<String, Failure> {
    c.query_row("SELECT path FROM projects WHERE name=?1", [name], |r| {
        r.get(0)
    })
    .optional()?
    .ok_or_else(|| missing(name))
}

pub(crate) fn assistant_work_dir(home: &std::path::Path) -> std::path::PathBuf {
    home.join("assistant/ppm")
}

/// Resolves a project's folder for `/api/project/:name/chat/*` routes only: the virtual
/// `__assistant__` project maps to `<home>/assistant/ppm` here and nowhere else.
pub(crate) fn chat_project_path(
    c: &rusqlite::Connection,
    home: &std::path::Path,
    name: &str,
) -> std::result::Result<String, Failure> {
    if name == crate::assistant::sessions::PROJECT {
        let dir = assistant_work_dir(home);
        std::fs::create_dir_all(&dir)
            .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return Ok(dir.to_string_lossy().into_owned());
    }
    project_path(c, name)
}

pub async fn repos(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    db(s, move |c| {
        let path = project_path(c, &name)?;
        let root = match std::fs::canonicalize(&path) {
            Ok(root) => root,
            Err(e) if e.kind()==std::io::ErrorKind::NotFound => return Ok(ok(json!({"root":path,"rootIsRepo":false,"repos":[]}))),
            Err(e)=>return Err(bad(e.to_string())),
        };
        if root.components().any(|p| p.as_os_str() == ".ppm") {
            return Err(Failure(StatusCode::FORBIDDEN, "Private directory".into()));
        }
        Ok(ok(crate::git_repos::list(&root)))
    })
    .await
}

// Until a manager is assigned or Tasks explicitly enabled, project task lists stay disabled.
