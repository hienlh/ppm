//! Read provider facts freely; changing who may spend or clearing a hold always asks, even in Full mode.
use super::{settings_catalog::{Entry,Spec,WriteCall}, settings_entries::Base};
use rusqlite::Connection;
use serde_json::{json,Value};

fn field(db: &Connection,id: &str) -> Value {
    crate::accounts::store::account(db,"codex",id).ok().flatten().unwrap_or(Value::Null)
}
fn readonly(_: &Value) -> Option<&'static str> { Some("Provider status is read-only") }
fn whole(v:&Value)->String { v.as_str().and_then(|s|s.parse::<f64>().ok()).map(|n|format!("{n:.0}")).unwrap_or_else(||v.as_str().unwrap_or("unknown").into()) }
fn status(usage:&Value,account:&Value)->String {
    let raw=&usage["codexRateLimits"];
    let mut lines=Vec::new();
    if let Some(allowed)=raw["ordinaryUsageAllowed"].as_bool(){lines.push(format!("Included usage: {}",if allowed{"available"}else{"blocked"}));}
    let mut buckets=raw["rateLimitsByLimitId"].as_object().cloned().unwrap_or_default();
    if raw["rateLimits"].is_object(){buckets.insert(raw["rateLimits"]["limitId"].as_str().unwrap_or("codex").into(),raw["rateLimits"].clone());}
    for (id,b) in buckets {
        if b["credits"].is_object(){let c=&b["credits"];lines.push(format!("{id} credits: {}",if c["unlimited"]==true{"unlimited".into()}else if !c["balance"].is_null(){whole(&c["balance"])}else if c["hasCredits"]==true{"available".into()}else{"none reported".into()}));}
        if let Some(reason)=b["rateLimitReachedType"].as_str(){lines.push(format!("{id}: {reason}"));}
        if b["individualLimit"].is_object(){let l=&b["individualLimit"];lines.push(format!("{id} spend: {} / {} {}",whole(&l["used"]),whole(&l["limit"]),l["unit"].as_str().unwrap_or("credits")));}
        if let Some(reached)=b["spendControlReached"].as_bool(){lines.push(format!("{id} spend cap: {}",if reached{"reached"}else{"not reached"}));}
        for slot in ["primary","secondary"] {let w=&b[slot];if let Some(p)=w["usedPercent"].as_f64(){lines.push(format!("{id} {}h: {p:.0}% · reset {}",w["windowDurationMins"].as_i64().unwrap_or(0)/60,w["resetsAt"].as_i64().and_then(|s|jiff::Timestamp::from_second(s).ok()).map(|t|t.to_string()).unwrap_or_else(||"not reported".into())));}}
    }
    if crate::accounts::codex_credit_hold::active(account,chrono::Utc::now().timestamp()){lines.push(crate::accounts::codex_credit_hold::message(account));}
    if let Some(at)=usage["lastFetchedAt"].as_str(){lines.push(format!("Read {at}"));}
    if lines.is_empty(){"No credit reading yet".into()}else{lines.join("\n")}
}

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
                json!(status(&usage,&field(db,&read)))
            },|_,_|WriteCall{method:"PATCH",path:String::new(),body:Value::Null}).never(readonly));
    }
    let projects: Vec<String> = db.prepare("SELECT name FROM projects ORDER BY name").and_then(|mut s|s.query_map([],|r|r.get(0))?.collect()).unwrap_or_default();
    for project in projects {
        let (read,write)=(project.clone(),project.clone());
        rows.push(Base::card(format!("accounts.codex.fallback.{project}"),"accounts",format!("Accounts → Codex → {project} → Approved fallback accounts"),Spec::IdList{max_items:100})
            .with(move|db|crate::accounts::codex_fallback::list(db,&read),move|_,v|WriteCall{method:"PUT",path:"/api/codex-fallback".into(),body:json!({"project":write,"accountIds":v})})
            .reason("It changes which account receives this project's data and spending")
            .noted("Empty keeps the normal account but disables fallback. A project marked Business accounts only accepts Business or Team accounts; no ambient fallback."));
        let (read,write)=(project.clone(),project.clone());
        rows.push(Base::card(format!("accounts.codex.business_only.{project}"),"accounts",format!("Accounts → Codex → {project} → Business accounts only"),Spec::Boolean)
            .with(move|db|json!(crate::accounts::codex_fallback::business_only(db,&read)),move|_,v|WriteCall{method:"PUT",path:"/api/codex-fallback".into(),body:json!({"project":write,"businessOnly":v})})
            .reason("It decides which kind of account may receive this project's data and spending")
            .noted("When on, this project falls back only to Business or Team Codex accounts. Off by default."));
    }
    rows
}
