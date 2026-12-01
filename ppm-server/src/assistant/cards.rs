use super::*;
use axum::extract::Query;
use std::collections::HashMap;

pub(super) fn routes() -> Router<Server> {
    Router::new().route("/api/assistant/cards",get(list)).route("/api/assistant/cards/open",get(open))
        .route("/api/assistant/cards/{id}/dismiss",axum::routing::post(dismiss))
        .route("/api/assistant/cards/{id}/restore",axum::routing::post(restore))
}

type ActionReply=Result<(StatusCode,axum::Json<Value>),Failure>;
async fn dismiss(State(s):State<Server>,Path(id):Path<String>)->ActionReply{transition(s,id,false).await}
async fn restore(State(s):State<Server>,Path(id):Path<String>)->ActionReply{transition(s,id,true).await}
async fn transition(s:Server,id:String,restore:bool)->ActionReply{
    let missing=||Failure(StatusCode::NOT_FOUND,"No such card".into());
    if id.len()!=36 || !id.bytes().all(|b|b.is_ascii_hexdigit()||b==b'-'){return Err(missing());}
    api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let read=||tx.query_row("SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key WHERE c.id=?",[&id],render).optional();
        let before=read()?.ok_or_else(missing)?;
        let conflict=if restore{
            (before["status"]!="dismissed" || before["answer"]["withdrawn"]!=true).then_some("This card was not withdrawn")
        }else{(before["status"]!="open").then_some("already_answered")};
        if let Some(error)=conflict{return Ok((StatusCode::CONFLICT,axum::Json(json!({"ok":false,"error":error,"data":{"card":before}}))));}
        if !restore && !matches!(before["kind"].as_str(),Some("needs_decision"|"urgent"|"done"|"failed"|"budget")){
            return Err(api::bad("This card cannot be dismissed"));
        }
        let now=jiff::Timestamp::now().as_millisecond();
        let answer=(!restore).then(||json!({"by":"user","channel":"ppm","at":now}).to_string());
        tx.execute("UPDATE assistant_cards SET status=?,answer_json=?,updated_at=? WHERE id=?",
            params![if restore{"open"}else{"dismissed"},answer,now,id])?;
        let card=read()?.ok_or_else(missing)?;
        let counts=waiting_counts(&tx)?;
        let waiting=matches!(card["kind"].as_str(),Some("needs_decision"|"urgent"|"approval"|"question"|"rules_change"|"budget"));
        let managers=if waiting{Some(managers::summaries(&tx,&s)?)}else{None};
        tx.commit()?;
        let _=s.events.send(json!({"type":"assistant:card","card":card}).to_string());
        let _=s.events.send(json!({"type":"assistant:waiting_changed","total":counts["total"],"byProject":counts["byProject"]}).to_string());
        if let Some(list)=managers{let _=s.events.send(json!({"type":"assistant:managers_changed","managers":list}).to_string());}
        Ok((StatusCode::OK,api::ok(json!({"card":card}))))
    }).await
}

