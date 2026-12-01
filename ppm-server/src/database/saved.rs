use super::*;
use axum::{
    extract::Path as Param,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::{params, OptionalExtension};

const COLUMNS: &str =
    "id,name,path,group_name,color,readonly,ai_access,sort_order,created_at,updated_at";
pub(super) fn schema(db: &Connection) -> Result<(), Failure> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS saved_sqlite(id INTEGER PRIMARY KEY AUTOINCREMENT,name TEXT NOT NULL UNIQUE,path TEXT NOT NULL,group_name TEXT,color TEXT,readonly INTEGER NOT NULL,ai_access INTEGER NOT NULL,sort_order INTEGER NOT NULL,created_at TEXT DEFAULT CURRENT_TIMESTAMP,updated_at TEXT DEFAULT CURRENT_TIMESTAMP)")?;
    Ok(())
}
fn row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    Ok(
        json!({"id":r.get::<_,i64>(0)?,"type":"sqlite","name":r.get::<_,String>(1)?,"server":r.get::<_,String>(2)?,
        "group_name":r.get::<_,Option<String>>(3)?,"color":r.get::<_,Option<String>>(4)?,"readonly":r.get::<_,i64>(5)?,"ai_access":r.get::<_,i64>(6)?,"sort_order":r.get::<_,i64>(7)?,"created_at":r.get::<_,String>(8)?,"updated_at":r.get::<_,String>(9)?,
        "password_mode":"save","logged_in":false,"allowed_databases":[],"allowed_databases_regex":null,"default_database":null,"single_database":true,"user":null}),
    )
}
pub(super) fn one(db: &Connection, id: &str) -> Result<Value, Failure> {
    db.query_row(
        &format!(
            "SELECT {COLUMNS} FROM saved_sqlite WHERE id=? OR name=? ORDER BY id=? DESC LIMIT 1"
        ),
        params![id, id, id],
        row,
    )
    .optional()?
    .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "Connection not found".into()))
}
pub(super) async fn list(State(s): State<Server>) -> Reply {
    api::db(s, |db| {
        schema(db)?;
        let mut stmt = db.prepare(&format!(
            "SELECT {COLUMNS} FROM saved_sqlite ORDER BY sort_order,id"
        ))?;
        let rows = stmt.query_map([], row)?.collect::<Result<Vec<_>, _>>()?;
        Ok(api::ok(json!(rows)))
    })
    .await
}
pub(super) async fn get(State(s): State<Server>, Param(id): Param<String>) -> Reply {
    api::db(s, move |db| {
        schema(db)?;
        Ok(api::ok(one(db, &id)?))
    })
    .await
}
fn field(status: StatusCode, name: &str, msg: &str) -> Response {
    (status, Json(json!({"ok":false,"error":msg,"field":name}))).into_response()
}
pub(super) async fn create(
    State(s): State<Server>,
    Json(body): Json<Value>,
) -> Result<Response, Failure> {
    let state = s.clone();
    api::db(s,move|db|{
        if body["type"].is_null() || body["connectionConfig"].is_null(){return Err(bad("type, name, and connectionConfig are required"));}
        if let Some(error)=color_error(&body){return Err(error);}
        let Some(name)=body["name"].as_str().map(str::trim) else{return Err(bad("type, name, and connectionConfig are required"));};
        if name.is_empty(){return Ok(field(StatusCode::BAD_REQUEST,"name","Give the connection a name"));}
        if body["type"]!="sqlite"{return Err(bad("Expected SQLite connection"));}
        let path=match checked_path(&state,&body["connectionConfig"]){Ok(path)=>path,Err(r)=>return Ok(r)};
        schema(db)?;
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM saved_sqlite WHERE name=?)",[name],|r|r.get::<_,bool>(0))?{return Ok(field(StatusCode::CONFLICT,"name",&format!("A connection named \"{name}\" already exists")));}
        let flag=|k:&str|!matches!(body.get(k),Some(Value::Bool(false)|Value::Null)) && body[k].as_i64()!=Some(0);
        tx.execute("INSERT INTO saved_sqlite(name,path,group_name,color,readonly,ai_access,sort_order) SELECT ?,?,?,?,?,?,coalesce(max(sort_order),-1)+1 FROM saved_sqlite",params![name,path,body["groupName"].as_str(),body["color"].as_str(),flag("readonly"),flag("aiAccess")])?;
        let saved=one(&tx,&tx.last_insert_rowid().to_string())?;
        tx.commit()?;
        let _=state.events.send(json!({"type":"db:connections_changed"}).to_string());
        Ok((StatusCode::CREATED,api::ok(saved)).into_response())
    }).await
}
pub(super) async fn remove(State(s): State<Server>, Param(id): Param<String>) -> Reply {
    let events = s.events.clone();
    api::db(s, move |db| {
        schema(db)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let saved = one(&tx, &id)?;
        tx.execute(
            "DELETE FROM saved_sqlite WHERE id=?",
            [saved["id"].as_i64()],
        )?;
        tx.commit()?;
        let _ = events.send(json!({"type":"db:connections_changed"}).to_string());
        Ok(api::ok(json!({"deleted":true})))
    })
    .await
}

