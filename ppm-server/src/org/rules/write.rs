use super::*;
use sha2::{Digest, Sha256};

pub(super) const ORG_RULES_LAYER_MAX_BYTES: usize = 4 * 1024;
pub(super) const ORG_RULES_PROJECT_LAYER_MAX_BYTES: usize = 16 * 1024;
pub(super) const ORG_RULES_MERGED_MAX_BYTES: usize = 32 * 1024;

/// The most a layer may hold (`orgRulesLayerMaxBytesFor`): the project layer reaches the manager chat
/// alone, so the manager's `reports` layer, its rules for everyone under it, gets the same 16 KB.
pub(super) fn layer_max_bytes(db: &Connection, kind: &str, id: &str) -> Result<usize, Failure> {
    let manager_reports = kind == "reports"
        && crate::assistant::report_tools::is_reporting_manager(db, id)?;
    Ok(if kind == "project" || manager_reports {
        ORG_RULES_PROJECT_LAYER_MAX_BYTES
    } else {
        ORG_RULES_LAYER_MAX_BYTES
    })
}

pub(in crate::org) fn check_limits(db: &Connection, kind: &str, id: &str, text: &str, base: &str) -> Result<(), Failure> {
    let kb = |n: usize| format!("{:.1} KB", n as f64 / 1024.0);
    let max = layer_max_bytes(db, kind, id)?;
    if text.len() > max && text.len() > base.len() {
        let who = if kind == "project" {
            "The project layer of rules"
        } else {
            "A layer of rules"
        };
        return Err(api::bad(format!(
            "{who} holds at most {}; this one is {}. Shorten it.",
            kb(max),
            kb(text.len())
        )));
    }
    let all = subjects::agents(db)?;
    let assistant = crate::assistant::sessions::main_id(db)?;
    for agent in &all {
        for child in [false, true] {
            let scopes = subjects::scopes(agent, &all, assistant.as_deref(), child);
            let matching = scopes.iter().map(|(k, i)| {
                if *k != kind { Ok(false) } else { identity::same_scope(db, kind, i, id) }
            }).collect::<Result<Vec<_>, Failure>>()?;
            let Some(index) = matching.iter().position(|matches| *matches) else {
                continue;
            };
            let mut layers = scopes
                .iter()
                .map(|(k, i)| layer::view(db, k, i))
                .collect::<Result<Vec<_>, _>>()?;
            let old = merged::compose(&layers).len();
            layers[index]["approved"] = json!(text.trim());
            layers[index]["lines"] = json!(layer::count_lines(text));
            layers[index]["added"] = json!([]);
            let new = merged::compose(&layers).len();
            if new > ORG_RULES_MERGED_MAX_BYTES && new > old {
                let mut name = layer::chat_label(db, &agent.id)?;
                if child {
                    name = format!("a chat {name} starts");
                }
                return Err(api::bad(format!(
                    "{name} would be sent {} of rules, over the {} one chat receives. Shorten this layer or another one that applies to it.",
                    kb(new),
                    kb(ORG_RULES_MERGED_MAX_BYTES)
                )));
            }
        }
    }
    Ok(())
}

pub(in crate::org) async fn save(State(s): State<Server>, headers:axum::http::HeaderMap, raw: Bytes) -> Reply {
    apply(s, body(&raw)?, false,None,site(&headers)).await
}
pub(in crate::org) async fn decide(State(s): State<Server>, headers:axum::http::HeaderMap, raw: Bytes) -> Reply {
    let input = body(&raw)?;
    // A held project file (the card glossary, the rules for child chats) is no org layer: it is decided by that file,
    // as its own route and a Telegram press do. A page loaded before those cards had their own buttons sends its card's
    // scope here, and the user got "Unknown rules layer" for a change that was perfectly decidable.
    if let Some(held) = input["kind"].as_str().and_then(crate::assistant::held_file::by_scope) {
        let action = input["action"].as_str().filter(|a| matches!(*a, "approve" | "revert")).ok_or_else(|| api::bad("action must be approve or revert"))?;
        let hash = input["hash"].as_str().filter(|h| !h.is_empty()).ok_or_else(|| api::bad("hash is required"))?;
        let key = input["id"].as_str().filter(|k| !k.is_empty()).ok_or_else(|| api::bad("A layer id is required"))?;
        held.decide(&s, key, action, hash).await.map_err(|e| Failure(StatusCode::CONFLICT, e))?;
        return Ok(api::ok(json!({"layer": Value::Null})));
    }
    apply(s, input, true,None,site(&headers)).await
}

