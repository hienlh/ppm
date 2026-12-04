use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, State},
    routing::{get, post},
    Router,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};

pub fn read(db: &rusqlite::Connection, key: &str) -> Result<Value, api::Failure> {
    let raw: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key=?", [key], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(serde_json::from_str(raw.as_deref().unwrap_or("{}"))?)
}
fn save(db: &rusqlite::Connection, key: &str, value: &Value) -> Result<(), api::Failure> {
    db.execute("INSERT INTO settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",rusqlite::params![key,value.to_string()])?;
    Ok(())
}
fn catalog() -> Vec<Value> {
    serde_json::from_str(include_str!("intros.json")).expect("valid feature list")
}
fn key(item: &Value) -> Option<(&str, &str)> {
    if let Some(pref) = item["uiPref"].as_str() {
        return Some(("ui_prefs", pref));
    }
    Some(match item["setting"].as_str()? {
        "voice_messages" => ("voice_message", "enabled"),
        "voice_self_learning" => ("voice_message", "self_learning"),
        "assistant_permission_mode" => ("assistant", "permission_mode"),
        "assistant_settings_tools" => ("assistant", "settings_tools"),
        "web_browser" => ("web_browser", "enabled"),
        "remembered_approvals" => ("remembered_approvals", "enabled"),
        "telegram_card_desk" => ("clawbot", "card_desk"),
        "agent_org" => ("agent_org", "enabled"),
        "smart_approvals" => ("smart_approvals", "enabled"),
        _ => return None,
    })
}
fn effective(db: &rusqlite::Connection, item: &Value) -> Result<Option<bool>, api::Failure> {
    if let Some((k, f)) = key(item) {
        let v = read(db, k)?;
        return Ok(if f == "permission_mode" {
            match v[f].as_str() {
                Some("full") => Some(true),
                Some("ask") => Some(false),
                _ => None,
            }
        } else {
            v[f].as_bool()
        });
    }
    let ai = read(db, "ai")?;
    let mut choices = item["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| ai["ppm_tools"][t.as_str()?].as_bool());
    Ok(choices.next().map(|first| first || choices.any(|b| b)))
}
/// Writes the feature's switches; answers the chats Smart approvals' upgrade moved from Ask to Smart, for the caller to
/// put in force once the write is committed.
fn set(db: &rusqlite::Connection, item: &Value, on: bool) -> Result<Vec<String>, api::Failure> {
    if item["setting"] == "smart_approvals" && on {
        return crate::smart_approval::upgrade::apply_smart_approvals_upgrade(db);
    }
    if let Some((k, f)) = key(item) {
        let mut value = read(db, k)?;
        value[f] = if f == "permission_mode" {
            json!(if on { "full" } else { "ask" })
        } else {
            json!(on)
        };
        save(db, k, &value)?;
        return Ok(vec![]);
    }
    let mut value = read(db, "ai")?;
    for t in item["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        value["ppm_tools"][t] = json!(on);
    }
    save(db, "ai", &value)?;
    Ok(vec![])
}
/// Records "decided in Settings" inside a caller-owned `BEGIN IMMEDIATE` transaction so a settings write
/// and its feature-intro settlement commit or roll back atomically. True when anything was written.
pub(crate) fn settle_decided_in_tx(tx: &rusqlite::Transaction<'_>) -> Result<bool, api::Failure> {
    let mut states = read(tx, "feature_intros")?;
    let mut changed = false;
    for item in catalog() {
        let id = item["id"].as_str().unwrap();
        if !states[id]["answer"].is_null() {
            continue;
        }
        if let Some(on) = effective(tx, &item)? {
            let state = states.as_object_mut().unwrap().entry(id).or_insert_with(|| json!({"skips":0}));
            state["via"] = json!("settings");
            state["answeredAt"] = json!(format!("{:.3}", jiff::Timestamp::now()));
            state["answer"] = json!(if on { "on" } else { "off" });
            changed = true;
        }
    }
    if changed {
        save(tx, "feature_intros", &states)?;
    }
    Ok(changed)
}
/// Records "decided in Settings" for every unanswered feature whose switches are already set: the user chose
/// there, so the tour never asks. True when anything was written.
pub(crate) fn settle_decided_in_settings(db: &mut rusqlite::Connection) -> Result<bool, api::Failure> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let changed = settle_decided_in_tx(&tx)?;
    tx.commit()?;
    Ok(changed)
}
pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/feature-intros", get(view))
        .route("/api/feature-intros/{id}/{action}", post(change))
}
async fn view(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| Ok(api::ok(view_in(db)?))).await
}
/// `featureIntrosView`: settles the features decided in Settings, then lists the questions still open.
pub(crate) fn view_in(db: &mut rusqlite::Connection) -> Result<Value, api::Failure> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut states = read(&tx, "feature_intros")?;
    let mut changed = false;
    let mut pending = vec![];
    let mut marked = vec![];
    for item in catalog() {
        let id = item["id"].as_str().unwrap();
        if states[id]["answer"].is_null() {
            if let Some(on) = effective(&tx, &item)? {
                let state = states
                    .as_object_mut()
                    .unwrap()
                    .entry(id)
                    .or_insert_with(|| json!({"skips":0}));
                state["via"] = json!("settings");
                state["answeredAt"] = json!(format!("{:.3}", jiff::Timestamp::now()));
                state["answer"] = json!(if on { "on" } else { "off" });
                changed = true;
            }
        }
        let st = &states[id];
        if st["via"] == "skips" && st["seenInSettings"] != true {
            marked.push(id.to_owned());
        }
        if st["answer"].is_null()
            && (item["setting"] != "voice_self_learning"
                || read(&tx, "voice_message")?["enabled"] == true)
        {
            pending.push(item);
        }
    }
    if changed {
        save(&tx, "feature_intros", &states)?;
    }
    tx.commit()?;
    let existing: bool =
        db.query_row("SELECT EXISTS(SELECT 1 FROM chat_sessions)", [], |r| {
            r.get(0)
        })?;
    Ok(json!({"pending":pending,"newInSettings":marked,"isExistingUser":existing}))
}
async fn change(
    State(s): State<Server>,
    Path((id, action)): Path<(String, String)>,
    body: Bytes,
) -> api::Reply {
    let answer = if action == "answer" {
        let v: Value =
            serde_json::from_slice(&body).map_err(|_| api::bad("Expected a JSON body"))?;
        Some(match v["answer"].as_str() {
            Some("on") => true,
            Some("off") => false,
            _ => return Err(api::bad("answer must be \"on\" or \"off\"")),
        })
    } else {
        None
    };
    api::db(s.clone(),move|db|{
        let item=catalog().into_iter().find(|v|v["id"]==id).ok_or_else(||api::Failure(axum::http::StatusCode::NOT_FOUND,format!("No feature introduction named \"{id}\"")))?;
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut states=read(&tx,"feature_intros")?;
        let mut state=states.get(&id).cloned().unwrap_or(json!({"answer":null,"skips":0}));
        let before=state.clone();let now=jiff::Timestamp::now();let stamp=format!("{now:.3}");
        let mut saved=None::<(Value,Value)>;let mut moved=vec![];
        if action=="seen-in-settings"{state["seenInSettings"]=json!(true);}
        else if action!="skip" && action!="answer"{return Err(api::Failure(axum::http::StatusCode::NOT_FOUND,"Not found".into()));}
        else if state["answer"].is_null(){
            if let Some(on)=answer{
                let previously=effective(&tx,&item)?;
                let chosen=previously.unwrap_or(on);
                if previously.is_none(){
                    let before=crate::assistant::current_settings(&tx)?;
                    moved=set(&tx,&item,on)?;
                    saved=Some((before,crate::assistant::current_settings(&tx)?));
                }
                state["answer"]=json!(if chosen{"on"}else{"off"});state["via"]=json!(if previously.is_some(){"settings"}else{"tour"});state["answeredAt"]=json!(stamp);
            }else if state["lastSkipAt"].as_str().and_then(|v|v.parse::<jiff::Timestamp>().ok()).is_none_or(|last|now.as_second()-last.as_second()>=43200){
                let n=state["skips"].as_u64().unwrap_or(0)+1;state["skips"]=json!(n);state["lastSkipAt"]=json!(stamp);
                if n>=3{state["answer"]=json!("off");state["via"]=json!("skips");state["answeredAt"]=json!(stamp);}
            }
        }
        states[&id]=state.clone();save(&tx,"feature_intros",&states)?;tx.commit()?;
        // The answer may have written the Assistant's settings: whoever depends on them hears it, as after a pane save.
        if let Some((before,after))=&saved{
            s.assistant_saves.notify(before,after);
            if item["setting"]=="telegram_card_desk"{
                crate::assistant::telegram::bridge::refresh_card_desk(&s);
            }
            // `applyChatPermissionMode` for every chat moved from Ask to Smart: its open tab is told, a live subprocess restarts.
            for id in &moved { let canonical=s.chats.canonical_of(id); s.chats.put_mode_in_force(&s, id, &canonical, "acceptEdits"); }
            if item["setting"]=="smart_approvals" && state["answer"]=="on" {
                let _ = s.events.send(json!({"type":"approvals:rules_changed"}).to_string());
                let _ = s.events.send(json!({"type":"settings:changed","section":"ai"}).to_string());
            }
        }
        if before!=state || action=="skip"{let _=s.events.send(json!({"type":"feature-intros:changed","id":id,"change":if action=="seen-in-settings"{"seen"}else{&action},"answer":state["answer"]}).to_string());}
        Ok(api::ok(state))
    }).await
}