fn render(row:&rusqlite::Row<'_>)->rusqlite::Result<Value>{
    let string=|name:&str|row.get::<_,String>(name);
    let optional=|name:&str|row.get::<_,Option<String>>(name);
    let mut payload:Value=optional("payload_json")?.and_then(|s|serde_json::from_str(&s).ok()).unwrap_or(json!({}));
    let stored=payload.as_object_mut().and_then(|o|o.remove("projectName"));
    let project=optional("project_name")?.map(Value::String).or(stored).unwrap_or(Value::Null);
    let name=project.as_str().unwrap_or("project");
    let kind=string("kind")?;
    let provenance=if payload["detected"]==true || !matches!(kind.as_str(),"needs_decision"|"urgent"|"done"|"failed"|"digest"){None}
        else if payload["byAssistant"]==true{Some("Written by the PPM Assistant".to_owned())}
        else if kind=="digest" && project.is_null(){Some("Put together by PPM; each item was written by that project's manager AI".to_owned())}
        else if payload["subagent"]==true{Some(format!("From a subagent of the {name} manager"))}
        else if kind=="urgent"{Some(format!("Marked urgent by the {name} manager AI"))}
        else{Some(format!("Written by the {name} manager AI"))};
    let mut answer:Value=optional("answer_json")?.and_then(|s|serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    let follow=answer.as_object_mut().and_then(|o|o.remove("followUp"));
    if !answer["by"].is_string(){answer=Value::Null;}
    let title=string("title")?;
    let body=string("body")?;
    let mut result=json!({"id":string("id")?,"kind":kind,"projectName":project,"projectKey":optional("project_key")?,
        "sessionId":optional("session_id")?,"title":title,"body":body,"payload":payload,"status":string("status")?,
        "answer":answer,"outbound":string("outbound")?,"provenance":provenance,"createdAt":row.get::<_,i64>("created_at")?,
        "updatedAt":row.get::<_,i64>("updated_at")?});
    if let Some(f)=follow.filter(|v|v["text"].is_string() && v["truncated"].is_boolean() && v["at"].is_number()){result["followUp"]=f;}
    if matches!(kind.as_str(),"needs_decision"|"urgent") && payload.as_object().is_some_and(|p|p.is_empty())
        && title.len()+body.len()+name.len()<1000 && [title,body].iter().all(|s|telegram::redact::redact_for_telegram(s)==*s){
        result["okOffered"]=json!(true);
    }
    Ok(result)
}

type Filters=HashMap<String,String>;
async fn list(State(s):State<Server>, Query(q):Query<Filters>)->Reply{query(s,q,false).await}
async fn open(State(s):State<Server>, Query(q):Query<Filters>)->Reply{query(s,q,true).await}

async fn query(s:Server,q:Filters,open:bool)->Reply{
    let number=|v:&str| if v.trim().is_empty(){Some(0.)}else{v.trim().parse::<f64>().ok()};
    let mut before=None;
    let mut limit=30;
    if !open {
        if let Some(v)=q.get("before"){before=Some(number(v).filter(|n|n.is_finite() && *n>0.).ok_or_else(||api::bad("before must be a time in ms"))?);}
        if let Some(v)=q.get("limit"){limit=number(v).filter(|n|n.fract()==0. && (1.0..=100.).contains(n)).ok_or_else(||api::bad("limit must be 1–100"))? as usize;}
    }
    let project=q.get("project").cloned();
    if project.as_ref().is_some_and(|s|s.is_empty()||s.encode_utf16().count()>200){return Err(api::bad("project is a project's name"));}
    api::db(s,move|db|{
        let select="SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key";
        let mut cards=if open{
            let mut stmt=db.prepare(&format!("{select} WHERE c.status='open' AND c.kind IN ('needs_decision','urgent','approval','question','rules_change','budget') ORDER BY c.created_at,c.kind,c.rowid"))?;
            let mut cards=stmt.query_map([],render)?.collect::<rusqlite::Result<Vec<_>>>()?;
            if let Some(project)=project{cards.retain(|c|c["projectName"]==project);}
            return Ok(api::ok(json!({"cards":cards})));
        }else{
            let mut stmt=db.prepare(&format!("{select} WHERE (?1 IS NULL OR c.created_at<?1) AND (?2 IS NULL OR p.name=?2) ORDER BY c.created_at DESC,c.rowid DESC LIMIT ?3"))?;
            let cards=stmt.query_map(params![before,project,limit as i64+1],render)?.collect::<rusqlite::Result<Vec<_>>>()?;
            cards
        };
        let more=cards.len()>limit;
        cards.truncate(limit);
        Ok(api::ok(json!({"nextBefore":if more{cards.last().map(|c|&c["createdAt"])}else{None},"cards":cards})))
    }).await
}
