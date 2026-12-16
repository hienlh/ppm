use super::*;
use axum::extract::Query;
use std::collections::HashMap;

pub(crate) fn routes() -> Router<Server> {
    use axum::routing::post;
    Router::new().route("/api/assistant/cards",get(list)).route("/api/assistant/cards/open",get(open))
        .route("/api/assistant/cards/mcp-sign-in",get(mcp_sign_in))
        .route("/api/assistant/cards/{id}/rules-change",get(rules_change))
        .route("/api/assistant/cards/{id}/answer",post(answer))
        .route("/api/assistant/cards/{id}/ok",post(ok_route))
        .route("/api/assistant/cards/{id}/choose",post(choose_route))
        .route("/api/assistant/cards/{id}/reply",post(reply_route))
        .route("/api/assistant/cards/{id}/dismiss",post(dismiss))
        .route("/api/assistant/cards/{id}/restore",post(restore))
}

type ActionReply=Result<(StatusCode,axum::Json<Value>),Failure>;

/// The largest body a reply may send: five images of 5 MB as base64 (~6.7 MB each) and the words, with room to spare.
/// Refused on the declared length before anything is read, so an oversized body is never held in memory whole.
const MAX_REPLY_BODY_BYTES:usize=40*1024*1024;

fn card_id(id:&str)->Result<(),Failure>{
    if id.len()==36 && id.bytes().all(|b|b.is_ascii_hexdigit()||b==b'-'){Ok(())}else{Err(Failure(StatusCode::NOT_FOUND,"No such card".into()))}
}
fn json_body(raw:&[u8])->Result<Value,Failure>{
    serde_json::from_slice(raw).map_err(|_|api::bad("Body must be JSON"))
}

/// A refused change as the screen reads it: the card as it is now rides along so it can show who answered.
fn refused(f:card_actions::Fail,with_question:bool)->(StatusCode,axum::Json<Value>){
    let mut body=json!({"ok":false,"error":f.error});
    let mut data=serde_json::Map::new();
    if let Some(card)=f.card{data.insert("card".into(),card);}
    if with_question{if let Some(q)=f.question{data.insert("question".into(),json!(q));}}
    if !data.is_empty(){body["data"]=Value::Object(data);}
    (StatusCode::from_u16(f.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),axum::Json(body))
}
fn changed(r:Result<card_actions::Changed,card_actions::Fail>)->(StatusCode,axum::Json<Value>){
    match r{
        Ok(c)=>{
            let mut data=json!({"card":c.card});
            if c.stale{data["stale"]=json!(true);}
            (StatusCode::OK,api::ok(data))
        }
        Err(f)=>refused(f,false),
    }
}
fn sent(r:Result<card_actions::Sent,card_actions::Fail>)->(StatusCode,axum::Json<Value>){
    match r{
        Ok(x)=>{
            let mut data=json!({"card":x.card,"to":x.to});
            if let Some(p)=x.project_name.filter(|p|!p.is_empty()){data["projectName"]=json!(p);}
            (StatusCode::OK,api::ok(data))
        }
        Err(f)=>refused(f,true),
    }
}

async fn answer(State(s):State<Server>,Path(id):Path<String>,raw:Bytes)->ActionReply{
    card_id(&id)?;
    let body=json_body(&raw)?;
    let live=card_live::Live::open(s).await;
    Ok(changed(card_actions::answer_card(&id,&body,&live,&live,&live).await))
}
async fn dismiss(State(s):State<Server>,Path(id):Path<String>)->ActionReply{
    card_id(&id)?;
    let live=card_live::Live::open(s).await;
    Ok(changed(card_actions::dismiss_card(&id,&live,&live).await))
}
async fn restore(State(s):State<Server>,Path(id):Path<String>)->ActionReply{
    card_id(&id)?;
    let live=card_live::Live::open(s).await;
    Ok(changed(card_actions::restore_card(&id,&live).await))
}
async fn rules_change(State(s):State<Server>,Path(id):Path<String>)->Reply{
    card_id(&id)?;
    api::db(s,move|db|{
        let Some(card)=card_store::read(db,&id)? else{
            return Err(Failure(StatusCode::NOT_FOUND,"No such rules change".into()));
        };
        if card["kind"]!="rules_change"{
            return Err(Failure(StatusCode::NOT_FOUND,"No such rules change".into()));
        }
        let change=crate::org::review_rules_change(db,&card)?;
        Ok(api::ok(json!({"card":card,"change":change})))
    }).await
}

