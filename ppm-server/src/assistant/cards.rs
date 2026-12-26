use super::*;
use axum::extract::Query;
use std::collections::HashMap;

pub(crate) fn routes() -> Router<Server> {
    use axum::routing::post;
    Router::new().merge(super::card_reply_service::routes()).route("/api/assistant/cards",get(list)).route("/api/assistant/cards/open",get(open))
        .route("/api/assistant/cards/mcp-sign-in",get(super::mcp_sign_in_notice::list_route))
        .route("/api/assistant/cards/dismiss-reports",post(dismiss_reports_route))
        .route("/api/assistant/cards/restore-reports",post(restore_reports_route))
        .route("/api/assistant/cards/snooze-choices",get(snooze_choices_route))
        .route("/api/assistant/cards/{id}/snooze",post(snooze_route))
        .route("/api/assistant/cards/{id}/unsnooze",post(unsnooze_route))
        .route("/api/assistant/cards/{id}",get(single_card))
        .route("/api/assistant/cards/{id}/rules-change",get(rules_change))
        .route("/api/assistant/cards/{id}/answer",post(answer))
        .route("/api/assistant/cards/{id}/ok",post(ok_route))
        .route("/api/assistant/cards/{id}/choose",post(choose_route))
        .route("/api/assistant/cards/{id}/reply",post(reply_route))
        .route("/api/assistant/cards/{id}/dismiss",post(dismiss))
        .route("/api/assistant/cards/{id}/restore",post(restore))
        .route("/api/assistant/cards/{id}/resume-pair",post(resume_pair_route))
}

/// "Let them keep talking" on a pause card between two AI chats (`ai_messages::pairs::resume`).
async fn resume_pair_route(State(s):State<Server>,Path(id):Path<String>)->ActionReply{
    card_id(&id)?;
    Ok(match crate::ai_messages::pairs::resume(&s,&id,"ppm").await{
        Ok(card)=>(StatusCode::OK,api::ok(json!({"card":card}))),
        Err(error)=>(StatusCode::CONFLICT,axum::Json(json!({"ok":false,"error":error}))),
    })
}

type ActionReply=Result<(StatusCode,axum::Json<Value>),Failure>;

/// The kinds "Waiting on you" lists and counts while open, for an SQL `IN (...)`: the decisions
/// ([`super::card_store::WAITING_CARD_KINDS`]) and the reports not seen yet ([`super::card_store::REPORT_CARD_KINDS`]).
pub(crate) const WAITING_KINDS_SQL:&str="'needs_decision','urgent','approval','question','rules_change','budget','done','failed'";

/// A done or failed report rather than a decision.
pub(crate) fn is_report_kind(kind:&str)->bool{super::card_store::REPORT_CARD_KINDS.contains(&kind)}

/// How the waiting cards split, in the web chip's words: "3 to decide · 28 reports" (`waitingSplitText`). `None`
/// when no report waits: one count then says it all.
pub(crate) fn waiting_split_text(decisions:usize,reports:usize)->Option<String>{
    if reports==0{return None;}
    let reports_words=format!("{reports} report{}",if reports==1{""}else{"s"});
    Some(if decisions>0{format!("{decisions} to decide · {reports_words}")}else{reports_words})
}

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
    let live=card_live::Live::open(s.clone()).await;
    Ok(shown(&s,changed(card_actions::answer_card(&id,&body,&live,&live,&live).await)).await)
}
async fn single_card(State(s):State<Server>,Path(id):Path<String>)->Reply {
    card_id(&id)?;
    let card=api::db(s,move|db| Ok(card_store::read(db,&id)?)).await?;
    let Some(card)=card else {return Err(Failure(StatusCode::NOT_FOUND,"No such card".into()))};
    Ok(api::ok(json!({"card":card})))
}
async fn dismiss(State(s):State<Server>,Path(id):Path<String>,raw:Bytes)->ActionReply{
    card_id(&id)?;
    let live=card_live::Live::open(s.clone()).await;
    Ok(shown(&s,changed(card_actions::dismiss_card_as(&id,&if raw.is_empty(){json!({})}else{json_body(&raw)?},card_actions::Actor{channel:"ppm".into(),..Default::default()},&live,&live).await)).await)
}
async fn restore(State(s):State<Server>,Path(id):Path<String>)->ActionReply{
    card_id(&id)?;
    let live=card_live::Live::open(s.clone()).await;
    Ok(shown(&s,changed(card_actions::restore_card(&id,&live).await)).await)
}
/// A refused snooze as the screen reads it: the card as it is now and, past a deadline, when it expires.
fn snooze_refused(r:super::card_snooze_service::Refusal)->(StatusCode,axum::Json<Value>){
    let mut body=json!({"ok":false,"error":r.error});
    let mut data=serde_json::Map::new();
    if let Some(card)=r.card{data.insert("card".into(),card);}
    if let Some(at)=r.expires_at{data.insert("expiresAt".into(),json!(at));}
    if !data.is_empty(){body["data"]=Value::Object(data);}
    (StatusCode::from_u16(r.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),axum::Json(body))
}