fn site(headers:&axum::http::HeaderMap)->Option<String>{
    headers.get("sec-fetch-site").and_then(|v|v.to_str().ok()).map(str::to_owned)
}

pub(crate) async fn apply_manager(s:Server, project:String,input:Value,decision:bool,headers:axum::http::HeaderMap)->Reply{
    apply(s,input,decision,Some(project),site(&headers)).await
}

/// Decides a held org-layer rules change from the user's paired Telegram chat (same-origin trust).
pub(crate) async fn decide_layer_from_telegram(
    s: Server,
    kind: &str,
    id: &str,
    action: &str,
    hash: &str,
) -> Result<(), String> {
    apply(
        s,
        json!({"kind": kind, "id": id, "action": action, "hash": hash}),
        true,
        None,
        Some("same-origin".into()),
    )
    .await
    .map(|_| ())
    .map_err(|f| f.1)
}

/// Decides a held project-manager rules change from the user's paired Telegram chat.
pub(crate) async fn decide_manager_from_telegram(
    s: Server,
    project: &str,
    action: &str,
    hash: &str,
) -> Result<(), String> {
    apply(
        s,
        json!({"action": action, "hash": hash}),
        true,
        Some(project.to_owned()),
        Some("same-origin".into()),
    )
    .await
    .map(|_| ())
    .map_err(|f| f.1)
}

fn clean(text:&str,limit:usize)->String{
    guard::clean_card_body(text, limit)
}

