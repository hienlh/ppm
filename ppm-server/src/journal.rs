use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;

type Answer = (StatusCode, Json<Value>);
type Reply = Result<Answer, api::Failure>;
pub fn routes() -> Router<Server> {
    Router::new()
        .route(
            "/api/journal/today",
            get(|| async { api::ok(json!({"day":jiff::Zoned::now().date().to_string()})) }),
        )
        .route("/api/journal/day/{day}", get(read).put(save))
}
fn success(value: Value) -> Answer {
    (StatusCode::OK, api::ok(value))
}
fn invalid(message: &str) -> Answer {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"ok":false,"code":"invalid","error":message})),
    )
}
fn valid(day: &str) -> bool {
    day.len() == 10
        && day
            .parse::<jiff::civil::Date>()
            .is_ok_and(|d| d.to_string() == day)
}
fn scope(db: &Connection, name: &str) -> Result<Option<String>, rusqlite::Error> {
    if name == "all" {
        return Ok(Some("__all__".into()));
    }
    db.query_row("SELECT path FROM projects WHERE name=?", [name], |r| {
        r.get(0)
    })
    .optional()
}
fn missing(name: &str) -> Answer {
    let error = if name.is_empty() {
        "Name a project".into()
    } else {
        format!("No PPM project named {name}")
    };
    (
        StatusCode::NOT_FOUND,
        Json(json!({"ok":false,"code":"project_not_found","error":error})),
    )
}
fn page(db: &Connection, key: &str, name: &str, day: &str) -> Result<Value, api::Failure> {
    let row = db
        .query_row(
            "SELECT body,revision,updated,actor FROM journal_pages WHERE project=? AND day=?",
            [key, day],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    Ok(match row {
        Some((body, rev, at, actor)) => {
            json!({"project":name,"day":day,"body":body,"revision":rev,"updatedAt":at,"updatedBy":serde_json::from_str::<Value>(&actor)?})
        }
        None => {
            json!({"project":name,"day":day,"body":"","revision":0,"updatedAt":null,"updatedBy":null})
        }
    })
}
async fn read(
    State(s): State<Server>,
    Path(day): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    if !valid(&day) {
        return Ok(invalid("The day must be YYYY-MM-DD"));
    }
    api::db(s,move|db|{
        let name=q.get("project").map(String::as_str).unwrap_or("");
        let Some(key)=scope(db,name)? else{return Ok(missing(name));};
        let result=page(db,&key,name,&day)?;
        if name!="all"{return Ok(success(json!({"day":day,"page":result})));}
        let mut stmt=db.prepare("SELECT p.path,p.name FROM projects p JOIN journal_pages j ON j.project=p.path WHERE j.day=? AND j.body<>'' ORDER BY p.name COLLATE NOCASE")?;
        let mut pages=vec![];
        for row in stmt.query_map([&day],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?{
            let (path,name)=row?;
            pages.push(page(db,&path,&name,&day)?);
        }
        Ok(success(json!({"day":day,"summary":result,"pages":pages})))
    }).await
}
async fn save(
    State(s): State<Server>,
    Path(day): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    raw: Bytes,
) -> Reply {
    if !valid(&day) {
        return Ok(invalid("The day must be YYYY-MM-DD"));
    }
    let events = s.events.clone();
    api::db(s,move|db|{
        let name=q.get("project").map(String::as_str).unwrap_or("");
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(key)=scope(&tx,name)? else{return Ok(missing(name));};
        let input:Value=serde_json::from_slice(&raw).unwrap_or(Value::Null);
        let Some(body)=input["body"].as_str() else{return Ok(invalid("body must be the page's Markdown"));};
        if body.encode_utf16().count()>200_000{return Ok(invalid("A journal page holds at most 200000 characters"));}
        let Some(expected)=input["revision"].as_u64().filter(|n|*n<=9_007_199_254_740_991) else{return Ok(invalid("revision is required: the page's revision as last read (0 for a new page)"));};
        let old=page(&tx,&key,name,&day)?;
        let rev=old["revision"].as_i64().unwrap();
        if expected as i64!=rev{return Ok((StatusCode::CONFLICT,Json(json!({"ok":false,"code":"stale","error":format!("The page changed since it was read: it is now at revision {rev}. Read it again."),"revision":rev}))));}
        let body=body.replace("\r\n","\n").replace('\r',"\n");
        if old["body"]==body{return Ok(success(old));}
        let actor=json!({"kind":"user","label":"You"}).to_string();
        let at=jiff::Timestamp::now().as_millisecond();
        tx.execute("INSERT INTO journal_pages VALUES(?,?,?,?,?,?) ON CONFLICT(project,day) DO UPDATE SET body=excluded.body,revision=excluded.revision,updated=excluded.updated,actor=excluded.actor",params![key,day,body,rev+1,at,actor])?;
        tx.execute("INSERT INTO journal_history(project,day,previous,revision,at,actor,kind) VALUES(?,?,?,?,?,?,'edit')",params![key,day,old["body"].as_str(),rev+1,at,actor])?;
        let result=page(&tx,&key,name,&day)?;
        tx.commit()?;
        let _=events.send(json!({"type":"journal:changed","project":name,"day":day}).to_string());
        Ok(success(result))
    }).await
}