/// The person's device and how the request reached PPM, for the session trace.
/// Who pressed, as far as the request shows. A `clientId` counts only while that tab has a `/ws/global` socket open
/// (ppm/162 review H1 round 3): any request with PPM's token can name one, so an id with no live tab is dropped.
fn actor_of(s:&Server,headers:&axum::http::HeaderMap,body:&Value)->card_actions::Actor{
    let device=body["deviceId"].as_str().filter(|d|(1..=64).contains(&d.len()) && d.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_'||b==b'-'));
    let site=headers.get("sec-fetch-site").and_then(|v|v.to_str().ok()).filter(|v|(1..=20).contains(&v.len()) && v.bytes().all(|b|b.is_ascii_lowercase()||b==b'-'));
    let mut actor=card_actions::Actor::ppm();
    actor.device_id=device.map(str::to_owned);
    actor.client_id=crate::assistant::open_for_user::client_id_from(body["clientId"].as_str()).filter(|c|s.open_for_user.globals.is_live(c));
    actor.fetch_site=site.map(str::to_owned);
    actor
}

enum Press{Ok,Choose,Reply}
async fn press(s:Server,id:String,req:axum::extract::Request,which:Press)->ActionReply{
    card_id(&id)?;
    let declared=req.headers().get(axum::http::header::CONTENT_LENGTH).and_then(|v|v.to_str().ok()).and_then(|v|v.parse::<f64>().ok());
    let too_large=||Failure(StatusCode::PAYLOAD_TOO_LARGE,"The reply is too large".into());
    if declared.is_some_and(|n|n.is_finite() && n>MAX_REPLY_BODY_BYTES as f64){return Err(too_large());}
    let headers=req.headers().clone();
    let raw=axum::body::to_bytes(req.into_body(),MAX_REPLY_BODY_BYTES+1024*1024).await.map_err(|_|too_large())?;
    let body=json_body(&raw)?;
    let actor=actor_of(&s,&headers,&body);
    if matches!(which,Press::Choose){overnight_tab_check(&s,&id,&actor).await?;}
    let live=card_live::Live::open(s.clone()).await;
    let forward=live.forward();
    let result=match which{
        Press::Ok=>card_actions::ok_card(&id,&body,actor,&live,&live,&forward).await,
        Press::Choose=>card_actions::choose_card_option(&id,&body,actor,&live,&live,&forward).await,
        Press::Reply=>card_actions::reply_to_card(&id,&body,actor,&live,&live,&forward).await,
    };
    // An Overnight raise a person just allowed reaches the project's settings now, not at the next tick.
    if result.as_ref().is_ok_and(|x|x.card["payload"]["raise"].is_object()){crate::overnight::raise::apply_now(&s).await;}
    Ok(sent(result))
}
/// An Overnight card (ppm/162, review H1 round 3) changes what a night may do, so a press on it from PPM must come from
/// a browser tab that is connected to PPM at that moment: the tab's own id, with a `/ws/global` socket open. A request
/// with PPM's token alone (a `curl`, whatever headers it sets) is refused; Telegram does not come through this route.
async fn overnight_tab_check(s:&Server,id:&str,actor:&card_actions::Actor)->Result<(),Failure>{
    let id=id.to_owned();
    let card=api::db(s.clone(),move|db|Ok(card_store::read(db,&id)?)).await?;
    if !card.as_ref().is_some_and(card_actions::overnight_pressable){return Ok(());}
    if actor.client_id.is_some(){Ok(())}else{Err(Failure(StatusCode::FORBIDDEN,"Press this card in an open PPM window, or on Telegram.".into()))}
}

async fn ok_route(State(s):State<Server>,Path(id):Path<String>,req:axum::extract::Request)->ActionReply{press(s,id,req,Press::Ok).await}
async fn choose_route(State(s):State<Server>,Path(id):Path<String>,req:axum::extract::Request)->ActionReply{press(s,id,req,Press::Choose).await}
async fn reply_route(State(s):State<Server>,Path(id):Path<String>,req:axum::extract::Request)->ActionReply{press(s,id,req,Press::Reply).await}

pub(crate) fn render(row:&rusqlite::Row<'_>)->rusqlite::Result<Value>{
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
    let rounds=answer.as_object_mut().and_then(|o|o.remove("followUps"));
    if !answer["by"].is_string(){answer=Value::Null;}
    let title=string("title")?;
    let body=string("body")?;
    let mut result=json!({"id":string("id")?,"kind":kind,"projectName":project,"projectKey":optional("project_key")?,
        "sessionId":optional("session_id")?,"title":title,"body":body,"payload":payload,"status":string("status")?,
        "answer":answer,"outbound":string("outbound")?,"provenance":provenance,"createdAt":row.get::<_,i64>("created_at")?,
        "updatedAt":row.get::<_,i64>("updated_at")?});
    let rounds=super::card_store::parse_follow_ups(rounds.as_ref().unwrap_or(&Value::Null),follow.as_ref().unwrap_or(&Value::Null));
    if let Some(f)=follow.filter(|v|v["text"].is_string() && v["truncated"].is_boolean() && v["at"].is_number()){result["followUp"]=f;}
    if !rounds.is_empty(){result["followUps"]=Value::Array(rounds);}
    if super::card_ok::card_ok_shown(&result){result["okOffered"]=json!(true);}
    Ok(result)
}

type Filters=HashMap<String,String>;
async fn list(State(s):State<Server>, Query(q):Query<Filters>)->Reply{query(s,q,false).await}
async fn open(State(s):State<Server>, Query(q):Query<Filters>)->Reply{query(s,q,true).await}

/// The open MCP sign-in notices (oldest first, ppm/259). They wait on nobody, so `/cards/open` leaves them out; a chat's
/// sign-in bar reads them to show a server a call of that chat was refused for, even one the user hid from the bar.
async fn mcp_sign_in(State(s):State<Server>)->Reply{
    api::db(s,|db|{
        let mut cards=card_store::list_open(db,&[super::mcp_sign_in_card::MCP_SIGN_IN_NOTICE_KIND])?;
        cards.retain(super::mcp_sign_in_card::is_mcp_sign_in_card);
        Ok(api::ok(json!({"cards":cards})))
    }).await
}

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
            for card in &mut cards{super::card_open_chat::attach(db,card);}
            return Ok(api::ok(json!({"cards":cards})));
        }else{
            let mut stmt=db.prepare(&format!("{select} WHERE (?1 IS NULL OR c.created_at<?1) AND (?2 IS NULL OR p.name=?2) ORDER BY c.created_at DESC,c.rowid DESC LIMIT ?3"))?;
            let mut cards=stmt.query_map(params![before,project,limit as i64+1],render)?.collect::<rusqlite::Result<Vec<_>>>()?;
            for card in &mut cards{super::card_open_chat::attach(db,card);}
            cards
        };
        let more=cards.len()>limit;
        cards.truncate(limit);
        Ok(api::ok(json!({"nextBefore":if more{cards.last().map(|c|&c["createdAt"])}else{None},"cards":cards})))
    }).await
}