/// Writes a layer other than a managed project's as the user's own text (`user_edit`, `approved`),
/// or drops what waited on it (`declined`), with its history row. The caller checked the limits.
pub(crate) fn write_user_layer_tx(tx:&rusqlite::Transaction<'_>,kind:&str,id:&str,text:&str,change:&str,now:i64)->Result<(),Failure>{
    let owned = identity::layer_id(tx, kind, id)?;
    let id = owned.as_str();
    if change=="declined" {
        tx.execute("UPDATE org_rules SET pending_hash=NULL,proposed=NULL,updated_at=?3 WHERE scope_kind=?1 AND scope_id=?2",params![kind,id,now])?;
    }else{
        tx.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,approved_at,updated_at) VALUES(?1,?2,?3,?3,?4,?4) ON CONFLICT(scope_kind,scope_id) DO UPDATE SET approved=excluded.approved,accepted=excluded.accepted,approved_at=excluded.approved_at,updated_at=excluded.updated_at,pending_hash=NULL,proposed=NULL",params![kind,id,text,now])?;
    }
    tx.execute("INSERT INTO org_rules_history(scope_kind,scope_id,text,change,actor,at) VALUES(?,?,?,?,'user',?)",params![kind,id,text,change,now])?;
    tx.execute("DELETE FROM org_rules_history WHERE scope_kind=?1 AND scope_id=?2 AND id NOT IN (SELECT id FROM org_rules_history WHERE scope_kind=?1 AND scope_id=?2 ORDER BY at DESC,id DESC LIMIT 200)",params![kind,id])?;
    Ok(())
}
async fn apply(s: Server, input: Value, decision: bool, project:Option<String>,site:Option<String>) -> Reply {
    let lock_key = if let Some(name) = &project {
        let n = name.clone();
        api::db(s.clone(), move |db| crate::assistant::manager_project_key(db, &n)).await.ok()
    } else if input["kind"].as_str() == Some("project") {
        input["id"].as_str().filter(|v| !v.is_empty()).map(str::to_owned)
    } else {
        None
    };
    let _guard = match &lock_key {
        Some(key) => Some(s.rules_guard.lock(key).await),
        None => None,
    };
    // Asked before the transaction, under the same rules lock: git must not run while the write lock is held.
    let tracked = match lock_key.as_ref().filter(|key| std::path::Path::new(key.as_str()).is_dir()) {
        Some(key) => Some((key.clone(), managed_file::tracked_status(key).await)),
        None => None,
    };
    let result = api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (kind,id,before)=if let Some(name)=&project {
            let key=crate::assistant::manager_project_key(&tx,name)?;
            let stored=manager_rules_view(&tx,&key)?;
            let held=stored["proposed"].as_str().map(|text|json!({"proposed":text,"hash":stored["pendingHash"]}));
            ("project",key,json!({"accepted":stored["accepted"].as_str().or(stored["approved"].as_str()),"held":held}))
        }else{
            require(&tx)?;
            let kind=input["kind"].as_str().unwrap_or("");
            let id=checked_id(&tx,kind,input["id"].as_str().unwrap_or(""))?;
            let before=layer::view(&tx,kind,&id)?;
            (kind,id,before)
        };
        let base=before["accepted"].as_str().unwrap_or_default();
        let managed=kind=="project" && tx.query_row("SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)",[&id],|r|r.get::<_,bool>(0))?;
        let stored_manager=if managed{guard::read_project_rules(&tx,&id)?}else{None};
        let raw_base = if let Some(ref cur) = stored_manager {
            cur.accepted.as_deref().or(cur.approved.as_deref()).unwrap_or_default().to_owned()
        } else {
            tx.query_row(
                "SELECT coalesce(accepted,approved,'') FROM org_rules WHERE scope_kind=? AND scope_id=?",
                params![kind, id],
                |r| r.get::<_, String>(0),
            ).optional()?.unwrap_or_default()
        };
        let (change,text)=if decision{
            let action=input["action"].as_str().filter(|s|matches!(*s,"approve"|"revert")).ok_or_else(||api::bad("action must be approve or revert"))?;
            let hash=input["hash"].as_str().filter(|s|!s.is_empty()).ok_or_else(||api::bad("hash is required"))?;
            let held=&before["held"];
            let text=held["proposed"].as_str().filter(|_|held["hash"]==hash).ok_or_else(||if managed{api::bad("That rules change is no longer waiting")}else{conflict("That rules change is no longer waiting")})?;
            if action=="approve" && hash.starts_with("b:"){
                let digest=Sha256::digest(format!("{kind}/{id}\0{raw_base}\0{text}").as_bytes());
                if hash!=format!("b:{digest:x}"){
                    let message="The rules changed after this was proposed, so approving it would undo that change. Keep the rules as they are and have it proposed again.";
                    return Err(if managed{api::bad(message)}else{conflict(message)});
                }
            }
            (if action=="approve"{"approved"}else{"declined"},text)
        }else{("user_edit",input["text"].as_str().ok_or_else(||api::bad("text is required"))?)};
        if managed && change=="approved" && text.len()>16384{return Err(api::bad("That change is larger than 16 KB; shorten it in Settings instead"));}
        if change!="declined" && (project.is_none() || enabled(&tx)?){check_limits(&tx,kind,&id,text,base)?;}
        let now=jiff::Timestamp::now().as_millisecond();
        if change == "approved" {
            assistant_log::record_approval(&tx, kind, &id, input["hash"].as_str().unwrap_or(""), &raw_base, text, now)?;
        }
        if managed {
            let disk_text = if change == "declined" {
                stored_manager.as_ref().and_then(|r| r.accepted.as_deref())
            } else {
                Some(text)
            };
            if let Some(disk_text) = disk_text {
                let known = tracked.as_ref().filter(|(key, _)| *key == id).map(|(_, status)| *status);
                managed_file::update(&id, disk_text, change, known)?;
            }
        }
        if managed {
            let next = if change == "declined" {
                let mut cur = stored_manager.clone().unwrap_or_default();
                cur.proposed = None;
                cur.pending_hash = None;
                cur
            } else {
                guard::StoredRules {
                    approved: Some(text.to_owned()),
                    accepted: Some(text.to_owned()),
                    proposed: None,
                    pending_hash: None,
                    approved_at: Some(now),
                }
            };
            guard::write_project_rules_tx(&tx, &id, &next, change, "user", text, now)?;
        } else {
            write_user_layer_tx(&tx,kind,&id,text,change,now)?;
        }
        let response=if project.is_some(){json!({"rules":manager_rules_view(&tx,&id)?})}else{json!({"layer":layer::view(&tx,kind,&id)?})};
        let mut cards=Vec::new();
        if let Some(hash)=before["held"]["hash"].as_str() {
            let (status,by,note)=match change {
                "approved"=>("answered","user","Change approved"),
                "declined"=>("answered","user","Change reverted"),
                _=>("resolved","ppm","The rules were edited, so there is nothing left to decide"),
            };
            let answer=json!({"by":by,"channel":"ppm","at":now,"note":note,
                "outcome": if change == "approved" { "approved" } else if change == "declined" { "reverted" } else { "resolved" }});
            let mut q=tx.prepare("SELECT id FROM assistant_cards WHERE status='open' AND kind='rules_change' AND json_extract(payload_json,'$.rulesHash')=?")?;
            let ids=q.query_map([hash],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for id in ids {
                let moved=crate::assistant::card_store::cas_in(&tx,&id,"open",status,Some(&answer),now)?;
                if let Some(card)=moved.card.filter(|_|moved.ok){
                    log_info!("assistant-cards","rules card {id} closed: {note}");
                    cards.push((card,moved.waiting_moved,"changed"));
                }
            }
        }
        let managed_name = if managed { Some(project_name(&tx, &id)?) } else { None };
        let foreign=project.is_none() && site.as_deref()!=Some("same-origin");
        if managed && !decision || foreign {
            let previous=stored_manager.as_ref().and_then(|rules|rules.accepted.as_deref()).unwrap_or(if managed { "" } else { base });
            let (added,removed)=if decision{(vec![],vec![])}else{diff::changes(previous,text)};
            let lines=|v:Vec<String>|guard::clean_lines(&v);
            let mut payload=json!({"added":lines(added),"removed":lines(removed)});
            let (key,session,title,body)=if managed && !decision{
                let session:String=tx.query_row("SELECT session_id FROM manager_chats WHERE project_key=?", [&id],|r|r.get(0))?;
                payload["projectName"]=json!(managed_name.as_deref().unwrap_or(""));
                let body=site.as_deref().filter(|s|!s.is_empty() && *s!="same-origin").map(|s|format!("Sent from a {} page.",clean(s,40))).unwrap_or_default();
                (Some(id.as_str()),Some(session),"The rules were edited in Settings".to_owned(),body)
            }else{
                let action=match change{"approved"=>"approved a change to","declined"=>"kept the rules against a change to",_=>"edited"};
                let label=clean(before["label"].as_str().unwrap_or_default(),80);
                let who=site.as_deref().filter(|s|!s.is_empty()).map(|s|format!("a {} page",clean(s,40))).unwrap_or_else(||"no page at all".into());
                (None,None,format!("Something outside the PPM page {action} the \"{label}\" rules"),format!("The request did not come from the Rules screen ({who}). If you did not do it, a script with PPM's token did."))
            };
            let card_id=uuid::Uuid::new_v4().to_string();
            tx.execute("INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES(?,'rules_note',?,?,?,?,?,'info',?,?)",
                params![card_id,key,session,title,body,payload.to_string(),now,now])?;
            if let Some(card)=crate::assistant::card_store::read(&tx,&card_id)?{cards.push((card,false,"created"));}
        }
        tx.commit()?;
        Ok((response,cards,managed_name))
    }).await;
    let (response,cards,managed_project) = match result {
        Ok(ok) => ok,
        Err(e) => {
            if decision && e.1 == "That rules change is no longer waiting" {
                review::sweep_stale_rules_cards(&s).await;
            }
            return Err(e);
        }
    };
    for (card,waiting,change) in cards {
        crate::assistant::card_store::announce(&s,&card,waiting,change).await;
    }
    crate::assistant::settings_log::announce(&s);
    review::sweep_stale_rules_cards(&s).await;
    if let Some(name) = managed_project {
        crate::assistant::announce_managers_for(&s, &[name]).await;
    }
    Ok(api::ok(response))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_managers_reports_layer_holds_16_kb_like_the_project_layer() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
             VALUES('/p/a','/p/a','mgr-1','claude','user',1)",
            [],
        )
        .unwrap();
        let six_kb = "x".repeat(6000);
        assert!(check_limits(&db, "reports", "mgr-1", &six_kb, "").is_ok());
        assert!(check_limits(&db, "reports", "mgr-1", &"x".repeat(16 * 1024 + 1), "").is_err());
        assert!(check_limits(&db, "reports", "lead-1", &six_kb, "").is_err());
        assert!(check_limits(&db, "self", "mgr-1", &six_kb, "").is_err());
        assert_eq!(layer::view(&db, "reports", "mgr-1").unwrap()["maxBytes"], 16 * 1024);
        assert_eq!(layer::view(&db, "reports", "lead-1").unwrap()["maxBytes"], 4 * 1024);
        assert_eq!(layer::view(&db, "project", "/p/a").unwrap()["maxBytes"], 16 * 1024);
    }

    #[test]
    fn a_codex_managers_reports_layer_holds_16_kb_under_either_id() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute("INSERT INTO projects(path,name,sort_order) VALUES('/p/a','a',0)", []).unwrap();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('old-1','a','Mgr','2026-01-01T00:00:00Z')", [])
            .unwrap();
        // The manager was set before the Codex chat got its thread id: the row keeps the old id.
        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('old-1','th-1')", []).unwrap();
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
             VALUES('/p/a','/p/a','old-1','codex','user',1)",
            [],
        )
        .unwrap();
        assert_eq!(layer_max_bytes(&db, "reports", "th-1").unwrap(), 16 * 1024);
        assert_eq!(layer_max_bytes(&db, "reports", "old-1").unwrap(), 16 * 1024);
        assert!(check_limits(&db, "reports", "th-1", &"x".repeat(6000), "").is_ok());
    }
}
