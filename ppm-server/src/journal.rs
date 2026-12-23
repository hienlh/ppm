mod rekey;
pub(crate) mod sections;
mod summary;
pub(crate) mod write;
pub(crate) use rekey::rekey_project;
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
            "/api/journal/summary",
            axum::routing::post(summary::request),
        )
        .route("/api/journal/settings", get(settings).put(update_settings))
        .route("/api/journal/days", get(days))
        .route(
            "/api/journal/today",
            get(|| async { api::ok(json!({"day":jiff::Zoned::now().date().to_string()})) }),
        )
        .route("/api/journal/day/{day}/history", get(history))
        .route("/api/journal/history/{id}/undo", axum::routing::post(undo))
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
        change(tx,&key,name,&day,old,&body,None,"edit",&events)
    }).await
}

fn change(
    tx: rusqlite::Transaction<'_>,
    key: &str,
    name: &str,
    day: &str,
    old: Value,
    body: &str,
    undo_of: Option<i64>,
    kind: &str,
    events: &tokio::sync::broadcast::Sender<String>,
) -> Reply {
    if old["body"] == body {
        return Ok(success(old));
    }
    let revision = old["revision"].as_i64().unwrap() + 1;
    let actor = if kind == "summary" {
        json!({"kind":"daily_job","label":"Daily summary"})
    } else {
        json!({"kind":"user","label":"You"})
    }
    .to_string();
    if body.encode_utf16().count() > 200000 {
        return Ok(invalid("A journal page holds at most 200000 characters."));
    }
    let at = jiff::Timestamp::now().as_millisecond();
    tx.execute("INSERT INTO journal_pages VALUES(?,?,?,?,?,?) ON CONFLICT(project,day) DO UPDATE SET body=excluded.body,revision=excluded.revision,updated=excluded.updated,actor=excluded.actor",params![key,day,body,revision,at,actor])?;
    tx.execute("INSERT INTO journal_history(project,day,previous,revision,at,actor,kind,undo_of) VALUES(?,?,?,?,?,?,?,?)",params![key,day,old["body"].as_str(),revision,at,actor,kind,undo_of])?;
    if let Some(id) = undo_of {
        tx.execute(
            "UPDATE journal_history SET undone_by=? WHERE id=?",
            params![tx.last_insert_rowid(), id],
        )?;
    }
    let result = page(&tx, key, name, day)?;
    tx.commit()?;
    let _ = events.send(json!({"type":"journal:changed","project":name,"day":day}).to_string());
    Ok(success(result))
}

async fn history(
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
        let mut stmt=db.prepare("SELECT id,at,kind,actor,previous,revision,undo_of,undone_by FROM journal_history WHERE project=? AND day=? ORDER BY id DESC LIMIT 50")?;
        let mut rows=stmt.query([key,day])?;
        let mut items=vec![];
        while let Some(r)=rows.next()? {
            items.push(json!({"id":r.get::<_,i64>(0)?,"at":r.get::<_,i64>(1)?,"kind":r.get::<_,String>(2)?,
                "actor":serde_json::from_str::<Value>(&r.get::<_,String>(3)?)?,"previousBody":r.get::<_,String>(4)?,
                "revision":r.get::<_,i64>(5)?,"undoOf":r.get::<_,Option<i64>>(6)?,"undoneBy":r.get::<_,Option<i64>>(7)?}));
        }
        Ok(success(json!({"items":items})))
    }).await
}

async fn undo(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let Some(id) = id
        .parse::<i64>()
        .ok()
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
    else {
        return Ok(invalid("Not a change id"));
    };
    let events = s.events.clone();
    api::db(s,move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row=tx.query_row("SELECT h.project,h.day,h.previous,p.name FROM journal_history h LEFT JOIN projects p ON h.project=p.path WHERE h.id=?",[id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<String>>(3)?))).optional()?;
        let Some((key,day,body,name))=row else{return Ok((StatusCode::NOT_FOUND,Json(json!({"ok":false,"code":"not_found","error":"No such change"}))));};
        let name=if key=="__all__"{"all"}else if let Some(name)=name.as_deref(){name}else{return Ok((StatusCode::NOT_FOUND,Json(json!({"ok":false,"code":"project_not_found","error":"That page's project is no longer in PPM"}))));};
        let old=page(&tx,&key,name,&day)?;
        change(tx,&key,name,&day,old,&body,Some(id),"undo",&events)
    }).await
}

