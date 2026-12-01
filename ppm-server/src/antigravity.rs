use crate::{api, basic::settings_store, Server};
use axum::{body::Bytes,extract::{Path,State},http::StatusCode,routing::{get,patch,post,put},Router};
use rusqlite::Connection;
use serde_json::{json,Value};
mod login;

pub fn routes()->Router<Server> {
    Router::new()
        .merge(login::routes())
        .route("/api/antigravity-accounts",get(list))
        .route("/api/antigravity-accounts/strategy",put(strategy))
        .route("/api/antigravity-accounts/usage",get(usage))
        .route("/api/antigravity-accounts/pick",post(pick))
        .route("/api/antigravity-accounts/{id}",patch(update).delete(remove))
}

fn executable(home:&std::path::Path)->Option<std::path::PathBuf> {
    std::env::var_os("ANTIGRAVITY_AGY_EXE").map(std::path::PathBuf::from).into_iter()
        .chain([home.join(".local/bin/agy")])
        .chain(std::env::var_os("HOME").map(|dir| std::path::PathBuf::from(dir).join(".local/bin/agy")))
        .chain([std::path::PathBuf::from("/usr/local/bin/agy"),"/usr/bin/agy".into()])
        .find(|p|p.is_file())
}

fn command(home:&str)->Option<tokio::process::Command> {
    let default=std::env::var_os("HOME")?;
    let account=!home.is_empty();
    let home=if account {std::path::Path::new(home)} else {std::path::Path::new(&default)};
    let mut cmd=tokio::process::Command::new(executable(home)?);
    cmd.env_clear().kill_on_drop(true).env("HOME",home).env("PPM_AI_CHAT","1");
    for key in ["USER","LOGNAME","PATH","LANG","LC_ALL","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS","SHELL"] {
        if let Some(v)=std::env::var_os(key){cmd.env(key,v);}
    }
    if account {cmd.env("WSL_DISTRO_NAME","ppm");}
    Some(cmd)
}

fn label(row:&Value)->String {
    let name=row["label"].as_str().unwrap_or("");
    row["planType"].as_str().filter(|p|!p.is_empty()).map_or_else(||name.to_owned(),|p|format!("{name} · {p}"))
}

async fn read_usage(row:&Value)->Value {
    let mut result=json!({"activeAccountId":row["id"],"activeAccountLabel":label(row),
        "lastFetchedAt":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true)});
    let Some(mut cmd)=command(row["home"].as_str().unwrap_or("")) else{return result};
    cmd.args(["-p","/usage","--output-format","json"]).current_dir(std::env::temp_dir()).stdin(std::process::Stdio::null());
    let Ok(Ok(out))=tokio::time::timeout(std::time::Duration::from_secs(15),cmd.output()).await else{return result};
    let Ok(raw)=serde_json::from_slice::<Value>(&out.stdout) else{return result};
    if raw["status"]!="SUCCESS"{return result;}
    let mut scoped=Vec::new();
    for (i,g) in raw.pointer("/command/data/groups").and_then(Value::as_array).into_iter().flatten().enumerate(){
        let name=g["name"].as_str().unwrap_or("Other Models");
        for b in g["buckets"].as_array().into_iter().flatten(){
            let Some(remaining)=b["remaining_fraction"].as_f64() else {continue};
            let utilization=(1.0-remaining).clamp(0.,1.);
            let weekly=b["window"]=="weekly" || b["id"].as_str().is_some_and(|s|s.contains("weekly"));
            let reset=b["reset_time"].as_str().unwrap_or("");
            let mins=reset.parse::<jiff::Timestamp>().ok().map(|t|((t.as_millisecond()-jiff::Timestamp::now().as_millisecond()) as f64/60000.).round().max(0.) as i64);
            let mut bucket=json!({"utilization":utilization,"resetsAt":reset,"resetsInMinutes":mins,"resetsInHours":mins.map(|m|(m as f64/6.).round()/10.),"windowHours":if weekly{168}else{5}});
            if i==0 || name.to_lowercase().contains("gemini") {
                let key=if weekly{"sevenDay"}else{"fiveHour"};
                result[key]=json!(utilization);
                if !reset.is_empty(){result[format!("{key}ResetsAt")]=json!(reset);}
                result[if weekly{"weekly"}else{"session"}]=bucket;
            }else{
                bucket["label"]=json!(format!("{name} · {}",if weekly{"Weekly"}else{"5-Hour"}));
                scoped.push(bucket);
            }
        }
    }
    if !scoped.is_empty(){result["weeklyScoped"]=json!(scoped);}
    result
}

async fn usage(State(s):State<Server>)->api::Reply{
    let rows=api::db(s,|db|accounts(db)).await?;
    let mut out=json!({});
    for row in rows{out[row["id"].as_str().unwrap()]=read_usage(&row).await;}
    Ok(api::ok(out))
}

