use super::*;
use sha2::{Digest, Sha256};

fn limits(db: &Connection, kind: &str, id: &str, text: &str, base: &str) -> Result<(), Failure> {
    let kb = |n: usize| format!("{:.1} KB", n as f64 / 1024.0);
    if text.len() > 4096 && text.len() > base.len() {
        return Err(api::bad(format!(
            "A layer of rules holds at most 4.0 KB; this one is {}. Shorten it.",
            kb(text.len())
        )));
    }
    let all = subjects::agents(db)?;
    let assistant = crate::assistant::sessions::main_id(db)?;
    for agent in &all {
        for child in [false, true] {
            let scopes = subjects::scopes(agent, &all, assistant.as_deref(), child);
            let Some(index) = scopes.iter().position(|(k, i)| *k == kind && i == id) else {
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
            if new > 16384 && new > old {
                let mut name = layer::chat_label(db, &agent.id)?;
                if child {
                    name = format!("a chat {name} starts");
                }
                return Err(api::bad(format!("{name} would be sent {} of rules, over the 16.0 KB one chat receives. Shorten this layer or another one that applies to it.",kb(new))));
            }
        }
    }
    Ok(())
}

pub(in crate::org) async fn save(State(s): State<Server>, headers:axum::http::HeaderMap, raw: Bytes) -> Reply {
    apply(s, body(&raw)?, false,None,site(&headers)).await
}
pub(in crate::org) async fn decide(State(s): State<Server>, headers:axum::http::HeaderMap, raw: Bytes) -> Reply {
    apply(s, body(&raw)?, true,None,site(&headers)).await
}

fn site(headers:&axum::http::HeaderMap)->Option<String>{
    headers.get("sec-fetch-site").and_then(|v|v.to_str().ok()).map(str::to_owned)
}

pub(crate) async fn apply_manager(s:Server, project:String,input:Value,decision:bool,headers:axum::http::HeaderMap)->Reply{
    apply(s,input,decision,Some(project),site(&headers)).await
}

fn clean(text:&str,limit:usize)->String{
    let text=crate::schedules::neutralize_ppm_tags(text);
    let text=crate::assistant::telegram::card_format::escape_hidden_characters(text.trim());
    let units:Vec<u16>=text.encode_utf16().collect();
    if units.len()<=limit{text}else{format!("{}…",String::from_utf16_lossy(&units[..limit-1]))}
}

async fn apply(s: Server, input: Value, decision: bool, project:Option<String>,site:Option<String>) -> Reply {
    let (response,cards)=api::db(s.clone(),move|db|{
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
        let stored_manager=if managed && !decision{Some(manager_rules_view(&tx,&id)?)}else{None};
        let (change,text)=if decision{
            let action=input["action"].as_str().filter(|s|matches!(*s,"approve"|"revert")).ok_or_else(||api::bad("action must be approve or revert"))?;
            let hash=input["hash"].as_str().filter(|s|!s.is_empty()).ok_or_else(||api::bad("hash is required"))?;
            let held=&before["held"];
            let text=held["proposed"].as_str().filter(|_|held["hash"]==hash).ok_or_else(||if managed{api::bad("That rules change is no longer waiting")}else{conflict("That rules change is no longer waiting")})?;
            if action=="approve" && hash.starts_with("b:"){
                let digest=Sha256::digest(format!("{kind}/{id}\0{base}\0{text}").as_bytes());
                if hash!=format!("b:{digest:x}"){
                    let message="The rules changed after this was proposed, so approving it would undo that change. Keep the rules as they are and have it proposed again.";
                    return Err(if managed{api::bad(message)}else{conflict(message)});
                }
            }
            (if action=="approve"{"approved"}else{"declined"},text)
        }else{("user_edit",input["text"].as_str().ok_or_else(||api::bad("text is required"))?)};
        if managed && change=="approved" && text.len()>16384{return Err(api::bad("That change is larger than 16 KB; shorten it in Settings instead"));}
        if change!="declined" && (project.is_none() || enabled(&tx)?){limits(&tx,kind,&id,text,base)?;}
        let now=jiff::Timestamp::now().as_millisecond();
        if managed {
            managed_file::update(&id,if change=="declined"{base}else{text},change)?;
        }
        if change=="declined" {
            tx.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,approved_at,updated_at) SELECT 'project',project_key,rules_approved,rules_accepted,rules_approved_at,?2 FROM manager_chats WHERE project_key=?1 AND ?3='project' ON CONFLICT DO NOTHING",params![id,now,kind])?;
            tx.execute("UPDATE org_rules SET pending_hash=NULL,proposed=NULL,updated_at=?3 WHERE scope_kind=?1 AND scope_id=?2",params![kind,id,now])?;
        }else{
            tx.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,approved_at,updated_at) VALUES(?1,?2,?3,?3,?4,?4) ON CONFLICT(scope_kind,scope_id) DO UPDATE SET approved=excluded.approved,accepted=excluded.accepted,approved_at=excluded.approved_at,updated_at=excluded.updated_at,pending_hash=NULL,proposed=NULL",params![kind,id,text,now])?;
        }
        if managed {
            tx.execute("UPDATE manager_chats SET (rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at)=(SELECT approved,accepted,proposed,pending_hash,approved_at FROM org_rules WHERE scope_kind='project' AND scope_id=?1) WHERE project_key=?1",[&id])?;
        }
        tx.execute("INSERT INTO org_rules_history(scope_kind,scope_id,text,change,actor,at) VALUES(?,?,?,?,'user',?)",params![kind,id,text,change,now])?;
        tx.execute("DELETE FROM org_rules_history WHERE scope_kind=?1 AND scope_id=?2 AND id NOT IN (SELECT id FROM org_rules_history WHERE scope_kind=?1 AND scope_id=?2 ORDER BY at DESC,id DESC LIMIT 200)",params![kind,id])?;
        let response=if project.is_some(){json!({"rules":manager_rules_view(&tx,&id)?})}else{json!({"layer":layer::view(&tx,kind,&id)?})};
        let mut cards=Vec::new();
        if let Some(hash)=before["held"]["hash"].as_str() {
            let (status,by,note)=match change {
                "approved"=>("answered","user","Change approved"),
                "declined"=>("answered","user","Change reverted"),
                _=>("resolved","ppm","The rules were edited, so there is nothing left to decide"),
            };
            let answer=json!({"by":by,"channel":"ppm","at":now,"note":note});
            let mut q=tx.prepare("SELECT id FROM assistant_cards WHERE status='open' AND kind='rules_change' AND json_extract(payload_json,'$.rulesHash')=?")?;
            let ids=q.query_map([hash],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for id in ids {
                let moved=crate::assistant::card_store::cas_in(&tx,&id,"open",status,Some(&answer),now)?;
                if let Some(card)=moved.card.filter(|_|moved.ok){cards.push((card,moved.waiting_moved,"changed"));}
            }
        }
        let foreign=project.is_none() && site.as_deref()!=Some("same-origin");
        if managed && !decision || foreign {
            let previous=stored_manager.as_ref().map(|rules|rules["accepted"].as_str().unwrap_or_default()).unwrap_or(base);
            let (added,removed)=if decision{(vec![],vec![])}else{diff::changes(previous,text)};
            let lines=|v:Vec<String>|v.iter().take(40).map(|l|clean(l,500)).collect::<Vec<_>>();
            let mut payload=json!({"added":lines(added),"removed":lines(removed)});
            let (key,session,title,body)=if managed && !decision{
                let session:String=tx.query_row("SELECT session_id FROM manager_chats WHERE project_key=?", [&id],|r|r.get(0))?;
                payload["projectName"]=json!(tx.query_row("SELECT name FROM projects WHERE path=?", [&id],|r|r.get::<_,String>(0))?);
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
        Ok((response,cards))
    }).await?;
    for (card,waiting,change) in cards {
        crate::assistant::card_store::announce(&s,&card,waiting,change).await;
    }
    Ok(api::ok(response))
}