/// Snooze from Waiting on you: `{choice | until, rev?, confirmPastDeadline?}` (`card_snooze_service`).
async fn snooze_route(State(s):State<Server>,Path(id):Path<String>,raw:Bytes)->ActionReply{
    card_id(&id)?;
    let ask=super::card_snooze_service::Ask::from_body(&json_body(&raw)?,"user","ppm").map_err(api::bad)?;
    Ok(shown(&s,match super::card_snooze_service::snooze_card(&s,&id,ask).await{
        Ok(card)=>(StatusCode::OK,api::ok(json!({"card":card}))),
        Err(r)=>snooze_refused(r),
    }).await)
}

/// Show now / Undo: the card waits again, on top.
async fn unsnooze_route(State(s):State<Server>,Path(id):Path<String>)->ActionReply{
    card_id(&id)?;
    Ok(shown(&s,match super::card_snooze_service::unsnooze_card(&s,&id).await{
        Ok(card)=>(StatusCode::OK,api::ok(json!({"card":card}))),
        Err(r)=>snooze_refused(r),
    }).await)
}

/// The times one card can be snoozed to now, in the user's zone, with its deadline: `?card=<id>`.
async fn snooze_choices_route(State(s):State<Server>,Query(q):Query<Filters>)->Reply{
    let id=q.get("card").cloned().unwrap_or_default();
    card_id(&id)?;
    match super::card_snooze_service::choices_for(&s,&id).await{
        Ok((choices,deadline,zone))=>Ok(api::ok(json!({"choices":choices.iter().map(|c|c.to_json()).collect::<Vec<_>>(),"expiresAt":deadline,"zone":zone}))),
        Err(r)=>Err(Failure(StatusCode::from_u16(r.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),r.error)),
    }
}

/// "Dismiss reports older than N days" from "Waiting on you": `{olderThan, project?, kinds?, dryRun?}`. Only done and
/// failed reports are ever dismissed (`report_cleanup`); a dry run answers the count the pane confirms before acting.
async fn dismiss_reports_route(State(s):State<Server>,raw:Bytes)->Reply{
    let body=json_body(&raw)?;
    let req=super::report_cleanup::parse_request(&body).map_err(api::bad)?;
    let out=api::db(s.clone(),move|db|{
        let now=jiff::Timestamp::now().as_millisecond();
        Ok(super::report_cleanup::dismiss_reports(db,&req,super::report_cleanup::By::User,now).map(|d|(d,req.dry_run))?)
    }).await?;
    let (done,dry_run)=out;
    if !dry_run{announce_cleanup(&s,&done.cards,"changed").await;}
    Ok(api::ok(super::report_cleanup::dismissed_json(&done,dry_run)))
}

/// Brings back reports a bulk dismissal took: `{cards?, batch?}` (the Undo after "Dismiss reports older than…").
async fn restore_reports_route(State(s):State<Server>,raw:Bytes)->Reply{
    let body=json_body(&raw)?;
    let (ids,batch)=super::report_cleanup::parse_restore(&body).map_err(api::bad)?;
    let out=api::db(s.clone(),move|db|{
        Ok(super::report_cleanup::restore_reports(db,&ids,batch.as_deref(),jiff::Timestamp::now().as_millisecond())?)
    }).await?;
    // "changed", not "restored": a restore of a whole batch must not send every report to Telegram again.
    announce_cleanup(&s,&out.cards,"changed").await;
    let ids:Vec<&Value>=out.cards.iter().map(|c|&c["id"]).collect();
    Ok(api::ok(json!({"count":out.cards.len(),"ids":ids,"skipped":out.skipped})))
}

