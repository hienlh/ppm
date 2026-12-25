use super::*;
use axum::extract::Query;
use axum::Json;
use std::collections::HashMap;

#[path = "managers_spec_grant.rs"]
pub(crate) mod spec_grant;

pub(super) fn routes() -> Router<Server> {
    Router::new().route("/api/assistant/managers/{project}/check", get(check))
        .route("/api/assistant/managers", get(list))
        .route("/api/assistant/managers/{project}", patch(update).put(assign).delete(remove))
        .route("/api/assistant/managers/{project}/create", axum::routing::post(create))
        .route("/api/assistant/managers/{project}/rules",get(read_rules).put(save_rules))
        .route("/api/assistant/managers/{project}/rules/decision",axum::routing::post(decide_rules))
        .route("/api/assistant/managers/{project}/glossary/decision",axum::routing::post(decide_glossary))
        .route("/api/assistant/managers/{project}/child-rules/decision",axum::routing::post(decide_child_rules))
        .route("/api/assistant/managers/{project}/spec-actions",get(actions))
        .route("/api/assistant/managers/{project}/spec-approvals",axum::routing::post(spec_grant::turn_on))
}
async fn save_rules(State(s):State<Server>,Path(project):Path<String>,headers:axum::http::HeaderMap,raw:Bytes)->Reply{
    let v:Value=serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let text=v["text"].as_str().ok_or_else(||api::bad("text is required"))?;
    if text.len()>16384{return Err(api::bad("Rules must be at most 16 KB"));}
    crate::org::apply_manager(s,project,v,false,headers).await
}
async fn decide_rules(State(s):State<Server>,Path(project):Path<String>,headers:axum::http::HeaderMap,raw:Bytes)->Reply{
    let v:Value=serde_json::from_slice(&raw).unwrap_or(Value::Null);
    if !matches!(v["action"].as_str(),Some("approve"|"revert")){return Err(api::bad("action must be approve or revert"));}
    if !v["hash"].as_str().is_some_and(is_rules_change_hash){return Err(api::bad("hash is required"));}
    crate::org::apply_manager(s,project,v,true,headers).await
}
/// A SHA-256 in lowercase hex, as the TypeScript route required.
fn is_sha256_hex(h:&str)->bool{
    h.len()==64 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
/// The name of a held change to a manager's rules. A file edited on disk is named by its SHA-256 (`guard.rs`); a change an
/// AI proposed through the rules tools is named `b:` + the SHA-256 of its layer, base and text (`propose::proposal_hash`),
/// which the TypeScript build never made. Refusing that form here left every proposed change with no working Approve.
pub(crate) fn is_rules_change_hash(h:&str)->bool{
    is_sha256_hex(h.strip_prefix("b:").unwrap_or(h))
}
/// Approve or Revert on a held edit of the project's card glossary (`card_glossary::decide`).
async fn decide_glossary(State(s):State<Server>,Path(project):Path<String>,raw:Bytes)->Reply{
    decide_held(s,project,raw,&super::card_glossary::GLOSSARY).await
}
/// Approve or Revert on a held edit of the project's rules for child chats (`.ppm/child.md`).
async fn decide_child_rules(State(s):State<Server>,Path(project):Path<String>,raw:Bytes)->Reply{
    decide_held(s,project,raw,&super::child_rules::CHILD_RULES).await
}
async fn decide_held(s:Server,project:String,raw:Bytes,held:&'static super::held_file::HeldFile)->Reply{
    let v:Value=serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let Some(action)=v["action"].as_str().filter(|a| matches!(*a,"approve"|"revert")) else {return Err(api::bad("action must be approve or revert"));};
    // A held project file is always named by its plain SHA-256 (`held_file::compare`).
    let Some(hash)=v["hash"].as_str().filter(|h| is_sha256_hex(h)) else {return Err(api::bad("hash is required"));};
    let key=api::db(s.clone(),move|db|current_or_retired_project(db,&project)).await?;
    held.decide(&s,&key,action,hash).await.map_err(|e| Failure(StatusCode::CONFLICT,e))?;
    Ok(api::ok(json!({})))
}
async fn read_rules(State(s):State<Server>,Path(project):Path<String>)->Reply{
    api::db(s,move|db|{
        let key=current_or_retired_project(db,&project)?;
        Ok(api::ok(json!({"rules":crate::org::manager_rules_view(db,&key)?})))
    }).await
}
async fn list(State(s): State<Server>) -> Reply {
    api::db(s.clone(), move |db| Ok(api::ok(json!({"managers":summaries(db,&s)?})))).await
}

pub(crate) fn summaries(db: &Connection, server: &Server) -> Result<Vec<Value>, Failure> {
    let config = crate::chat::prepare::config(db)?;
    let mut stmt = db.prepare(
        &crate::chat::remembered_approvals::key_join("SELECT p.name,m.project_path,m.session_id,m.provider_id,
                coalesce(nullif(t.title,''),CASE WHEN started.id IS NOT NULL THEN nullif(c.title,'') END),pm.mode,m.digest,
                m.telegram_detail,m.approves,m.rules_pending_hash IS NOT NULL,m.assigned_at
           FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key
           LEFT JOIN session_titles t ON t.session_id=m.session_id
           LEFT JOIN chat_sessions c ON c.id=m.session_id
           LEFT JOIN claude_started_sessions started ON started.id=m.session_id
           LEFT JOIN chat_permission_modes pm ON pm.id=m.session_id ORDER BY m.assigned_at")
    )?;
    let mut counts = db.prepare(&crate::chat::remembered_approvals::key_join("SELECT count(*) FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key
        WHERE c.status='open' AND c.kind IN ('needs_decision','urgent','approval','question','rules_change','budget') AND c.snoozed_until IS NULL
          AND coalesce(p.name,json_extract(CASE WHEN json_valid(c.payload_json) THEN c.payload_json END,'$.projectName'))=?"))?;
    let mut rows = stmt.query([])?;
    let mut managers = Vec::new();
    while let Some(r) = rows.next()? {
        let path: String = r.get(1)?;
        let name = r.get::<_,Option<String>>(0)?.unwrap_or_else(||path.rsplit(['/', '\\']).find(|p|!p.is_empty()).unwrap_or("").to_owned());
        let id: String = r.get(2)?;
        let provider: String = r.get(3)?;
        let mode = r.get::<_,Option<String>>(5)?.unwrap_or_else(||config["providers"][&provider]["permission_mode"].as_str().unwrap_or("bypassPermissions").to_owned());
        let approves = r.get::<_,bool>(8)?;
        let since = if approves { spec_grant::granted_since(db, &path)? } else { None };
        let mut manager = json!({"projectName":name,"projectPath":path,"sessionId":id,"providerId":provider,
            "title":r.get::<_,Option<String>>(4)?,"phase":server.chats.phase(&name,&id)["phase"],
            "permissionMode":mode,"digest":r.get::<_,bool>(6)?,"telegramDetail":r.get::<_,String>(7)?,
            "approves":approves,"rulesPending":r.get::<_,bool>(9)?,
            "toolsPending":server.chats.stream_predates(&name,&id,r.get(10)?),
            "waiting":counts.query_row([&name],|r|r.get::<_,i64>(0))?});
        if let Some((at, by)) = since {
            manager["approvedAt"] = json!(at);
            if let Some(by) = by { manager["approvedBy"] = json!(by); }
        }
        managers.push(manager);
    }
    Ok(managers)
}
fn missing(msg: String) -> Failure {
    Failure(StatusCode::NOT_FOUND, msg)
}
fn project_path(db: &Connection, name: &str) -> Result<String, Failure> {
    db.query_row("SELECT path FROM projects WHERE name=?", [name], |r| {
        r.get(0)
    })
    .optional()?
    .ok_or_else(|| missing(format!("No project named \"{name}\"")))
}
/// The one provider a manager chat may run on (TS `MANAGER_PROVIDER_ID`): any other, Antigravity and Cursor included, is refused.
pub(crate) const MANAGER_PROVIDER_ID: &str = "claude";

/// `(owner project, provider, is a design chat)` of the chat PPM holds a row for, found by its own id or its Codex thread id.
pub(crate) fn manager_chat_facts(db: &Connection, id: &str) -> Result<Option<(String, &'static str, bool)>, Failure> {
    let found: Option<(String, String, bool)> = db
        .query_row(
            "SELECT s.id,s.project,EXISTS(SELECT 1 FROM session_designs WHERE session_id=s.id) FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id WHERE (s.id=?1 OR c.thread_id=?1) AND s.id NOT IN (SELECT id FROM internal_chats)",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(found.map(|(row, owner, design)| (owner, crate::basic::sessions::row_provider(db, &row), design)))
}

pub(crate) fn check_assign_in_db(
    db: &Connection,
    project: &str,
    project_path: &str,
    id: &str,
) -> Result<(), Failure> {
    let is_asst: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM assistant_sessions a LEFT JOIN codex_sessions c ON c.id=a.id WHERE a.id=?1 OR c.thread_id=?1)",
            [id],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if is_asst {
        return Err(api::bad("A PPM Assistant session cannot be a manager chat"));
    }
    let info = manager_chat_facts(db, id)?;
    match info {
        Some((owner, _, _)) if owner == "__assistant__" => {
            Err(api::bad("A PPM Assistant session cannot be a manager chat"))
        }
        Some((_, _, true)) => Err(api::bad("A design chat cannot be a manager chat")),
        Some((_, provider, _)) if provider != MANAGER_PROVIDER_ID => Err(api::bad("Manager chats run on Claude for now")),
        Some((owner, _, _)) if owner != project => Err(api::bad(format!(
            "That chat belongs to another project, not {project}"
        ))),
        Some(_) => Ok(()),
        None => {
            if super::project_scope::has_claude_transcript(id, project_path) {
                Ok(())
            } else {
                Err(missing(format!("No Claude chat with that id in {project}")))
            }
        }
    }
}

fn validate_chat(db: &Connection, project: &str, id: &str) -> Result<(), Failure> {
    let info = manager_chat_facts(db, id)?;
    match info {
        Some((owner, _, _)) if owner == "__assistant__" => {
            Err(api::bad("A PPM Assistant session cannot be a manager chat"))
        }
        Some((_, _, true)) => Err(api::bad("A design chat cannot be a manager chat")),
        Some((_, provider, _)) if provider != MANAGER_PROVIDER_ID => Err(api::bad("Manager chats run on Claude for now")),
        Some((owner, _, _)) if owner != project => Err(api::bad(format!(
            "That chat belongs to another project, not {project}"
        ))),
        Some(_) => Ok(()),
        None => Err(missing(format!("No Claude chat with that id in {project}"))),
    }
}
pub(super) fn valid_id(raw: Option<&str>) -> Result<&str, Failure> {
    raw.filter(|id| {
        !id.is_empty()
            && id.len() <= 256
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    })
    .ok_or_else(|| api::bad("sessionId is required"))
}
async fn check(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    let id = valid_id(q.get("sessionId").map(String::as_str))?.to_owned();
    api::db(s,move|db|{
        let key=project_path(db,&project)?;
        validate_chat(db,&project,&id)?;
        let mode:Option<String>=db.query_row("SELECT mode FROM chat_permission_modes WHERE id=?",[&id],|r|r.get(0)).optional()?;
        let previous:Option<(String,Option<String>)>=db.query_row(
            "SELECT m.session_id,coalesce(nullif(t.title,''),CASE WHEN started.id IS NOT NULL THEN nullif(s.title,'') END)
               FROM manager_chats m LEFT JOIN session_titles t ON t.session_id=m.session_id
               LEFT JOIN chat_sessions s ON s.id=m.session_id
               LEFT JOIN claude_started_sessions started ON started.id=m.session_id
              WHERE m.project_key=?",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        let already=previous.as_ref().is_some_and(|(sid,_)|sid==&id);
        let replaces=previous.filter(|(sid,_)|sid!=&id).map(|(sid,title)|json!({"sessionId":sid,"title":title}));
        let config=crate::chat::prepare::config(db)?;
        Ok(api::ok(json!({"permissionMode":mode.as_deref().unwrap_or_else(||config["providers"]["claude"]["permission_mode"].as_str().unwrap_or("bypassPermissions")),"replaces":replaces,"already":already})))
    }).await
}

pub(crate) fn current_or_retired_project(db: &Connection, project: &str) -> Result<String, Failure> {
        Ok(match project_path(db,project) {
            Ok(path)=>path,
            Err(Failure(StatusCode::NOT_FOUND,_))=>{
                // A card made before a manager's project was matched by its key names the project by its folder path
                // (its rules card's Telegram buttons carry that): the manager whose key that is, whatever its case.
                if let Some(key)=db.query_row("SELECT project_key FROM manager_chats WHERE lower(project_key)=lower(?1) ORDER BY rowid LIMIT 1",[project],|r|r.get::<_,String>(0)).optional()?{
                    return Ok(key);
                }
                let mut query=db.prepare(&crate::chat::remembered_approvals::key_join("SELECT m.project_key,m.project_path FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key WHERE p.path IS NULL ORDER BY m.rowid"))?;
                let mut rows=query.query([])?;
                let mut key=None;
                while let Some(row)=rows.next()? {
                    let path:String=row.get(1)?;
                    if std::path::Path::new(&path).file_name().and_then(|v|v.to_str())==Some(project){
                        key=Some(row.get(0)?);
                        break;
                    }
                }
                key.ok_or_else(||missing(format!("No project named \"{project}\"")))?
            }
            Err(e)=>return Err(e),
        })
}

async fn assign(State(s): State<Server>, Path(project): Path<String>, raw: Bytes) -> Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let id = valid_id(body["sessionId"].as_str())?.to_owned();
    set_manager_as(s, project, Some(id), String::new(), "user", false).await
}

pub(crate) async fn assign_by_assistant(s: Server, project: String, session_id: String) -> Result<(), Failure> {
    set_manager_as(s, project, Some(session_id), String::new(), "assistant", false).await.map(|_| ())
}

#[derive(Debug)]
pub(crate) enum AssignExpected {
    Assigned { replaced: Option<String> },
    /// Manager row changed before the write transaction ran (`Option<String>` is the current manager id).
    StaleManager(Option<String>),
    /// Target project or chat ceased to match the card snapshot before the write transaction ran.
    StaleTarget(String),
}

#[derive(Debug)]
pub(crate) enum UnassignExpected {
    Unassigned,
    /// Manager row changed or disappeared before the write transaction ran.
    Stale,
}

/// Atomically compares `(expected_project_key, expected_manager)` and assigns `session_id` inside one
/// `IMMEDIATE` transaction so a concurrent writer cannot be silently overwritten.
pub(crate) async fn assign_by_assistant_expected(
    s: Server,
    project_name: String,
    expected_project_key: String,
    session_id: String,
    expected_manager: Option<String>,
) -> Result<AssignExpected, Failure> {
    assign_by_assistant_expected_with_root(s, project_name, expected_project_key, session_id, expected_manager, None).await
}

#[cfg(test)]
pub(crate) async fn assign_by_assistant_expected_in(
    s: Server,
    project_name: String,
    expected_project_key: String,
    session_id: String,
    expected_manager: Option<String>,
    claude_root: std::path::PathBuf,
) -> Result<AssignExpected, Failure> {
    assign_by_assistant_expected_with_root(s, project_name, expected_project_key, session_id, expected_manager, Some(claude_root)).await
}

async fn assign_by_assistant_expected_with_root(
    s: Server,
    project_name: String,
    expected_project_key: String,
    session_id: String,
    expected_manager: Option<String>,
    claude_root: Option<std::path::PathBuf>,
) -> Result<AssignExpected, Failure> {
    let project_for_tx = project_name.clone();
    let key_for_tx = expected_project_key.clone();
    let sid_for_tx = session_id.clone();
    let ppm_home = s.home.clone();
    let outcome = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current_key: Option<String> = tx
            .query_row("SELECT path FROM projects WHERE name=?", [&project_for_tx], |r| r.get(0))
            .optional()?;
        if current_key.as_deref() != Some(key_for_tx.as_str()) {
            return Ok(Err(AssignExpected::StaleTarget(format!(
                "No registered project is named \"{project_for_tx}\" at the folder the card showed."
            ))));
        }
        let listed = super::project_scope::Listed {
            name: project_for_tx.clone(),
            path: key_for_tx.clone(),
        };
        if let Err(msg) = super::project_scope::resolve_session_target_in(
            &tx,
            &ppm_home,
            &listed,
            &Value::String(sid_for_tx.clone()),
            Some(&Value::String("claude".into())),
            claude_root.as_deref(),
        ) {
            return Ok(Err(AssignExpected::StaleTarget(msg)));
        }
        if let Err(err) = check_assign_in_db(&tx, &project_for_tx, &key_for_tx, &sid_for_tx) {
            return Ok(Err(AssignExpected::StaleTarget(err.1)));
        }
        let previous: Option<String> = tx
            .query_row(
                "SELECT session_id FROM manager_chats WHERE project_key=?",
                [&key_for_tx],
                |r| r.get(0),
            )
            .optional()?;
        if previous != expected_manager {
            return Ok(Err(AssignExpected::StaleManager(previous)));
        }

        tx.execute(
            "INSERT OR IGNORE INTO chat_sessions(id,project,title,created) VALUES(?1,?2,'New Chat',strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![&sid_for_tx, &project_for_tx],
        )?;
        let mut touched = vec![project_for_tx.clone()];
        let other_projects: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                &crate::chat::remembered_approvals::key_join("SELECT m.project_key, coalesce(p.name, '')
                   FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key
                  WHERE m.session_id=?1 AND m.project_key<>?2"),
            )?;
            let rows = stmt
                .query_map(params![&sid_for_tx, &key_for_tx], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for (other_key, other_name) in other_projects {
            retire_row(&tx, &other_key)?;
            let name = if other_name.is_empty() {
                other_key.rsplit(['/', '\\']).find(|p| !p.is_empty()).unwrap_or("").to_owned()
            } else {
                other_name
            };
            if !name.is_empty() && !touched.contains(&name) {
                touched.push(name);
            }
        }
        let now = jiff::Timestamp::now().as_millisecond();
        tx.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
             VALUES(?1,?1,?2,'claude','assistant',?3) ON CONFLICT(project_key) DO UPDATE SET
             project_path=excluded.project_path,session_id=excluded.session_id,provider_id=excluded.provider_id,
             assigned_by=excluded.assigned_by,assigned_at=excluded.assigned_at",
            params![&key_for_tx, &sid_for_tx, now],
        )?;
        let restored = tx.execute(
            "UPDATE manager_chats SET
             (digest,telegram_detail,approves,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at)=
             (SELECT digest,telegram_detail,approves,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at
              FROM manager_project_settings WHERE project_key=?1)
             WHERE project_key=?1 AND EXISTS(SELECT 1 FROM manager_project_settings WHERE project_key=?1)",
            [&key_for_tx],
        )?;
        if restored > 0 {
            tx.execute("DELETE FROM manager_project_settings WHERE project_key=?", [&key_for_tx])?;
        } else {
            tx.execute(
                "UPDATE manager_chats SET (rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at)=
                 (SELECT approved,accepted,proposed,pending_hash,approved_at FROM org_rules WHERE scope_kind='project' AND scope_id=?1)
                 WHERE project_key=?1 AND EXISTS(SELECT 1 FROM org_rules WHERE scope_kind='project' AND scope_id=?1)",
                [&key_for_tx],
            )?;
        }
        if previous.as_deref() != Some(sid_for_tx.as_str()) {
            crate::tasks::manager_assigned(&tx, &key_for_tx, now)?;
        }
        tx.commit()?;
        Ok(Ok((previous.filter(|old| old != &sid_for_tx), touched)))
    })
    .await?;

    match outcome {
        Err(stale) => Ok(stale),
        Ok((replaced, touched)) => {
            crate::org::seed_manager_rules(
                &s,
                crate::org::RulesTarget {
                    project_key: expected_project_key.clone(),
                    project_path: expected_project_key,
                    project_name,
                    session_id,
                },
            )
            .await;
            announce_managers_for(&s, &touched).await;
            Ok(AssignExpected::Assigned { replaced })
        }
    }
}

async fn create(State(s): State<Server>, Path(project): Path<String>, raw: Bytes) -> Result<(StatusCode,Json<Value>),Failure> {
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let title=match body.get("title"){
        None=>"",
        Some(value)=>value.as_str().map(str::trim).filter(|s|s.encode_utf16().count()<=200)
            .ok_or_else(||api::bad("title must be text of at most 200 characters"))?,
    };
    let title=if title.is_empty(){format!("QL {project}")}else{title.to_owned()};
    Ok((StatusCode::CREATED,set_manager_as(s,project,None,title,"user",false).await?))
}

async fn set_manager_as(s: Server, project: String, existing: Option<String>, title: String, assigned_by: &'static str, only_if_none: bool) -> Reply {
    let project_name = project.clone();
    let (key, id, mode, previous, touched) = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let key = project_path(&tx, &project)?;
        let (id,mode)=if let Some(id)=existing {
            if assigned_by == "assistant" {
                check_assign_in_db(&tx, &project, &key, &id)?;
                tx.execute(
                    "INSERT OR IGNORE INTO chat_sessions(id,project,title,created) VALUES(?1,?2,'New Chat',strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                    params![&id, &project],
                )?;
            } else {
                validate_chat(&tx, &project, &id)?;
            }
            (id,None)
        }else{
            let mode:String=tx.query_row("SELECT coalesce((SELECT json_extract(value,'$.manager_default_mode') FROM settings WHERE key='assistant'),'default')",[],|r|r.get(0))?;
            let (id,_)=crate::chat::sessions::insert_session(&tx,&project,&title,false)?;
            tx.execute("INSERT INTO session_titles(session_id,title) VALUES(?,?)",params![id,title])?;
            tx.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?,?)",params![id,mode])?;
            (id,Some(mode))
        };
        let previous: Option<String> = tx.query_row(
            "SELECT session_id FROM manager_chats WHERE project_key=?", [&key], |r| r.get(0)
        ).optional()?;
        if only_if_none {
            if let Some(ref prev) = previous {
                if prev != &id {
                    return Err(api::bad(format!("{project} already has a manager chat (session {prev})")));
                }
            }
        }
        let mut touched = vec![project.clone()];
        let other_projects: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                &crate::chat::remembered_approvals::key_join("SELECT m.project_key, coalesce(p.name, '')
                   FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key
                  WHERE m.session_id=?1 AND m.project_key<>?2"),
            )?;
            let rows = stmt
                .query_map(params![&id, &key], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for (other_key, other_name) in other_projects {
            retire_row(&tx, &other_key)?;
            let name = if other_name.is_empty() {
                other_key.rsplit(['/', '\\']).find(|p| !p.is_empty()).unwrap_or("").to_owned()
            } else {
                other_name
            };
            if !name.is_empty() && !touched.contains(&name) {
                touched.push(name);
            }
        }
        let now = jiff::Timestamp::now().as_millisecond();
        tx.execute("INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
            VALUES(?1,?1,?2,'claude',?3,?4) ON CONFLICT(project_key) DO UPDATE SET
            project_path=excluded.project_path,session_id=excluded.session_id,provider_id=excluded.provider_id,
            assigned_by=excluded.assigned_by,assigned_at=excluded.assigned_at", params![key,id,assigned_by,now])?;
        let restored=tx.execute("UPDATE manager_chats SET
            (digest,telegram_detail,approves,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at)=
            (SELECT digest,telegram_detail,approves,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at
             FROM manager_project_settings WHERE project_key=?1)
            WHERE project_key=?1 AND EXISTS(SELECT 1 FROM manager_project_settings WHERE project_key=?1)", [&key])?;
        if restored>0 {
            tx.execute("DELETE FROM manager_project_settings WHERE project_key=?", [&key])?;
        } else {
            tx.execute("UPDATE manager_chats SET (rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at)=
                (SELECT approved,accepted,proposed,pending_hash,approved_at FROM org_rules WHERE scope_kind='project' AND scope_id=?1)
                WHERE project_key=?1 AND EXISTS(SELECT 1 FROM org_rules WHERE scope_kind='project' AND scope_id=?1)", [&key])?;
        }
        if previous.as_deref()!=Some(&id) {
            crate::tasks::manager_assigned(&tx,&key,now)?;
        }
        tx.commit()?;
        Ok((key, id, mode, previous, touched))
    }).await?;
    crate::org::seed_manager_rules(
        &s,
        crate::org::RulesTarget {
            project_key: key.clone(),
            project_path: key,
            project_name,
            session_id: id.clone(),
        },
    )
    .await;
    announce_managers_for(&s, &touched).await;
    let mut result=json!({"sessionId":id,"replaced":previous.filter(|old|old!=&id)});
    if let Some(mode)=mode{result["providerId"]=json!("claude");result["permissionMode"]=json!(mode);}
    Ok(api::ok(result))
}

fn retire_row(db: &Connection, key: &str) -> rusqlite::Result<bool> {
    db.execute(
        "INSERT OR REPLACE INTO manager_project_settings(project_key,digest,telegram_detail,approves,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at)
         SELECT project_key,digest,telegram_detail,approves,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at FROM manager_chats WHERE project_key=?",
        [key],
    )?;
    Ok(db.execute("DELETE FROM manager_chats WHERE project_key=?", [key])? > 0)
}

/// Moves the project's manager and its kept settings from the key `old` to `new` (`project_key::rekey`). Of two managers the
/// one set last stays; the other chat is not touched, it only stops being the manager. Its right to manage specs is not
/// handed on, and the quieter of two Telegram or digest choices wins: nothing goes out that the user had turned off.
/// The rules are not decided here (`org::rekey_project_rules`).
pub(crate) fn rekey_project(tx: &Connection, old: &str, new: &str, notes: &mut Vec<String>) -> Result<(), Failure> {
    const APPROVES_OFF: &str = "The manager chat's right to manage specs is off now; it can be turned on again in Settings → PPM Assistant → Manager chats.";
    // (digest, titles only on Telegram, may manage specs)
    type Choices = (bool, bool, bool);
    let choices = |table: &str, key: &str| -> rusqlite::Result<Option<Choices>> {
        tx.query_row(&format!("SELECT digest,telegram_detail='title',approves FROM {table} WHERE project_key=?"), [key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()
    };
    let quieter = |table: &str, (digest, title, _): Choices| {
        tx.execute(
            &format!("UPDATE {table} SET digest=min(digest,?2),telegram_detail=CASE WHEN ?3 THEN 'title' ELSE telegram_detail END WHERE project_key=?1"),
            params![new, digest, title],
        )
    };
    let manager = |key: &str| {
        tx.query_row("SELECT session_id,assigned_at FROM manager_chats WHERE project_key=?", [key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).optional()
    };
    let (was, is) = (manager(old)?, manager(new)?);
    let mut lost = false;
    if let (Some((old_id, old_at)), Some((id, at))) = (&was, &is) {
        let (kept, gone, gone_key) = if old_at > at { (old_id, id, new) } else { (id, old_id, old) };
        let left = choices("manager_chats", gone_key)?;
        tx.execute("DELETE FROM manager_chats WHERE project_key=?", [gone_key])?;
        tx.execute("UPDATE manager_chats SET project_key=?2,project_path=?2 WHERE project_key=?1", [old, new])?;
        if let Some(left) = left {
            quieter("manager_chats", left)?;
            lost = left.2;
        }
        notes.push(format!("{new} had two manager chats: {kept}, set last, stays the manager; {gone} is an ordinary chat again"));
    } else {
        tx.execute("UPDATE manager_chats SET project_key=?2,project_path=?2 WHERE project_key=?1", [old, new])?;
    }
    // Settings kept under one key while the manager is under the other: it never took them over.
    let missed = match (&was, &is) {
        (None, Some(_)) => Some(old),
        (Some(_), None) => Some(new),
        _ => None,
    };
    if let Some(key) = missed {
        if let Some(kept) = choices("manager_project_settings", key)? {
            quieter("manager_chats", kept)?;
            lost = kept.2;
            tx.execute("DELETE FROM manager_project_settings WHERE project_key=?", [key])?;
        }
    }
    if lost && choices("manager_chats", new)?.is_some_and(|c| !c.2) {
        notes.push(format!("{new}: {APPROVES_OFF}"));
    }
    match (choices("manager_project_settings", old)?, choices("manager_project_settings", new)?) {
        (Some(kept), Some(_)) => {
            quieter("manager_project_settings", kept)?;
            tx.execute("DELETE FROM manager_project_settings WHERE project_key=?", [old])?;
        }
        _ => {
            tx.execute("UPDATE manager_project_settings SET project_key=?2 WHERE project_key=?1", [old, new])?;
        }
    }
    Ok(())
}

pub(crate) fn forget_session_in_db(db: &Connection, ids: &[String]) -> Result<Vec<String>, Failure> {
    let mut touched = Vec::new();
    for id in ids {
        let mut stmt = db.prepare(
            &crate::chat::remembered_approvals::key_join("SELECT m.project_key, m.project_path, p.name
               FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key
              WHERE m.session_id=?"),
        )?;
        let rows: Vec<(String, String, Option<String>)> = stmt
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        for (key, path, name) in rows {
            if retire_row(db, &key)? {
                let project = name.unwrap_or_else(|| {
                    path.rsplit(['/', '\\']).find(|p| !p.is_empty()).unwrap_or("").to_owned()
                });
                if !project.is_empty() && !touched.contains(&project) {
                    touched.push(project);
                }
            }
        }
    }
    Ok(touched)
}

pub(crate) async fn announce_managers_for(s: &Server, projects: &[String]) {
    if let Ok(managers) = api::db(s.clone(), {
        let s = s.clone();
        move |db| summaries(db, &s)
    })
    .await
    {
        let _ = s.events.send(json!({"type":"assistant:managers_changed","managers":managers}).to_string());
        for project in projects {
            if !project.is_empty() {
                let _ = s.events.send(json!({"type":"sessions:list_changed","projectName":project}).to_string());
            }
        }
    }
}

pub(crate) async fn announce_if_manager(s: &Server, session_id: &str) {
    let sid = session_id.to_owned();
    let project = api::db(s.clone(), move |db| {
        let row: Option<(String, Option<String>)> = db
            .query_row(
                &crate::chat::remembered_approvals::key_join("SELECT m.project_path, p.name FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key WHERE m.session_id=?"),
                [&sid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(path, name)| {
            name.unwrap_or_else(|| path.rsplit(['/', '\\']).find(|p| !p.is_empty()).unwrap_or("").to_owned())
        }))
    })
    .await;
    if let Ok(Some(name)) = project {
        announce_managers_for(s, &[name]).await;
    }
}

fn announce(s: &Server, project: &str, managers: Vec<Value>) {
    for event in [json!({"type":"assistant:managers_changed","managers":managers}),json!({"type":"sessions:list_changed","projectName":project})] {
        let _ = s.events.send(event.to_string());
    }
}

/// Atomically compares `(projects.path for project, expected_project_key, expected_manager)` and
/// removes the manager row inside one `IMMEDIATE` transaction so a project path move or a newly
/// assigned manager committed concurrently can never cause a stale delete or settings copy.
pub(crate) async fn unassign_by_assistant_expected(
    s: Server,
    project: String,
    expected_project_key: String,
    expected_manager: String,
) -> Result<UnassignExpected, Failure> {
    let s_for_tx = s.clone();
    let project_for_tx = project.clone();
    let managers_after = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current_key: Option<String> = tx
            .query_row(
                "SELECT path FROM projects WHERE name=?",
                [&project_for_tx],
                |r| r.get(0),
            )
            .optional()?;
        if current_key.as_deref() != Some(expected_project_key.as_str()) {
            return Ok(None);
        }
        let current: Option<String> = tx
            .query_row(
                "SELECT session_id FROM manager_chats WHERE project_key=?",
                [&expected_project_key],
                |r| r.get(0),
            )
            .optional()?;
        if current.as_deref() != Some(expected_manager.as_str()) {
            return Ok(None);
        }
        tx.execute(
            "INSERT OR REPLACE INTO manager_project_settings(project_key,digest,telegram_detail,approves,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at)
             SELECT project_key,digest,telegram_detail,approves,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at
               FROM manager_chats WHERE project_key=?1 AND session_id=?2",
            params![&expected_project_key, &expected_manager],
        )?;
        let removed = tx.execute(
            "DELETE FROM manager_chats WHERE project_key=?1 AND session_id=?2",
            params![&expected_project_key, &expected_manager],
        )?;
        if removed == 0 {
            return Ok(None);
        }
        let managers = summaries(&tx, &s_for_tx)?;
        tx.commit()?;
        Ok(Some(managers))
    })
    .await?;

    match managers_after {
        Some(managers) => {
            announce(&s, &project, managers);
            Ok(UnassignExpected::Unassigned)
        }
        None => Ok(UnassignExpected::Stale),
    }
}

pub(crate) async fn unassign_by_assistant(s: Server, project: String) -> Result<bool, Failure> {
    api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let key = current_or_retired_project(&tx, &project)?;
        tx.execute("INSERT OR REPLACE INTO manager_project_settings(project_key,digest,telegram_detail,approves,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at)
            SELECT project_key,digest,telegram_detail,approves,rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at FROM manager_chats WHERE project_key=?", [&key])?;
        let removed = tx.execute("DELETE FROM manager_chats WHERE project_key=?", [key])? > 0;
        let managers = if removed { Some(summaries(&tx, &s)?) } else { None };
        tx.commit()?;
        if let Some(managers) = managers {
            announce(&s, &project, managers);
        }
        Ok(removed)
    })
    .await
}

async fn remove(State(s): State<Server>, Path(project): Path<String>) -> Reply {
    let removed = unassign_by_assistant(s, project).await?;
    Ok(api::ok(json!({"removed": removed})))
}

async fn update(State(s):State<Server>,Path(project):Path<String>,raw:Bytes)->Reply {
    let v=serde_json::from_slice::<Value>(&raw).ok().filter(Value::is_object).ok_or_else(||api::bad("Body must be a JSON object"))?;
    let revoke=v.get("approves").is_some();
    if revoke && v["approves"]!=false{return Err(api::bad("approves can only be turned off here; turn it on with the switch in Settings → PPM Assistant → Manager chats, or on the card the manager chat shows"));}
    let digest=v.get("digest").map(|d|d.as_bool().ok_or_else(||api::bad("digest must be true or false"))).transpose()?;
    let telegram=v.get("telegramDetail").map(|d|d.as_str().filter(|s|matches!(*s,"title"|"full")).map(str::to_owned).ok_or_else(||api::bad("telegramDetail must be one of full, title"))).transpose()?;
    api::db(s.clone(),move |db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let no_manager=||missing("That project has no manager chat".to_owned());
        let key=current_or_retired_project(&tx,&project).map_err(|e|if revoke && e.0==StatusCode::NOT_FOUND{no_manager()}else{e})?;
        let (id,approved)=tx.query_row("SELECT session_id,approves FROM manager_chats WHERE project_key=?",[&key],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?))).optional()?.ok_or_else(no_manager)?;
        let revoked=revoke && approved;
        if revoked{
            tx.execute("INSERT INTO manager_approvals(project_key,manager_session_id,spec_slug,action,summary,reason,at) VALUES(?,?,'','revoke',?,'Revoked by the user in Settings',?)",
                params![key,id,format!("Took back the manager chat's right to manage specs in {project}"),jiff::Timestamp::now().as_millisecond()])?;
        }
        let changed=revoked || digest.is_some() || telegram.is_some();
        let managers=if changed{
            tx.execute("UPDATE manager_chats SET approves=CASE WHEN ?1 THEN 0 ELSE approves END,digest=coalesce(?2,digest),telegram_detail=coalesce(?3,telegram_detail) WHERE project_key=?4",params![revoked,digest,telegram,key])?;
            Some(summaries(&tx,&s)?)
        }else{None};
        tx.commit()?;
        if let Some(managers)=managers{announce(&s,&project,managers);}
        if revoked{let _=s.events.send(json!({"type":"assistant:manager_spec_actions_changed","projectName":project}).to_string());}
        Ok(api::ok(json!({"updated":true})))
    }).await
}

async fn actions(State(s): State<Server>, Path(project): Path<String>) -> Reply {
    api::db(s,move |db| {
        let key=current_or_retired_project(db,&project)?;
        let approves=db.query_row("SELECT approves FROM manager_chats WHERE project_key=?", [&key], |r|r.get::<_,bool>(0)).optional()?.unwrap_or(false);
        let mut stmt=db.prepare("SELECT id,manager_session_id,spec_slug,action,phase,task_id,detail,summary,reason,at,undone_at FROM manager_approvals WHERE project_key=? ORDER BY at DESC,id DESC LIMIT 100")?;
        let actions=stmt.query_map([&key],|r|{
            let action:String=r.get(3)?;
            let known=matches!(action.as_str(),"approve"|"request_changes"|"leave_to_user"|"run_task"|"reset_task"|"run_all"|"stop"|"check_suite"|"set_checks"|"attach"|"create"|"grant"|"revoke");
            let detail=r.get::<_,Option<String>>(6)?.and_then(|s|serde_json::from_str::<Value>(&s).ok()).filter(Value::is_object);
            Ok(json!({"id":r.get::<_,i64>(0)?,"projectKey":key,"managerSessionId":r.get::<_,String>(1)?,"specSlug":r.get::<_,String>(2)?,"action":if known{action.as_str()}else{"approve"},"phase":r.get::<_,Option<String>>(4)?,"taskId":r.get::<_,Option<String>>(5)?,"detail":detail,"summary":r.get::<_,String>(7)?,"reason":r.get::<_,String>(8)?,"at":r.get::<_,i64>(9)?,"undoneAt":r.get::<_,Option<i64>>(10)?}))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(api::ok(json!({"approves":approves,"actions":actions})))
    }).await
}

#[cfg(test)]
mod rules_key_tests {
    use super::*;

    /// A rules card made before its project was matched by key carries the folder path as its project's name; deciding
    /// it still finds the manager, whatever the case of that path.
    #[test]
    fn a_project_named_by_its_folder_path_finds_its_manager() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r"CREATE TABLE projects(name TEXT, path TEXT);
              CREATE TABLE manager_chats(project_key TEXT, project_path TEXT, session_id TEXT);
              INSERT INTO projects VALUES('ppm','C:\Users\PC\ppm');
              INSERT INTO manager_chats VALUES('C:\Users\PC\ppm','C:\Users\PC\ppm','mgr');",
        )
        .unwrap();
        assert_eq!(current_or_retired_project(&db, "ppm").unwrap(), r"C:\Users\PC\ppm");
        assert_eq!(current_or_retired_project(&db, r"C:\Users\PC\ppm").unwrap(), r"C:\Users\PC\ppm");
        assert_eq!(current_or_retired_project(&db, r"c:\users\pc\ppm").unwrap(), r"C:\Users\PC\ppm", "the key as stored");
        assert!(current_or_retired_project(&db, r"C:\Users\PC\other").is_err());
    }
}

#[cfg(test)]
#[path = "managers_rules_decision_tests.rs"]
pub(crate) mod rules_decision_tests;
