pub mod engine;
mod sessions;
pub mod socket;
mod transcript;
use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
    Router,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/group-chat", get(list).post(create))
        .route(
            "/api/group-chat/{id}",
            get(detail).patch(settings).delete(remove),
        )
        .route("/api/group-chat/{id}/members", axum::routing::post(add))
        .route(
            "/api/group-chat/{id}/members/{member}",
            axum::routing::patch(update).delete(remove_member),
        )
        .route("/api/group-chat/{id}/message", axum::routing::post(message))
        .route("/api/group-chat/{id}/stop", axum::routing::post(stop))
        .route("/api/group-chat/{id}/resume", axum::routing::post(resume))
        .route("/api/group-chat/{id}/transcript", get(transcript::read))
        .route("/api/group-chat/{id}/feed", get(feed))
}
async fn message(State(s):State<Server>,Path(id):Path<String>,body:Bytes)->api::Reply {
    let key=id.clone();
    api::db(s.clone(),move|db|group(db,&key)).await?;
    let msg=parse(&body)?;
    let content=msg["content"].as_str().map(str::trim).filter(|v|!v.is_empty())
        .ok_or_else(||api::bad("content is required"))?;
    engine::start(s,id,content.into()).await?;
    Ok(api::ok(json!({"started":true})))
}
async fn stop(State(s):State<Server>,Path(id):Path<String>)->api::Reply {
    engine::stop(&s,&id).await?;
    Ok(api::ok(json!({"status":"paused"})))
}
async fn resume(State(s):State<Server>,Path(id):Path<String>)->api::Reply {
    engine::resume(s,id).await?;
    Ok(api::ok(json!({"status":"active"})))
}
fn parse(raw: &Bytes) -> Result<Value, api::Failure> {
    serde_json::from_slice(raw).map_err(|_| api::bad("Invalid JSON body"))
}
fn valid(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}
const GROUP:&str="SELECT json_object('id',id,'name',name,'projectName',project_name,'projectPath',project_path,'leaderSessionId',leader_session_id,'status',status,'maxTurns',max_turns,'maxCostUsd',max_cost_usd,'createdAt',created_at) FROM chat_groups";
const MEMBER:&str="SELECT json_object('id',id,'groupId',group_id,'role',role,'persona',persona,'agentType',agent_type,'model',model,'sessionId',session_id,'name',name,'color',color,'status',status,'joinedAt',joined_at) FROM chat_group_members";
const MESSAGE:&str="SELECT json_object('id',id,'groupId',group_id,'fromMember',from_member,'toMember',to_member,'kind',kind,'summary',summary,'fullSessionRef',full_session_ref,'data',json(CASE WHEN json_valid(data) THEN data END),'turnIndex',turn_index,'createdAt',created_at) FROM chat_group_messages";
fn rows(db: &Connection, sql: &str, p: impl rusqlite::Params) -> Result<Vec<Value>, api::Failure> {
    let mut q = db.prepare(sql)?;
    let rs = q.query_map(p, |r| r.get::<_, String>(0))?;
    rs.map(|s| Ok(serde_json::from_str(&s?)?)).collect()
}
fn group(db: &Connection, id: &str) -> Result<Value, api::Failure> {
    if !valid(id) {
        return Err(api::bad("Invalid group id"));
    }
    rows(db, &format!("{GROUP} WHERE id=?"), [id])?
        .pop()
        .ok_or(api::Failure(
            StatusCode::NOT_FOUND,
            "Group not found".into(),
        ))
}
fn members(db: &Connection, id: &str) -> Result<Vec<Value>, api::Failure> {
    rows(
        db,
        &format!("{MEMBER} WHERE group_id=? ORDER BY joined_at,id"),
        [id],
    )
}
fn with_members(db: &Connection, id: &str) -> Result<Value, api::Failure> {
    let mut g = group(db, id)?;
    g["members"] = json!(members(db, id)?);
    Ok(g)
}
/// Resolve the launch directory from the durable group record. Project registration
/// can change after creation, so an existing group's stored path is authoritative.
fn launch_directory(group: &Value) -> Result<std::path::PathBuf, api::Failure> {
    let path = std::path::PathBuf::from(group["projectPath"].as_str().unwrap_or_default());
    if !path.is_dir() {
        return Err(api::bad("Group working directory is no longer a directory"));
    }
    Ok(path)
}
async fn list(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> api::Reply {
    let path = q
        .get("projectPath")
        .filter(|p| !p.is_empty())
        .cloned()
        .ok_or_else(|| api::bad("projectPath is required"))?;
    api::db(s, move |db| {
        Ok(api::ok(json!(rows(
            db,
            &format!("{GROUP} WHERE project_path=? ORDER BY created_at DESC,id"),
            [path]
        )?)))
    })
    .await
}
fn insert(
    db: &Connection,
    group: &str,
    m: &Value,
    name: &str,
    role: &str,
) -> rusqlite::Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    db.execute("INSERT INTO chat_group_members(id,group_id,name,role,persona,agent_type,model,color) VALUES(?,?,?,?,?,?,?,?)",params![id,group,name,role,m["persona"].as_str(),m["agentType"].as_str(),m["model"].as_str(),m["color"].as_str()])?;
    Ok(id)
}
async fn create(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let b = parse(&raw)?;
    api::db(s,move|db|{
        let (project,path,name)=(b["projectName"].as_str().unwrap_or(""),b["projectPath"].as_str().unwrap_or(""),b["name"].as_str().unwrap_or(""));
        if project.is_empty()||path.is_empty()||name.is_empty(){return Err(api::bad("projectName, projectPath and name are required"));}
        if name.contains("..")||name.chars().any(|c|matches!(c,'/'|'\\')||c<' '){return Err(api::bad("group name must not contain path separators or control characters"));}
        let members=b["members"].as_array().map(Vec::as_slice).unwrap_or_default();
        if members.iter().filter(|m|m["role"]=="leader").count()!=1{return Err(api::bad("group must include exactly one leader"));}
        if members.iter().any(|m|m["name"].as_str().unwrap_or("").is_empty()||!matches!(m["role"].as_str(),Some("leader"|"member"))){return Err(api::bad("each member needs a name and a valid role"));}
        let tx=db.transaction()?;
        if !tx.prepare("SELECT 1 FROM projects WHERE name=? AND path=?")?.exists(params![project,path])? {
            return Err(api::bad("projectName and projectPath must match a registered project"));
        }
        let id=uuid::Uuid::new_v4().to_string();
        tx.execute("INSERT INTO chat_groups(id,project_name,project_path,name,max_turns,max_cost_usd) VALUES(?,?,?,?,?,?)",params![id,project,path,name,b["maxTurns"].as_i64().unwrap_or(10),b["maxCostUsd"].as_f64().unwrap_or(5.)])?;
        for m in members{insert(&tx,&id,m,m["name"].as_str().unwrap(),m["role"].as_str().unwrap())?;}
        let g=group(&tx,&id)?;
        tx.commit()?;
        Ok(api::ok(g))
    }).await
}
async fn detail(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    api::db(s, move |db| Ok(api::ok(with_members(db, &id)?))).await
}
async fn settings(State(s): State<Server>, Path(id): Path<String>, raw: Bytes) -> api::Reply {
    api::db(s, move |db| {
        let tx = db.transaction()?;
        group(&tx, &id)?;
        let b = parse(&raw)?;
        if let Some(v) = b.get("maxTurns") {
            let n = v
                .as_f64()
                .or_else(|| v.as_str()?.parse().ok())
                .unwrap_or(0.)
                .floor();
            if !(1.0..=50.).contains(&n) {
                return Err(api::bad("maxTurns must be 1–50"));
            }
            tx.execute(
                "UPDATE chat_groups SET max_turns=? WHERE id=?",
                params![n as i64, id],
            )?;
        }
        let g = with_members(&tx, &id)?;
        tx.commit()?;
        Ok(api::ok(g))
    })
    .await
}
async fn remove(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    // TS `archiveAndForget`: stop the burst, then archive every member's chat once the group is gone.
    if valid(&id) {
        let _ = engine::stop(&s, &id).await;
    }
    let (reply, record, roster) = api::db(s.clone(), move |db| {
        let tx = db.transaction()?;
        let record = group(&tx, &id)?;
        let roster = members(&tx, &id)?;
        tx.execute("DELETE FROM chat_groups WHERE id=?", [&id])?;
        tx.commit()?;
        Ok((api::ok(json!({"deleted":id})), record, roster))
    })
    .await?;
    for m in &roster {
        if let Some(session) = m["sessionId"].as_str().filter(|v| !v.is_empty()) {
            sessions::archive_session(&s, &record, session).await;
        }
    }
    Ok(reply)
}
fn member(db: &Connection, id: &str, mid: &str) -> Result<Value, api::Failure> {
    rows(
        db,
        &format!("{MEMBER} WHERE group_id=? AND id=?"),
        params![id, mid],
    )?
    .pop()
    .ok_or(api::Failure(
        StatusCode::NOT_FOUND,
        "Member not found".into(),
    ))
}
async fn add(State(s): State<Server>, Path(id): Path<String>, raw: Bytes) -> api::Reply {
    api::db(s, move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        group(&tx, &id)?;
        let mut b = parse(&raw)?;
        b["agentType"] = Value::Null;
        let name = b["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| api::bad("member name is required"))?;
        let role = if b["role"] == "leader" {
            tx.execute(
                "UPDATE chat_group_members SET role='member' WHERE group_id=? AND role='leader'",
                [&id],
            )?;
            "leader"
        } else {
            "member"
        };
        let mid = insert(&tx, &id, &b, name, role)?;
        let value = member(&tx, &id, &mid)?;
        tx.commit()?;
        Ok(api::ok(value))
    })
    .await
}
async fn update(
    State(s): State<Server>,
    Path((id, mid)): Path<(String, String)>,
    raw: Bytes,
) -> api::Reply {
    api::db(s,move|db|{
        if !valid(&id)||!valid(&mid){return Err(api::bad("Invalid id"));}
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;group(&tx,&id)?;
        let mut m=member(&tx,&id,&mid)?;let b=parse(&raw)?;
        if let Some(v)=b.get("name"){
            m["name"]=json!(v.as_str().map(str::trim).filter(|s|!s.is_empty()).ok_or_else(||api::bad("member name cannot be empty"))?);
        }
        for k in ["persona","model","color"]{if let Some(v)=b.get(k){m[k]=json!(v.as_str().filter(|s|!s.is_empty()));}}
        if let Some(role)=b.get("role"){
            match role.as_str(){Some("member") if m["role"]=="leader"=>return Err(api::bad("promote another member to leader before demoting this one")),
            Some("leader")=>{tx.execute("UPDATE chat_group_members SET role='member' WHERE group_id=? AND role='leader' AND id<>?",params![id,mid])?;},Some("member")=>{},_=>return Err(api::bad("invalid role"))}
            m["role"]=role.clone();
        }
        tx.execute("UPDATE chat_group_members SET name=?,role=?,persona=?,model=?,color=? WHERE id=? AND group_id=?",params![m["name"].as_str(),m["role"].as_str(),m["persona"].as_str(),m["model"].as_str(),m["color"].as_str(),mid,id])?;
        tx.commit()?;Ok(api::ok(m))
    }).await
}
async fn remove_member(
    State(s): State<Server>,
    Path((id, mid)): Path<(String, String)>,
) -> api::Reply {
    let state = s.clone();
    let (reply, record, session) = api::db(s, move |db| {
        if !valid(&id) || !valid(&mid) {
            return Err(api::bad("Invalid id"));
        }
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let record = group(&tx, &id)?;
        let m = member(&tx, &id, &mid)?;
        if members(&tx, &id)?.len() <= 1 {
            return Err(api::bad("a group needs at least one member"));
        }
        if m["role"] == "leader" {
            return Err(api::bad("reassign the leader before removing this member"));
        }
        tx.execute(
            "DELETE FROM chat_group_members WHERE group_id=? AND id=?",
            params![id, mid],
        )?;
        tx.commit()?;
        Ok((api::ok(json!({"deleted":mid})), record, m["sessionId"].as_str().map(str::to_owned)))
    })
    .await?;
    // TS `archiveMemberSession`.
    if let Some(session) = session.filter(|v| !v.is_empty()) {
        sessions::archive_session(&state, &record, &session).await;
    }
    Ok(reply)
}
async fn feed(
    State(s): State<Server>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    api::db(s, move |db| {
        group(db, &id)?;
        let limit = q
            .get("limit")
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<i64>().unwrap_or(0).clamp(1, 500))
            .unwrap_or(-1);
        let since = q
            .get("sinceTurn")
            .map(|s| s.parse::<f64>().unwrap_or(f64::NAN));
        let mut messages = rows(
            db,
            &format!(
                "{MESSAGE} WHERE group_id=?1 AND (?2 OR turn_index>?3) ORDER BY seq DESC LIMIT ?4"
            ),
            params![id, since.is_none(), since, limit],
        )?;
        messages.reverse();
        Ok(api::ok(json!({"messages":messages})))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn historic_group_uses_its_stored_directory() {
        let directory = tempfile::tempdir().unwrap();
        let stored = json!({"projectName":"retired-project", "projectPath":directory.path()});
        assert_eq!(launch_directory(&stored).ok().as_deref(), Some(directory.path()));
        directory.close().unwrap();
        let error = launch_directory(&stored).unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert_eq!(error.1, "Group working directory is no longer a directory");
    }

    /// D-a's member chats (TS `ensureSessions` and the archive): reused while alive, archived and replaced after a restart,
    /// a new member gets one, the leader's is written; removing a member and deleting the group archive theirs.
    #[tokio::test]
    async fn member_chats_are_reused_while_alive_and_archived_after_a_restart_a_removal_and_a_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("demo");
        std::fs::create_dir_all(&proj).unwrap();
        let s = crate::test_server(tmp.path().join("home"));
        let p = proj.to_string_lossy().into_owned();
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&p]).unwrap();
        let root = tmp.path().join("claude-projects");
        std::fs::create_dir_all(root.join("-demo")).unwrap();
        sessions::set_test_root(&s.home, &root);
        let transcript = |id: &str| std::fs::write(root.join("-demo").join(format!("{id}.jsonl")), "{}\n").unwrap();
        let archived = |id: &str| s.home.join("teams/Team A/transcripts").join(format!("{id}.jsonl")).is_file();
        let row = |id: &str| -> Option<(Option<String>, String)> {
            use rusqlite::OptionalExtension;
            db.query_row("SELECT project,title FROM chat_sessions WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional().unwrap()
        };
        let body = json!({"projectName":"demo","projectPath":p,"name":"Team A","members":[{"name":"Lead","role":"leader"},{"name":"Dev","role":"member"}]});
        let gid = create(State(s.clone()), Bytes::from(body.to_string())).await.unwrap().0["data"]["id"].as_str().unwrap().to_owned();
        let ensure = || async {
            let record = api::db(s.clone(), { let g = gid.clone(); move |db| with_members(db, &g) }).await.unwrap();
            let roster = record["members"].as_array().unwrap().clone();
            let out = sessions::ensure_sessions(&s, &record, &roster).await.unwrap();
            let ids: HashMap<String, String> = out.iter().map(|m| (m["name"].as_str().unwrap().to_owned(), m["sessionId"].as_str().unwrap().to_owned())).collect();
            ids
        };
        let first = ensure().await;
        assert_eq!(row(&first["Lead"]), Some((Some("demo".into()), "[group:Team A] Lead".into())));
        assert_eq!(row(&first["Dev"]), Some((Some("demo".into()), "[group:Team A] Dev".into())));
        let leader: Option<String> = db.query_row("SELECT leader_session_id FROM chat_groups WHERE id=?1", [&gid], |r| r.get(0)).unwrap();
        assert_eq!(leader.as_deref(), Some(first["Lead"].as_str()));
        // Alive in this process: reused.
        assert_eq!(ensure().await, first);
        // After a restart (nothing alive): archived, removed and replaced. A chat with no transcript is only replaced.
        s.group_runs.forget_alive(&first["Lead"]);
        s.group_runs.forget_alive(&first["Dev"]);
        transcript(&first["Lead"]);
        let second = ensure().await;
        assert_ne!(second["Lead"], first["Lead"]);
        assert_ne!(second["Dev"], first["Dev"]);
        assert!(archived(&first["Lead"]) && row(&first["Lead"]).is_none(), "copied, checked, then removed");
        assert!(!archived(&first["Dev"]) && row(&first["Dev"]).is_some(), "no transcript: nothing archived or removed");
        // A new member gets a chat; the others are kept.
        let added = add(State(s.clone()), Path(gid.clone()), Bytes::from(json!({"name":"QA"}).to_string())).await.unwrap().0;
        let third = ensure().await;
        assert_eq!((third["Lead"].as_str(), third["Dev"].as_str()), (second["Lead"].as_str(), second["Dev"].as_str()));
        assert_eq!(row(&third["QA"]).unwrap().1, "[group:Team A] QA");
        // Removing a member archives its chat.
        transcript(&third["QA"]);
        let _ = remove_member(State(s.clone()), Path((gid.clone(), added["data"]["id"].as_str().unwrap().to_owned()))).await.unwrap();
        assert!(archived(&third["QA"]) && row(&third["QA"]).is_none());
        // Deleting the group archives every member's.
        transcript(&third["Lead"]);
        transcript(&third["Dev"]);
        let _ = remove(State(s.clone()), Path(gid.clone())).await.unwrap();
        for name in ["Lead", "Dev"] {
            assert!(archived(&third[name]) && row(&third[name]).is_none(), "{name}");
        }
    }

    /// C13's router chat: one per burst, deleted at its end with no archive.
    #[tokio::test]
    async fn the_router_chat_is_made_for_a_burst_and_deleted_after_it() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("demo");
        std::fs::create_dir_all(&proj).unwrap();
        let s = crate::test_server(tmp.path().join("home"));
        let p = proj.to_string_lossy().into_owned();
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&p]).unwrap();
        let group = json!({"id":"g1","name":"Team A","projectName":"demo","projectPath":p});
        let router = sessions::make_router(&s, &group).await.unwrap();
        let title: String = db.query_row("SELECT title FROM chat_sessions WHERE id=?1 AND project='demo'", [&router], |r| r.get(0)).unwrap();
        assert_eq!(title, "[group:Team A] router");
        sessions::delete_router(&s, &group, &router).await;
        assert!(!db.prepare("SELECT 1 FROM chat_sessions WHERE id=?1").unwrap().exists([&router]).unwrap());
        assert!(!s.home.join("teams").exists(), "nothing archived");
    }
}
