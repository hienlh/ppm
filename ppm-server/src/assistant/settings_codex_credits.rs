//! Read provider facts freely; changing who may spend or clearing a hold always asks, even in Full mode.
use super::{settings_catalog::{Entry,Spec,WriteCall}, settings_entries::Base};
use rusqlite::Connection;
use serde_json::{json,Value};

fn field(db: &Connection,id: &str) -> Value {
    crate::accounts::store::account(db,"codex",id).ok().flatten().unwrap_or(Value::Null)
}
fn readonly(_: &Value) -> Option<&'static str> { Some("Provider status is read-only") }

pub(super) fn rows(db: &Connection) -> Vec<Entry> {
    let mut rows = Vec::new();
    for a in crate::accounts::store::all(db,"codex").unwrap_or_default() {
        let Some(id)=a["id"].as_str().map(str::to_owned) else {continue};
        let label=a["label"].as_str().unwrap_or(&id).to_owned();
        let (read,write)=(id.clone(),id.clone());
        rows.push(Base::card(format!("accounts.codex.{id}.credit_hold"),"accounts",format!("Accounts → Codex → {label} → Credit hold"),Spec::Boolean)
            .with(move|db| json!(crate::accounts::codex_credit_hold::active(&field(db,&read),chrono::Utc::now().timestamp())),move|_,_|WriteCall{method:"PATCH",path:format!("/api/codex-accounts/{write}"),body:json!({"clearCreditHold":true})})
            .reason("Clearing a hold early allows this account to spend again")
            .never(|v| if v==&json!(true){Some("Only a provider depletion event can create a hold")}else{None}));
        let read=id.clone();
        rows.push(Base::direct(format!("accounts.codex.{id}.credit_status"),"accounts",format!("Accounts → Codex → {label} → Credits and limits"),Spec::Text{max_length:20000,multiline:true})
            .with(move|db| {
                let usage=crate::accounts::codex_usage_cache::stored(db,&read).unwrap_or_default();
                json!(json!({"quota":usage["codexRateLimits"],"weeklyReset":usage["sevenDayResetsAt"],"hold":field(db,&read)["creditHold"],"lastFetchedAt":usage["lastFetchedAt"]}).to_string())
            },|_,_|WriteCall{method:"PATCH",path:String::new(),body:Value::Null}).never(readonly));
    }
    let projects: Vec<String> = db.prepare("SELECT name FROM projects ORDER BY name").and_then(|mut s|s.query_map([],|r|r.get(0))?.collect()).unwrap_or_default();
    for project in projects {
        let (read,write)=(project.clone(),project.clone());
        rows.push(Base::card(format!("accounts.codex.fallback.{project}"),"accounts",format!("Accounts → Codex → {project} → Approved fallback accounts"),Spec::IdList{max_items:100})
            .with(move|db|crate::accounts::codex_fallback::list(db,&read),move|_,v|WriteCall{method:"PUT",path:"/api/codex-fallback".into(),body:json!({"project":write,"accountIds":v})})
            .reason("It changes which account receives this project's data and spending")
            .noted("Empty keeps the normal account but disables fallback. Nxsys requires Business accounts; no ambient fallback."));
    }
    rows
}