async fn days(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Reply {
    api::db(s,move|db|{
        let name=q.get("project").map(String::as_str).unwrap_or("");
        let Some(key)=scope(db,name)? else{return Ok(missing(name));};
        let before=q.get("before");
        if before.is_some_and(|d|!valid(d)){return Ok(invalid("before must be YYYY-MM-DD"));}
        let limit=q.get("limit").and_then(|x|x.parse::<f64>().ok()).filter(|n| !n.is_nan() && *n!=0.0).unwrap_or(120.0).clamp(1.0,400.0) as usize;
        let mut stmt=db.prepare("SELECT j.day,j.project,p.name FROM journal_pages j LEFT JOIN projects p ON p.path=j.project
            WHERE j.body<>'' AND (?1 IS NULL OR j.day<?1) AND (j.project=?2 OR (?2='__all__' AND p.name IS NOT NULL))
            ORDER BY j.day DESC,j.project")?;
        let mut rows=stmt.query(params![before,key])?;
        let mut days:Vec<Value>=vec![];
        let mut next=Value::Null;
        while let Some(r)=rows.next()? {
            let day:String=r.get(0)?;
            if days.last().is_none_or(|v|v["day"]!=day) {
                if days.len()==limit {next=days.last().unwrap()["day"].clone();break;}
                days.push(if name=="all"{json!({"day":day,"projects":[],"summary":false})}else{json!({"day":day})});
            }
            if name=="all" {
                let entry=days.last_mut().unwrap();
                if r.get::<_,String>(1)?=="__all__" {entry["summary"]=json!(true);}
                else if let Some(project)=r.get::<_,Option<String>>(2)? {entry["projects"].as_array_mut().unwrap().push(json!(project));}
            }
        }
        Ok(success(json!({"days":days,"nextBefore":next})))
    }).await
}

fn valid_time(value: &str) -> bool {
    matches!(value.as_bytes(),[h1,h2,b':',b'0'..=b'5',b'0'..=b'9'] if matches!((h1,h2),(b'0'..=b'1',b'0'..=b'9')|(b'2',b'0'..=b'3')))
}
fn load_settings(db: &Connection) -> Result<Value, api::Failure> {
    let raw: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| {
            r.get(0)
        })
        .optional()?;
    let config: Value = raw
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or(Value::Null);
    let journal = &config["journal"];
    Ok(
        json!({"dailySummary":journal["daily_summary"].as_bool().unwrap_or(true),
        "summaryTime":journal["summary_time"].as_str().filter(|s|valid_time(s)).unwrap_or("23:00")}),
    )
}
fn last_run(db: &Connection) -> rusqlite::Result<Option<Value>> {
    db.query_row("SELECT day,ran_at,projects,error FROM journal_runs ORDER BY day DESC LIMIT 1",[],|r|Ok(
        json!({"day":r.get::<_,String>(0)?,"at":r.get::<_,i64>(1)?,"projects":r.get::<_,i64>(2)?,"error":r.get::<_,Option<String>>(3)?})
    )).optional()
}
async fn settings(State(s): State<Server>) -> Reply {
    api::db(s, |db| {
        let mut value = load_settings(db)?;
        value["lastRun"] = json!(last_run(db)?);
        Ok(success(value))
    })
    .await
}
async fn update_settings(State(s): State<Server>, raw: Bytes) -> Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    if !body.is_object() {
        return Ok(invalid("Expected a JSON object"));
    }
    let mut patch = json!({});
    if let Some(v) = body.get("dailySummary") {
        if !v.is_boolean() {
            return Ok(invalid("dailySummary must be true or false"));
        }
        patch["daily_summary"] = v.clone();
    }
    if let Some(v) = body.get("summaryTime") {
        if !v.as_str().is_some_and(valid_time) {
            return Ok(invalid("summaryTime must be HH:MM"));
        }
        patch["summary_time"] = v.clone();
    }
    let schedule = s.journal_schedule.clone();
    let events = s.events.clone();
    api::db(s,move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO settings(key,value) VALUES('ai',?1) ON CONFLICT(key) DO UPDATE SET value=json_patch(value,?1)",[json!({"journal":patch}).to_string()])?;
        let mut result=load_settings(&tx)?;
        let run=last_run(&tx)?;
        tx.commit()?;
        schedule.send_replace(());
        let _=events.send(json!({"type":"journal:settings_changed","settings":result}).to_string());
        result["lastRun"]=json!(run);
        Ok(success(result))
    }).await
}

fn fire(
    day: jiff::civil::Date,
    time: &str,
    zone: jiff::tz::TimeZone,
) -> Result<jiff::Zoned, jiff::Error> {
    day.to_datetime(time.parse()?).to_zoned(zone)
}

pub(crate) async fn schedule(server: Server) {
    let mut changes = server.journal_schedule.subscribe();
    let mut startup = true;
    loop {
        changes.borrow_and_update();
        let settings = match api::db(server.clone(), |db| load_settings(db)).await {
            Ok(settings) => settings,
            Err(e) => {
                plog!(Warn, "journal", "", "Journal schedule: {}", e.1);
                return;
            }
        };
        let now = jiff::Zoned::now();
        if settings["dailySummary"] == true {
            let time = settings["summaryTime"].as_str().unwrap_or("23:00");
            let zone = now.time_zone().clone();
            if startup {
                for offset in (0..=2).rev() {
                    let Ok(day) = now.date().checked_sub(jiff::Span::new().days(offset)) else {
                        continue;
                    };
                    if fire(day, time, zone.clone()).is_ok_and(|at| at <= now) {
                        let date = day.to_string();
                        let ran = api::db(server.clone(), move |db| {
                            Ok(db
                                .prepare("SELECT 1 FROM journal_runs WHERE day=?")?
                                .exists([date])?)
                        })
                        .await;
                        if matches!(ran, Ok(false)) {
                            let _ = summary::run(server.clone(), day.to_string()).await;
                        }
                    }
                }
                startup = false;
                continue;
            }
            let Ok(mut at) = fire(now.date(), time, zone.clone()) else {
                return;
            };
            if at <= now {
                let Ok(tomorrow) = now.date().tomorrow() else {
                    return;
                };
                let Ok(next) = fire(tomorrow, time, zone) else {
                    return;
                };
                at = next;
            }
            let wait = std::time::Duration::from_millis(
                (at.timestamp().as_millisecond() - now.timestamp().as_millisecond()) as u64,
            );
            tokio::select! {
                _=tokio::time::sleep(wait)=>{let _=summary::run(server.clone(),at.date().to_string()).await;},
                _=changes.changed()=>{}
            }
        } else {
            startup = false;
            if changes.changed().await.is_err() {
                return;
            }
        }
    }
}