fn color_error(body: &Value) -> Option<Failure> {
    let color = body["color"].as_str()?;
    if color.is_empty()
        || color
            .strip_prefix('#')
            .is_some_and(|c| matches!(c.len(), 3 | 6) && c.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return None;
    }
    Some(bad("color must be a valid hex color (e.g. #3b82f6)"))
}
fn checked_path<'a>(s: &Server, config: &'a Value) -> Result<&'a str, Response> {
    let path = config["path"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| field(StatusCode::BAD_REQUEST, "path", "Choose the database file"))?;
    let full = system::resolve(path).map_err(IntoResponse::into_response)?;
    if full.starts_with(&*s.home)
        || std::fs::canonicalize(&full).is_ok_and(|p| p.starts_with(&*s.home))
        || std::fs::metadata(&full).is_ok_and(|m| s.protected.refuses(&m).unwrap_or(true))
    {
        return Err(field(
            StatusCode::FORBIDDEN,
            "path",
            "Refusing to open a protected file",
        ));
    }
    Ok(path)
}
pub(super) async fn config(State(s): State<Server>, Param(id): Param<String>) -> Reply {
    api::db(s, move |db| {
        schema(db)?;
        let saved = one(db, &id)?;
        Ok(api::ok(json!({"type":"sqlite","path":saved["server"]})))
    })
    .await
}
pub(super) async fn update(
    State(s): State<Server>,
    Param(id): Param<String>,
    Json(body): Json<Value>,
) -> Result<Response, Failure> {
    let state = s.clone();
    api::db(s,move|db|{
        schema(db)?;
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let saved=one(&tx,&id)?;
        let id=saved["id"].as_i64().unwrap();
        if let Some(e)=color_error(&body){return Err(e);}
        let name=body.get("name").unwrap_or(&saved["name"]).as_str().unwrap_or("").trim();
        if name.is_empty(){return Ok(field(StatusCode::BAD_REQUEST,"name","Give the connection a name"));}
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM saved_sqlite WHERE name=? AND id!=?)",params![name,id],|r|r.get::<_,bool>(0))?{return Ok(field(StatusCode::CONFLICT,"name",&format!("A connection named \"{name}\" already exists")));}
        let path=match body.get("connectionConfig"){Some(v)=>match checked_path(&state,v){Ok(path)=>path,Err(r)=>return Ok(r)},None=>saved["server"].as_str().unwrap()};
        let flag=|input:&str,key:&str|body.get(input).map(|v|v!=false&&!v.is_null()&&v.as_i64()!=Some(0)).unwrap_or(saved[key]==1);
        tx.execute("UPDATE saved_sqlite SET name=?,path=?,group_name=?,color=?,readonly=?,ai_access=?,updated_at=CURRENT_TIMESTAMP WHERE id=?",params![name,path,body.get("groupName").unwrap_or(&saved["group_name"]).as_str(),body.get("color").unwrap_or(&saved["color"]).as_str(),flag("readonly","readonly"),flag("aiAccess","ai_access"),id])?;
        let updated=one(&tx,&id.to_string())?;
        tx.commit()?;
        let _=state.events.send(json!({"type":"db:connections_changed"}).to_string());
        Ok(api::ok(updated).into_response())
    }).await
}