/// Tells every screen and the card listeners (the Telegram desk) about each card a bulk change moved. The managers'
/// rows count decisions only, so a report never moves them.
pub(crate) async fn announce_cleanup(s:&Server,cards:&[Value],change:&'static str){
    for card in cards{card_store::announce(s,card,false,change).await;}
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
fn actor_of(_s:&Server,headers:&axum::http::HeaderMap,body:&Value)->card_actions::Actor{
    let device=body["deviceId"].as_str().filter(|d|(1..=64).contains(&d.len()) && d.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_'||b==b'-'));
    let site=headers.get("sec-fetch-site").and_then(|v|v.to_str().ok()).filter(|v|(1..=20).contains(&v.len()) && v.bytes().all(|b|b.is_ascii_lowercase()||b==b'-'));
    let mut actor=card_actions::Actor::ppm();
    actor.device_id=device.map(str::to_owned);
    actor.client_id=super::user_devices::client_id_from(body["clientId"].as_str()).filter(|c|super::user_devices::TABS.is_live(c));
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
    Ok(shown(&s,sent(result)).await)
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

/// The card a route answers with (`data.card`, on success or refusal), given its "Open chat" (`card_open_chat`) as the
/// lists and the broadcast do: a reply that lands after the broadcast must not take the button away.
async fn shown(s:&Server,(code,axum::Json(mut body)):(StatusCode,axum::Json<Value>))->(StatusCode,axum::Json<Value>){
    // Read only: indexing a missing `data` mutably would add one to a body that has none.
    let Some(card)=body.get("data").and_then(|d|d.get("card")).filter(|c|c.is_object()).cloned() else{return (code,axum::Json(body))};
    let fallback=card.clone();
    body["data"]["card"]=api::db(s.clone(),move|db|{let mut card=card;super::card_open_chat::attach(db,&mut card);Ok(card)}).await.unwrap_or(fallback);
    (code,axum::Json(body))
}

pub(crate) fn render(row:&rusqlite::Row<'_>)->rusqlite::Result<Value>{
    let string=|name:&str|row.get::<_,String>(name);
    let optional=|name:&str|row.get::<_,Option<String>>(name);
    let mut payload:Value=optional("payload_json")?.and_then(|s|serde_json::from_str(&s).ok()).unwrap_or(json!({}));
    let stored=payload.as_object_mut().and_then(|o|o.remove("projectName"));
    let project=optional("project_name")?.map(Value::String).or(stored).unwrap_or(Value::Null);
    let name=project.as_str().unwrap_or("project");
    let kind=string("kind")?;
    let provenance=if payload["detected"]==true || !matches!(kind.as_str(),"needs_decision"|"urgent"|"done"|"failed"|"digest"){None}
        else if payload["filedByPpm"]==true{Some(super::card_owed_answer::FILED_BY_PPM.to_owned())}
        else if payload["byAssistant"]==true{Some("Written by the PPM Assistant".to_owned())}
        else if kind=="digest" && project.is_null(){Some("Put together by PPM; each item was written by that project's manager AI".to_owned())}
        else if payload["subagent"]==true{Some(format!("From a subagent of the {name} manager"))}
        else if kind=="urgent"{Some(format!("Marked urgent by the {name} manager AI"))}
        else{Some(format!("Written by the {name} manager AI"))};
    let mut answer:Value=optional("answer_json")?.and_then(|s|serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    let follow=answer.as_object_mut().and_then(|o|o.remove("followUp"));
    let kept_rounds=answer.as_object_mut().and_then(|o|o.remove("followUps"));
    if !answer["by"].is_string(){answer=Value::Null;}
    let title=string("title")?;
    let body=string("body")?;
    let mut result=json!({"id":string("id")?,"kind":kind,"projectName":project,"projectKey":optional("project_key")?,
        "sessionId":optional("session_id")?,"title":title,"body":body,"payload":payload,"status":string("status")?,
        "answer":answer,"outbound":string("outbound")?,"provenance":provenance,"createdAt":row.get::<_,i64>("created_at")?,
        "updatedAt":row.get::<_,i64>("updated_at")?});
    let follow=follow.filter(is_round);
    if result["payload"]["wakeStatus"] == "exhausted" { result["wakeStatus"] = json!("exhausted"); }
    let rounds=rounds_of(kept_rounds.as_ref(),follow.as_ref());
    if let Some(f)=follow{result["followUp"]=f;}
    if !rounds.is_empty(){result["followUps"]=Value::Array(rounds);}
    if super::card_ok::card_ok_shown(&result){result["okOffered"]=json!(true);}
    // Why an open decision shows no OK, so the card says the real reason (a hidden value; length never withholds it in PPM).
    else if result["status"]=="open" && super::card_ok::ok_withheld(&result)==Some(super::card_ok::OkWithheld::Hidden)
        && super::card_ok::OK_CARD_KINDS.contains(&result["kind"].as_str().unwrap_or("")){result["okWithheld"]=json!("hidden");}
    super::card_snooze::render_snooze(row,&mut result);
    Ok(result)
}

/// A round of reply and answer as stored: its answer's text (empty while it waits), whether that was cut, and when.
pub(crate) fn is_round(v:&Value)->bool{v["text"].is_string() && v["truncated"].is_boolean() && v["at"].is_number()}

/// The rounds of reply and answer a card keeps, oldest first (TS `parseFollowUps`): `followUps`, else the one `followUp` a
/// card answered before rounds were kept has, which is then its one round.
pub(crate) fn rounds_of(rounds:Option<&Value>,latest:Option<&Value>)->Vec<Value>{
    let rounds:Vec<Value>=rounds.and_then(Value::as_array).map(|a|a.iter().filter(|r|is_round(r)).cloned().collect()).unwrap_or_default();
    if rounds.is_empty(){latest.filter(|f|is_round(f)).cloned().into_iter().collect()}else{rounds}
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
    let include_expired=open && q.get("expired").is_some_and(|v|v=="1"||v=="true");
    // `?snoozed=1`: the snoozed cards instead, the soonest back first (the "Snoozed" section).
    let snoozed=open && q.get("snoozed").is_some_and(|v|v=="1"||v=="true");
    // `?awaiting=1`: the cards the user answered in words whose answer the manager still owes (never counted as waiting).
    let awaiting=open && !snoozed && q.get("awaiting").is_some_and(|v|v=="1"||v=="true");
    if project.as_ref().is_some_and(|s|s.is_empty()||s.encode_utf16().count()>200){return Err(api::bad("project is a project's name"));}
    api::db(s,move|db|{
        let select=crate::chat::remembered_approvals::key_join("SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key");
        let mut cards=if open{
            // Reports the user left past `report_expiry_days` are not in the default list; `?expired=1` keeps them.
            let mut cards=if snoozed{super::card_snooze::list_snoozed(db)?}else if awaiting{super::card_awaiting_answer::list_awaiting(db)?}else{super::report_cleanup::list_waiting(db,jiff::Timestamp::now().as_millisecond(),include_expired)?};
            if let Some(project)=project{cards.retain(|c|c["projectName"]==project);}
            for card in &mut cards{super::card_open_chat::attach(db,card);super::card_reply_requests::attach(db,card)?;}
            // The snoozed list says when each card comes back, in the user's zone.
            if snoozed{return Ok(api::ok(json!({"cards":cards,"zone":super::card_snooze_service::user_zone(db)})));}
            if awaiting{return Ok(api::ok(json!({"cards":cards})));}
            super::card_priority::attach(db,&mut cards,&jiff::Zoned::now().date().to_string())?;
            super::card_queue::attach_held_counts(db,&mut cards)?;
            return Ok(api::ok(json!({"cards":cards})));
        }else{
            let mut stmt=db.prepare(&format!("{select} WHERE (?1 IS NULL OR c.created_at<?1) AND (?2 IS NULL OR p.name=?2) ORDER BY c.created_at DESC,c.rowid DESC LIMIT ?3"))?;
            let cards=stmt.query_map(params![before,project,limit as i64+1],render)?.collect::<rusqlite::Result<Vec<_>>>()?;
            cards
        };
        let more=cards.len()>limit;
        cards.truncate(limit);
        for card in &mut cards{super::card_open_chat::attach(db,card);super::card_reply_requests::attach(db,card)?;}
        Ok(api::ok(json!({"nextBefore":if more{cards.last().map(|c|&c["createdAt"])}else{None},"cards":cards})))
    }).await
}
