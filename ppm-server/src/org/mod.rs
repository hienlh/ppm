use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, patch, post, put},
    Json, Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(crate) mod members;
pub(crate) mod rules;
pub(crate) use rules::guard::{
    check_manager_rules, seed_manager_rules, RulesGuard, RulesTarget,
};
pub(crate) use rules::manager_rules_view;
pub(crate) use rules::change_cards::{
    announce_org_change, OrgChange, OrgChangeKind, OrgFieldChange,
};
pub(crate) use rules::own_rules::{save_own_rules, OwnRules};
pub(crate) use rules::rekey::{carried_project_rules, rekey_project_rules, write_joined_rules};
pub(crate) use rules::review::{
    review_rules_change, sweep_stale_rules_cards_in_db,
};
pub(crate) use rules::write::{apply_manager, decide_layer_from_telegram, decide_manager_from_telegram};
pub(crate) mod role;
mod view;
pub fn routes() -> Router<Server> {
    Router::new()
        .merge(members::routes())
        .route("/api/org/rules/merged", get(rules::merged::get))
        .route("/api/org/rules/layer", get(rules::detail).put(rules::write::save))
        .route("/api/org/rules/layer/decision", post(rules::write::decide))
        .route("/api/org/rules/history", get(rules::history))
        .route("/api/org", get(chart).post(|| async { (StatusCode::NOT_FOUND, "404 Not Found") }))
        .route("/api/org/settings", put(settings))
        .route("/api/org/departments", post(add_department))
        .route(
            "/api/org/departments/{id}",
            patch(update_department).delete(delete_department),
        )
}
fn missing(msg: impl Into<String>) -> Failure {
    Failure(StatusCode::NOT_FOUND, msg.into())
}
fn conflict(msg: impl Into<String>) -> Failure {
    Failure(StatusCode::CONFLICT, msg.into())
}
fn body(raw: &Bytes) -> Result<Value, Failure> {
    serde_json::from_slice::<Value>(raw)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| api::bad("A JSON object is required"))
}
fn id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}
fn optional_id(b: &Value, key: &str, error: &str) -> Result<Option<String>, Failure> {
    if b[key].is_null() || b[key] == "" {
        return Ok(None);
    }
    b[key]
        .as_str()
        .filter(|v| id_ok(v))
        .map(|v| Some(v.into()))
        .ok_or_else(|| api::bad(error))
}
fn label(v: &Value, max: usize, error: &str) -> Result<String, Failure> {
    let text = v
        .as_str()
        .unwrap_or("")
        .split(|c: char| c.is_ascii_control() || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() || text.chars().count() > max {
        return Err(api::bad(error));
    }
    Ok(text)
}
/// An agent title as the chart stores it (one line, at most 60 characters); None when unusable.
pub(crate) fn clean_title(text: &str) -> Option<String> {
    label(&json!(text), 60, "").ok()
}
pub(crate) fn enabled(db: &Connection) -> Result<bool, Failure> {
    Ok(db.query_row("SELECT coalesce((SELECT json_extract(value,'$.enabled') FROM settings WHERE key='agent_org'),0)",[],|r|r.get(0))?)
}
pub(crate) fn is_enabled(db: &Connection) -> Result<bool, Failure> {
    enabled(db)
}
pub(crate) fn neutralize_block_markers(text: &str) -> String {
    let mut out = text.to_owned();
    for &marker in rules::sentinels::MARKERS {
        if out.contains(marker) {
            out = out.replace(marker, &marker.replacen('<', "<\u{200b}", 1));
        }
    }
    out
}
pub(crate) fn rules_added_since(approved: &str, accepted: &str) -> Vec<String> {
    rules::diff::changes(approved, accepted).0
}
pub(crate) fn manager_template(db: &Connection) -> String {
    rules::guard::template(db)
}
pub(crate) fn read_manager_rules(
    db: &Connection,
    project_key: &str,
) -> Result<Option<(Option<String>, Option<String>)>, Failure> {
    Ok(rules::guard::read_project_rules(db, project_key)?.map(|r| (r.approved, r.accepted)))
}
/// A team chat's turn: its project's manager-only rules note, once (`org-rules-turn-on.ts`).
pub(crate) async fn announce_manager_only_rules_for(s: &Server, session_id: &str) {
    rules::guard::announce_manager_only_rules_for(s, session_id).await
}
pub(crate) fn merged_rules_text(db: &Connection, session_id: &str) -> Result<Option<String>, Failure> {
    rules::merged::text_for_session(db, session_id)
}
fn require(db: &Connection) -> Result<(), Failure> {
    if enabled(db)? {
        Ok(())
    } else {
        Err(conflict("The agent org chart is turned off"))
    }
}
fn changed(s: &Server, names: &[String]) {
    let _ = s
        .events
        .send(json!({"type":"org:changed","projects":names}).to_string());
}
fn project(db: &Connection, name: &str) -> Result<String, Failure> {
    db.query_row("SELECT path FROM projects WHERE name=?", [name], |r| {
        r.get(0)
    })
    .optional()?
    .ok_or_else(|| missing(format!("No project named \"{name}\"")))
}
fn project_name(db: &Connection, key: &str) -> Result<String, Failure> {
    Ok(db
        .query_row(&crate::chat::remembered_approvals::key_join("SELECT name FROM projects WHERE path=?"), [key], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or_else(|| key.rsplit('/').next().unwrap_or(key).to_owned()))
}
pub(crate) fn forget_session_in_db(db: &Connection, ids: &[String]) -> Result<Vec<String>, Failure> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let now = jiff::Timestamp::now().as_millisecond();
    let mut touched = Vec::new();
    let mut member: Option<(String, String, Option<String>)> = None;
    for id in ids {
        if let Some(m) = db
            .query_row(
                "SELECT session_id, project_key, superior_session_id FROM org_members WHERE session_id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        {
            member = Some(m);
            break;
        }
    }
    if let Some((ref sid, ref key, ref sup)) = member {
        if !touched.contains(key) {
            touched.push(key.clone());
        }
        let parent = sup.as_deref().filter(|up| {
            members::row(db, up).is_ok_and(|p| p["archivedAt"].is_null() && p["projectKey"] == *key)
        });
        for id in ids {
            db.execute(
                "UPDATE org_members SET superior_session_id=?, updated_at=? WHERE superior_session_id=?",
                params![parent, now, id],
            )?;
            db.execute(
                "UPDATE org_departments SET head_session_id=NULL WHERE head_session_id=?",
                [id],
            )?;
        }
        db.execute("DELETE FROM org_members WHERE session_id=?", [sid])?;
    } else {
        for id in ids {
            let mut q = db.prepare(
                "SELECT DISTINCT project_key FROM org_members WHERE superior_session_id=?1
                 UNION SELECT DISTINCT project_key FROM org_departments WHERE head_session_id=?1",
            )?;
            for key in q.query_map([id], |r| r.get::<_, String>(0))? {
                let key = key?;
                if !touched.contains(&key) {
                    touched.push(key);
                }
            }
            drop(q);
            db.execute(
                "UPDATE org_members SET superior_session_id=NULL, updated_at=? WHERE superior_session_id=?",
                params![now, id],
            )?;
            db.execute(
                "UPDATE org_departments SET head_session_id=NULL WHERE head_session_id=?",
                [id],
            )?;
        }
    }
    let mut names = Vec::new();
    for key in touched {
        names.push(project_name(db, &key)?);
    }
    Ok(names)
}

pub(crate) fn announce_org_changed(s: &Server, names: &[String]) {
    changed(s, names);
}
pub(crate) fn project_name_for_key(db: &Connection, key: &str) -> Result<String, Failure> {
    project_name(db, key)
}
/// The project whose manager chat (or one of whose agents) opened this chat, directly or through other chats it opened:
/// the chats `.ppm/child.md` reaches. `None` for a manager, an agent, the PPM Assistant or a chat nobody of the org opened.
pub(crate) fn child_project_key(db: &Connection, session_id: &str) -> Result<Option<String>, Failure> {
    rules::child_project_key(db, session_id)
}
pub(crate) fn is_org_chat(db: &Connection, session_id: &str) -> Result<bool, Failure> {
    rules::is_org_chat(db, session_id)
}
pub(crate) fn oversees(db: &Connection, caller: &str, target: &str) -> Result<bool, Failure> {
    rules::oversees(db, caller, target)
}
pub(crate) fn active_departments(db: &Connection, project_key: &str) -> Result<Vec<(String, String)>, Failure> {
    let mut stmt = db.prepare(
        "SELECT id, name FROM org_departments WHERE project_key=? AND archived_at IS NULL ORDER BY created_at, id",
    )?;
    let rows = stmt
        .query_map([project_key], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

async fn settings(State(s): State<Server>, raw: Bytes) -> Reply {
    let value = body(&raw)
        .ok()
        .and_then(|v| v["enabled"].as_bool())
        .ok_or_else(|| api::bad("enabled must be true or false"))?;
    let turned_on = api::db(s.clone(), move |db| {
        let was_on = enabled(db)?;
        db.execute(
            "INSERT INTO settings(key,value) VALUES('agent_org',?) ON CONFLICT(key) DO UPDATE SET value=json_patch(value,excluded.value)",
            [json!({"enabled":value}).to_string()],
        )?;
        Ok(value && !was_on)
    })
    .await?;
    changed(&s, &[]);
    crate::assistant::telegram::bridge::refresh_commands();
    if turned_on {
        rules::guard::announce_manager_only_rules(&s, None).await;
    }
    Ok(api::ok(json!({"enabled": value})))
}
fn dept(db: &Connection, id: &str) -> Result<Value, Failure> {
    db.query_row("SELECT project_key,name,head_session_id,created_at,archived_at FROM org_departments WHERE id=?",[id],|r|Ok(json!({"id":id,"projectKey":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"headSessionId":r.get::<_,Option<String>>(2)?,"createdAt":r.get::<_,i64>(3)?,"archivedAt":r.get::<_,Option<i64>>(4)?}))).optional()?.ok_or_else(||missing("No such department"))
}
fn head(db: &Connection, key: &str, id: Option<String>) -> Result<Option<String>, Failure> {
    if let Some(id) = &id {
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM org_members WHERE project_key=?1 AND session_id=?2 AND archived_at IS NULL UNION ALL SELECT 1 FROM manager_chats WHERE project_key=?1 AND session_id=?2)",params![key,id],|r|r.get::<_,bool>(0))?{return Err(api::bad("A department's head must be an agent of the project or its manager chat"));}
    }
    Ok(id)
}
const BAD_NAME: &str = "A department name is required, one line of at most 40 characters";
async fn add_department(
    State(s): State<Server>,
    raw: Bytes,
) -> Result<(StatusCode, Json<Value>), Failure> {
    let b = body(&raw)?;
    let name = b["project"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| api::bad("project is required"))?
        .to_owned();
    let requested = optional_id(&b, "headSessionId", "headSessionId is not a session id")?;
    api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;require(&tx)?;
        let key=project(&tx,&name)?;
        let title=label(&b["name"],40,BAD_NAME)?;
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM org_departments WHERE project_key=? AND name=? COLLATE NOCASE AND archived_at IS NULL)",params![key,title],|r|r.get::<_,bool>(0))?{return Err(conflict(format!("{name} already has a department named \"{title}\"")));}
        if tx.query_row("SELECT COUNT(*) FROM org_departments WHERE project_key=? AND archived_at IS NULL",[&key],|r|r.get::<_,i64>(0))?>=20{return Err(conflict(format!("{name} already has 20 departments")));}
        let id=uuid::Uuid::new_v4().to_string();
        tx.execute("INSERT INTO org_departments VALUES(?,?,?,?,?,NULL)",params![id,key,title,head(&tx,&key,requested)?,jiff::Timestamp::now().as_millisecond()])?;
        let row=dept(&tx,&id)?;tx.commit()?;changed(&s,&[name]);Ok((StatusCode::CREATED,api::ok(json!({"department":row}))))
    }).await
}
async fn update_department(State(s): State<Server>, Path(id): Path<String>, raw: Bytes) -> Reply {
    if !id_ok(&id) {
        return Err(api::bad("Invalid department id"));
    }
    let b = body(&raw)?;
    let requested = optional_id(&b, "headSessionId", "headSessionId is not a session id")?;
    api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;require(&tx)?;
        let row=dept(&tx,&id)?;if !row["archivedAt"].is_null(){return Err(missing("No such department"));}
        let key=row["projectKey"].as_str().unwrap();let name=project_name(&tx,key)?;
        if let Some(v)=b.get("name"){let title=label(v,40,BAD_NAME)?;
            if tx.query_row("SELECT EXISTS(SELECT 1 FROM org_departments WHERE project_key=? AND name=? COLLATE NOCASE AND id<>? AND archived_at IS NULL)",params![key,title,id],|r|r.get::<_,bool>(0))?{return Err(conflict(format!("There is already a department named \"{title}\"")));}
            tx.execute("UPDATE org_departments SET name=? WHERE id=?",params![title,id])?;
        }
        if b.get("headSessionId").is_some(){tx.execute("UPDATE org_departments SET head_session_id=? WHERE id=?",params![head(&tx,key,requested)?,id])?;}
        let current=dept(&tx,&id)?;tx.commit()?;if b.get("name").is_some() || b.get("headSessionId").is_some(){changed(&s,&[name]);}Ok(api::ok(json!({"department":current})))
    }).await
}
async fn delete_department(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    if !id_ok(&id) {
        return Err(api::bad("Invalid department id"));
    }
    api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        require(&tx)?;
        let row = dept(&tx, &id)?;
        let name = project_name(&tx, row["projectKey"].as_str().unwrap())?;
        tx.execute(
            "UPDATE org_members SET department_id=NULL,updated_at=? WHERE department_id=?",
            params![jiff::Timestamp::now().as_millisecond(), id],
        )?;
        tx.execute("DELETE FROM org_departments WHERE id=?", [id])?;
        tx.commit()?;
        changed(&s, &[name]);
        Ok(api::ok(json!({"removed":true})))
    })
    .await
}
pub(crate) fn view_in_db(db: &Connection, s: &Server, project_filter: Option<&str>) -> Result<Value, Failure> {
    let on = enabled(db)?;
    let mut projects = Vec::new();
    // Read only for when each child chat last did anything; a chart without it still draws.
    let trace = if on { crate::session_trace::open(&s.home).ok() } else { None };
    if on {
        let mut query = db.prepare("SELECT k FROM (SELECT project_key AS k FROM manager_chats UNION SELECT project_key FROM org_members UNION SELECT project_key FROM org_departments WHERE archived_at IS NULL) LEFT JOIN projects p ON p.path=k ORDER BY coalesce(p.sort_order,2147483647),k")?;
        for path in query.query_map([], |r| r.get::<_, String>(0))? {
            let key = path?;
            let name = project_name(db, &key)?;
            if project_filter.is_some_and(|v| !v.is_empty() && v != name) {
                continue;
            }
            let mut ds = db.prepare("SELECT id FROM org_departments WHERE project_key=? AND archived_at IS NULL ORDER BY created_at,id")?;
            let mut departments = Vec::new();
            for id in ds.query_map([&key], |r| r.get::<_, String>(0))? {
                let mut row = dept(db, &id?)?;
                let obj = row.as_object_mut().unwrap();
                obj.remove("projectKey");
                obj.remove("archivedAt");
                row["projectName"] = json!(name);
                departments.push(row);
            }
            let (manager, members) = view::people(db, s, &key, &name)?;
            let (children, counts, active) = view::children(db, s, &name, &manager, &members, trace.as_ref())?;
            projects.push(json!({"name":name,"path":key,"departments":departments,"members":members,"manager":manager,"children":children,"childCounts":counts,"activeChildCounts":active}));
        }
    }
    Ok(json!({"enabled":on,"assistant":{"sessionId":crate::assistant::sessions::main_id(db)?},"projects":projects}))
}

async fn chart(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Reply {
    api::db(s.clone(), move |db| {
        Ok(api::ok(view_in_db(db, &s, q.get("project").map(String::as_str))?))
    })
    .await
}