async fn pick(State(s):State<Server>)->api::Reply{
    use std::sync::atomic::{AtomicUsize,Ordering};
    static NEXT:AtomicUsize=AtomicUsize::new(0);
    let (rows,strategy)=api::db(s,|db|Ok((accounts(db)?,settings_store::get(db,"ai")?.and_then(|v|v.pointer("/providers/antigravity/account_strategy").cloned())))).await?;
    let mut ranked=Vec::new();
    for row in rows.into_iter().filter(|r|r["status"]=="active"){
        let usage=read_usage(&row).await;
        let level=usage["fiveHour"].as_f64().or_else(||usage["sevenDay"].as_f64()).unwrap_or(f64::INFINITY);
        ranked.push((row,level));
    }
    if ranked.is_empty(){return Ok(api::ok(Value::Null));}
    if ranked.iter().any(|(_,v)|!v.is_finite() || *v<0.95){ranked.retain(|(_,v)|!v.is_finite() || *v<0.95);}
    let selected=match strategy.as_ref().and_then(Value::as_str) {
        Some("lowest-usage")=>ranked.iter().min_by(|a,b|a.1.total_cmp(&b.1)).unwrap(),
        Some("fill-first")=>&ranked[0],
        _ if ranked.len()>1=>&ranked[NEXT.fetch_add(1,Ordering::Relaxed)%ranked.len()],
        _=>&ranked[0],
    };
    Ok(api::ok(json!({"id":selected.0["id"],"label":label(&selected.0)})))
}

fn accounts(db:&Connection)->Result<Vec<Value>,api::Failure> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS antigravity_accounts (
        id TEXT PRIMARY KEY,label TEXT,email TEXT,plan_type TEXT,home TEXT NOT NULL,
        status TEXT NOT NULL DEFAULT 'active',added_at TEXT NOT NULL DEFAULT (datetime('now')))")?;
    let mut stmt=db.prepare("SELECT id,coalesce(label,email,substr(id,1,8)),email,plan_type,home,status,added_at
        FROM antigravity_accounts ORDER BY CASE WHEN id='default' THEN 0 ELSE 1 END,added_at")?;
    let rows=stmt.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"label":r.get::<_,String>(1)?,
        "email":r.get::<_,Option<String>>(2)?,"planType":r.get::<_,Option<String>>(3)?,"home":r.get::<_,String>(4)?,
        "status":if r.get::<_,String>(5)?=="disabled"{"disabled"}else{"active"},"addedAt":r.get::<_,String>(6)?})))?;
    Ok(rows.collect::<Result<Vec<_>,_>>()?)
}

async fn list(State(s):State<Server>)->api::Reply {
    api::db(s,|db|{
        let strategy=settings_store::get(db,"ai")?.and_then(|v|v.pointer("/providers/antigravity/account_strategy").cloned()).unwrap_or(json!("round-robin"));
        Ok(api::ok(json!({"accounts":accounts(db)?,"strategy":strategy})))
    }).await
}

async fn strategy(State(s):State<Server>,raw:Bytes)->api::Reply {
    let body:Value=serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let value=body["strategy"].clone();
    if !matches!(value.as_str(),Some("round-robin"|"fill-first"|"lowest-usage")) {return Err(api::bad("strategy must be one of: round-robin, fill-first, lowest-usage"));}
    api::db(s,move|db|{
        let mut ai=settings_store::get(db,"ai")?.unwrap_or(json!({}));
        if ai.pointer("/providers/antigravity").is_none(){ai["providers"]["antigravity"]=json!({"type":"cli"});}
        ai["providers"]["antigravity"]["account_strategy"]=value.clone();
        settings_store::put(db,"ai",&ai)?;
        Ok(api::ok(json!({"strategy":value})))
    }).await
}

async fn update(State(s):State<Server>,Path(id):Path<String>,raw:Bytes)->api::Reply {
    let body:Value=serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let status=match body["status"].as_str(){Some("active")=>"active",Some("disabled")=>"disabled",_=>return Err(api::bad("status must be active or disabled"))};
    api::db(s,move|db|{
        let rows=accounts(db)?;
        let Some(mut row)=rows.into_iter().find(|v|v["id"]==id) else {return Err(api::Failure(StatusCode::NOT_FOUND,"Account not found".into()));};
        db.execute("UPDATE antigravity_accounts SET status=? WHERE id=?",rusqlite::params![status,id])?;
        row["status"]=json!(status);
        Ok(api::ok(row))
    }).await
}

async fn remove(State(s):State<Server>,Path(id):Path<String>)->api::Reply {
    let home=s.home.clone();
    api::db(s,move|db|{
        let row=accounts(db)?.into_iter().find(|v|v["id"]==id);
        db.execute("DELETE FROM antigravity_accounts WHERE id=?",[&id])?;
        if let Some(row)=row.filter(|_|uuid::Uuid::parse_str(&id).is_ok()) {
            let managed=home.join("antigravity-accounts").join(id);
            if row["home"].as_str()==managed.to_str(){let _=std::fs::remove_dir_all(managed);}
        }
        Ok(api::ok(json!({"removed":true})))
    }).await
}
