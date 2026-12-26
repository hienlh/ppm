pub(crate) mod assistant_guards;
pub(crate) mod secret_guard;
mod secret_guard_tracking;
pub(crate) mod org_tools;
pub(crate) mod org_member_add;
pub(crate) mod schedules;
pub(crate) mod set_mode;
pub(crate) mod set_model;
pub(crate) mod unread;
pub(crate) mod pair_limit;
pub(crate) use assistant_guards::AssistantSendGuards;
pub(crate) use create::SpawnSlots;
pub(crate) mod create;
mod create_kind;
pub(crate) mod delegated_entry;
pub(crate) mod send;
pub(crate) mod message_manager;
pub(crate) mod waits;
pub(crate) mod approvals;
pub(crate) mod deferred;
pub(crate) mod deferred_live;
pub(crate) mod route;
pub(crate) mod turn_routing;
pub(crate) mod cli_tools;
mod design_create_tool;
mod ext_tools;
mod git_worktree_tools;
pub(crate) mod session_control_tools;
#[cfg(test)]
mod cross_project_routing_tests;
#[cfg(test)]
mod paper_send_tests;

/// How long a session-tool call from an Antigravity chat may take (TS `AGY_ANSWER_WITHIN_MS`): agy ends
/// every MCP call after 3 minutes and ACP cannot lengthen it, so its cards and waits give up before that.
pub(crate) const AGY_ANSWER_WITHIN: std::time::Duration = std::time::Duration::from_millis(165_000);

tokio::task_local! {
    /// The caller's deadline (TS `caller.answerBy`), set by `/api/sessions-mcp` around one call from an
    /// Antigravity chat; unset for every other caller, which waits the full time.
    pub(crate) static ANSWER_BY: Option<tokio::time::Instant>;
}

/// The caller's deadline, when the running call has one.
pub(crate) fn answer_by() -> Option<tokio::time::Instant> {
    ANSWER_BY.try_with(|v| *v).ok().flatten()
}

/// `wait` capped to what is left before the caller's deadline.
pub(crate) fn capped_wait(wait: std::time::Duration) -> std::time::Duration {
    match answer_by() {
        Some(by) => wait.min(by.saturating_duration_since(tokio::time::Instant::now())),
        None => wait,
    }
}

use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::post,
    Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{project}/chat/sessions/{id}/stop-waiting",post(waits::stop)).route("/api/sessions-collab/pair-limits",axum::routing::get(pair_limit::overview)).route("/api/sessions-collab/approvals/{id}",post(approvals::answer)).route("/api/sessions-collab/deferred",axum::routing::get(deferred_live::list)).route(
        "/api/project/{project}/chat/sessions/{id}/stop-children",
        post(stop_children),
    )
}
fn valid(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
pub(crate) fn is_assistant_session(db: &Connection, id: &str) -> Result<bool, Failure> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM assistant_sessions a LEFT JOIN codex_sessions c ON c.id=a.id WHERE a.id=?1 OR c.thread_id=?1)",
        [id],
        |r| r.get(0),
    )?)
}
pub(crate) fn original(
    db: &Connection,
    project: &str,
    id: &str,
) -> Result<Option<String>, Failure> {
    Ok(db.query_row("SELECT s.id FROM chat_sessions s LEFT JOIN codex_sessions c ON s.id=c.id LEFT JOIN antigravity_sessions a ON a.id=s.id WHERE coalesce(s.project,CASE WHEN s.id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END)=?1 AND (s.id=?2 OR c.thread_id=?2 OR a.acp_id=?2)",params![project,id],|r|r.get(0)).optional()?)
}
pub(crate) fn children(
    db: &Connection,
    project: &str,
    parent: &str,
) -> Result<Vec<(String, String)>, Failure> {
    let mut q=db.prepare("SELECT s.id,coalesce(c.thread_id,s.id) FROM chat_spawns p JOIN chat_sessions s ON s.id=p.child LEFT JOIN codex_sessions c ON c.id=s.id WHERE p.parent=? AND s.project=? ORDER BY p.rowid")?;
    let rows = q
        .query_map(params![parent, project], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}
pub(crate) fn record_spawn(
    db: &Connection,
    child: &str,
    parent: &str,
    project: &str,
) -> Result<(), Failure> {
    let Some(parent) = original(db, project, parent)? else {
        return Err(api::bad("Parent session not found"));
    };
    db.execute(
        "INSERT INTO chat_spawns(child,parent) VALUES(?,?)",
        params![child, parent],
    )?;
    Ok(())
}
async fn stop_children(
    State(s): State<Server>,
    Path((project, id)): Path<(String, String)>,
) -> Reply {
    if !valid(&id) {
        return Err(api::bad("Invalid session id"));
    }
    api::db(s.clone(), move |db| {
        api::chat_project_path(db, &s.home, &project)?;
        let mut stopped = Vec::new();
        if let Some(parent) = original(db, &project, &id)? {
            for (original, id) in children(db, &project, &parent)? {
                if s.chats.phase(&project, &original)["running"] == true {
                    s.chats
                        .cancel(&project, &original)
                        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                    stopped.push(id);
                }
            }
        }
        Ok(api::ok(json!({"stopped":stopped})))
    })
    .await
}

#[derive(Clone, Default)]
pub(crate) struct Calls(
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<std::time::Instant>>>>,
);
impl Calls {
    fn take(&self, caller: &str) -> bool {
        let now = std::time::Instant::now();
        let mut entries = self.0.lock().unwrap();
        entries.retain(|_, v| {
            v.retain(|t| now.duration_since(*t).as_secs() < 60);
            !v.is_empty()
        });
        let times = entries.entry(caller.to_owned()).or_default();
        if times.len() >= 30 {
            return false;
        }
        times.push(now);
        true
    }
}
#[derive(Clone,Default)]
pub(crate) struct Slots(std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String,usize>>>);
struct Slot(Slots,String);
impl Slots {
    fn acquire(&self,caller:&str)->Option<Slot>{
        let mut counts=self.0.lock().unwrap();
        let count=counts.entry(caller.to_string()).or_default();
        if *count>=3{return None}
        *count+=1;
        Some(Slot(self.clone(),caller.into()))
    }
}
impl Drop for Slot {
    fn drop(&mut self){
        let mut counts=self.0.0.lock().unwrap();
        if let Some(count)=counts.get_mut(&self.1){*count-=1;if *count==0{counts.remove(&self.1);}}
    }
}
pub(crate) fn is_unattended_assistant(s: &Server, orig: &str, canonical: &str) -> bool {
    use crate::assistant::{full_mode::TurnOrigin, sessions::PROJECT};
    s.chats
        .turn_origin(PROJECT, orig)
        .or_else(|| s.chats.turn_origin(PROJECT, canonical)).is_some_and(TurnOrigin::is_unattended)
}
pub(crate) async fn call(s:Server, project:String, caller:String, tool:&str, args:serde_json::Value)->Result<serde_json::Value,Failure>{
    use crate::mcp_http::text_result;
    if !s.collab_calls.take(&caller) {
        const TOO_MANY: &str = "At most 30 session tool calls a minute; wait a little before the next.";
        if tool == "send_to_session" {
            send::note_unsent(&s, &caller, &args, TOO_MANY).await;
        }
        return Ok(text_result(TOO_MANY, true));
    }
    if project == crate::assistant::sessions::PROJECT && tool == "create_session" {
        let canon = s.chats.assistant_canonical(&caller);
        if is_unattended_assistant(&s, &caller, &canon) {
            return Ok(text_result(crate::assistant::full_mode::UNATTENDED_REFUSAL, true));
        }
    }
    if tool!="session_status" {
        let Some(_slot)=s.collab_slots.acquire(&caller) else{
            const BUSY: &str = "At most 3 session tool calls may run at once; wait for one to finish.";
            if tool == "send_to_session" {
                send::note_unsent(&s, &caller, &args, BUSY).await;
            }
            return Ok(text_result(BUSY,true))
        };
        if tool=="create_session"{
            create::call(s,project,caller,args).await
        } else if tool=="design_screenshot"{
            crate::design_shots::mcp_call(s,project,caller,args).await
        } else if crate::design_share::tools::is_tool(tool){
            crate::design_share::tools::call(s,project,caller,tool,args).await
        } else {
            send::call(s,project,caller,args).await
        }
    } else {
        status(s,project,caller,args,true).await
    }
}
/// Matches TS `collab-status.ts::noteAiTextRead`: whether a session-collab result brings another AI's
/// words (a chat's `lastAssistantText`, a reply it waited for, or a `waiting_for_user` card title).
pub(super) fn ai_text_read(
    statuses: &[serde_json::Value],
    reply: Option<&serde_json::Value>,
) -> bool {
    let ai_text = reply.is_some_and(|r| {
        r["replied"] == true || r["reason"].as_str() == Some("waiting_for_user")
    });
    let has_last = statuses
        .iter()
        .any(|st| st["lastAssistantText"].as_str().is_some_and(|t| !t.is_empty()));
    ai_text || has_last
}

/// Marks the PPM Assistant's running turn untrusted (`read`) when [`ai_text_read`] is true.
pub(super) fn note_ai_text_read(
    s: &Server,
    project: &str,
    caller: &str,
    statuses: &[serde_json::Value],
    reply: Option<&serde_json::Value>,
) {
    if project != crate::assistant::sessions::PROJECT {
        return;
    }
    if ai_text_read(statuses, reply) {
        let canon = s.chats.assistant_canonical(caller);
        s.assistant_provenance
            .mark_untrusted(&canon, crate::assistant::provenance::UntrustedReason::Read);
    }
}

pub(crate) async fn status(
    s: Server,
    project: String,
    caller: String,
    args: serde_json::Value,
    consume:bool,
) -> Result<serde_json::Value, Failure> {
    use crate::mcp_http::text_result;
    api::db(s.clone(),move|db|{
        let is_assistant = project == crate::assistant::sessions::PROJECT;
        // An Antigravity caller's token names its ACP id (ppm/186); the unread counts and read notes below are keyed by the
        // chat's own id, and the relations and the own-session check go through every id the chat went by.
        let caller: String = db
            .query_row("SELECT id FROM antigravity_sessions WHERE acp_id=?1", [&caller], |r| r.get(0))
            .optional()?
            .unwrap_or(caller);
        let caller_canonical = crate::basic::sessions::resolve_live_id(db, &caller)?;
        let caller_ids = json!(crate::basic::sessions::identity_ids(db, &caller)?).to_string();
        let mut ids=Vec::new();
        if args["session_ids"].is_null(){
            if is_assistant {
                let mut q=db.prepare("SELECT session_id FROM manager_chats ORDER BY rowid")?;
                for row in q.query_map([],|r|r.get::<_,String>(0))? {let id=row?; if !ids.contains(&id){ids.push(id)} if ids.len()==20{break}}
            } else {
                let mut q=db.prepare("SELECT parent FROM chat_spawns WHERE child IN (SELECT value FROM json_each(?1)) UNION ALL SELECT child FROM chat_spawns WHERE parent IN (SELECT value FROM json_each(?1)) UNION ALL SELECT CASE WHEN first IN (SELECT value FROM json_each(?1)) THEN second ELSE first END FROM chat_pairs WHERE first IN (SELECT value FROM json_each(?1)) OR second IN (SELECT value FROM json_each(?1))")?;
                for row in q.query_map([&caller_ids],|r|r.get::<_,String>(0))? {let id=row?; if !ids.contains(&id){ids.push(id)} if ids.len()==20{break}}
            }
        }else if let Some(raw)=args["session_ids"].as_array().filter(|v|v.len()<=20 && v.iter().all(|x|x.is_string())){
            for v in raw{let id=v.as_str().unwrap().to_owned(); if !ids.contains(&id){ids.push(id)}}
        }else{return Ok(text_result("`session_ids` must list at most 20 session ids.",true))}
        let mut sessions=Vec::new();
        let mut errors=Vec::new();
        // The trace database, opened once and only when a chat's newest failure is read from it (ppm/232).
        let mut trace:Option<Option<rusqlite::Connection>>=None;
        for raw in ids{
            if !valid(&raw) {
                errors.push(format!("{}: `session_id` is not a session id.", raw.chars().take(64).collect::<String>()));
                continue;
            }
            if crate::basic::sessions::resolve_live_id(db, &raw)? == caller_canonical {
                errors.push(format!("{}: That is your own session; a session cannot message itself.", raw.chars().take(64).collect::<String>()));
                continue;
            }
            if is_assistant_session(db, &raw)? {
                errors.push(format!("{}: That is a PPM Assistant chat; the session tools never message the Assistant.", raw.chars().take(64).collect::<String>()));
                continue;
            }
            let session=db.query_row("SELECT s.id,coalesce(c.thread_id,s.id),s.project,coalesce(nullif(trim(t.title),''),nullif(nullif(trim(s.title),''),'New Chat')) FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id LEFT JOIN antigravity_sessions a ON a.id=s.id LEFT JOIN session_titles t ON t.session_id=coalesce(c.thread_id,s.id) WHERE (s.id=?1 OR c.thread_id=?1 OR a.acp_id=?1) AND s.id NOT IN (SELECT id FROM internal_chats)",[&raw],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?))).optional()?;
            let reason=match session {
                None=>"No PPM session with that id is known in this project. Sessions PPM did not open (one running in a terminal, say) cannot be messaged.",
                Some((ref orig,_,_,_)) if orig==&caller=>"That is your own session; a session cannot message itself.",
                Some((_,_,None,_))=>"That is a PPM Assistant chat; the session tools never message the Assistant.",
                Some((_,_,Some(ref owner),_)) if is_assistant && !db.query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE name=?1)",[owner],|r|r.get::<_,bool>(0))?=>"That chat's project is not registered in PPM.",
                Some((_,_,Some(ref owner),_)) if !is_assistant && owner!=&project=>"That session belongs to another project; the session tools reach your own project only.",
                Some((orig,id,Some(owner),title))=>{
                    let (parent,depth)=db.query_row("WITH RECURSIVE ancestry(id,n) AS (SELECT ?1,0 UNION ALL SELECT p.parent,n+1 FROM ancestry a JOIN chat_spawns p ON p.child=a.id WHERE n<64) SELECT (SELECT coalesce(c.thread_id,a.id) FROM ancestry a LEFT JOIN codex_sessions c ON c.id=a.id WHERE n=1),max(n) FROM ancestry",[&orig],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,i64>(1)?)))?;
                    let mut phase=s.chats.collab_status(&owner,&orig);
                    // No turn this process saw: the last answer and its time come from the trace, as cheap for a
                    // 200 MB transcript as for an empty one (the handle is gone after every restart).
                    if phase["phase"]=="idle" && phase["updatedAt"].is_null() {
                        if trace.is_none() { trace=Some(crate::session_trace::open(&s.home).ok()); }
                        if let Some(Some(tdb))=trace.as_ref() {
                            if let Ok(last)=crate::session_trace::last_answer_for_traces(tdb,&[orig.as_str(),id.as_str()]) {
                                phase["updatedAt"]=json!(last.ended_at.and_then(crate::session_trace::iso_ms));
                                if phase["lastAssistantText"].is_null() {
                                    phase["lastAssistantText"]=json!(crate::chat::socket::preview_line_of(last.chunks.iter().map(String::as_str)));
                                }
                            }
                        }
                    }
                    let provider=crate::basic::sessions::row_provider(db,&orig);
                    let picks=crate::chat::model_change::view(db,&crate::chat::prepare::config(db)?,&orig,provider,&phase)?;
                    let mut entry=json!({"sessionId":id,"title":title.unwrap_or_else(||format!("Session {}",id.chars().take(8).collect::<String>())),"providerId":crate::basic::sessions::recorded_provider(db,&orig)?,"model":phase["model"],"picks":picks,"phase":phase["phase"],"waitingFor":phase["waitingFor"],"spawnedBy":parent,"depth":depth,"lastAssistantText":phase["lastAssistantText"],"unreadReplies":s.collab_unread.count(&orig,&caller,consume),"updatedAt":phase["updatedAt"]});
                    // A chat standing on a card: which card, and how many AI messages wait behind it and from whom.
                    if let Some(card)=s.card_withdrawals.behind.status(&s,&[&orig,&id]) {entry["waitingCard"]=card;}
                    // ppm/232: how the newest turn failed, so a chat whose first turn was refused (a Codex account at its
                    // guard or cap) is not read as one that is still going to answer. Only the newest turn's: a failure
                    // older than the message just handed over is not this one's.
                    if phase["phase"]=="idle" {
                        let received=phase["receivedAt"].as_i64().unwrap_or(0);
                        let mut failed=phase["lastError"].clone();
                        if failed.is_null() {
                            if trace.is_none() { trace=Some(crate::session_trace::open(&s.home).ok()); }
                            if let Some(Some(tdb))=trace.as_ref() {
                                if let Ok(Some(e))=crate::session_trace::last_error_for_traces(tdb,&[orig.as_str(),id.as_str()]) {
                                    if e.at>received {failed=json!({"message":e.message,"at":crate::session_trace::iso_ms(e.at)});}
                                }
                            }
                        }
                        if !failed.is_null() {entry["lastError"]=failed;}
                    }
                    sessions.push(entry);
                    continue
                }
            };
            errors.push(format!("{}: {reason}",raw.chars().take(64).collect::<String>()));
        }
        note_ai_text_read(&s, &project, &caller, &sessions, None);
        let failed=sessions.is_empty() && !errors.is_empty();
        let mut result=json!({"sessions":sessions});
        if !errors.is_empty(){result["errors"]=json!(errors);}
        Ok(text_result(&serde_json::to_string_pretty(&result)?,failed))
    }).await
}

pub(crate) fn enabled(ai:&serde_json::Value, name:&str)->bool{
    let switches=&ai["ppm_tools"];
    switches[name].as_bool().unwrap_or_else(||{
        let intros:Vec<serde_json::Value>=serde_json::from_str(include_str!("../bootstrap/intros.json")).unwrap();
        intros.iter().filter_map(|i|i["tools"].as_array()).find(|tools|tools.iter().any(|x|x==name)).is_some_and(|tools|tools.iter().filter_map(|v|v.as_str()).any(|name|switches[name]==true))
    })
}

/// Whether a chat's turn carries the session tools server for its tools. Always: the tools standing in for the `ppm`
/// commands a chat's shell can no longer run (`cli_tools`) are on for every chat, as those commands were. The switches
/// of the collaboration tools still decide which of those are listed.
pub(crate) fn any_enabled(_ai:&serde_json::Value)->bool{
    true
}

/// What a session tool's card asks for, from its `kind`. Cards of a Codex create once carried the declared work kind
/// there (`code`, `media`...) in place of `create`; such a card is still read as the create it is.
pub(crate) fn approval_card_kind(kind: &str) -> &str {
    if crate::accounts::chat_work_kind::parse(kind).is_some() {
        "create"
    } else {
        kind
    }
}

/// Every key `ai.session_collab` holds besides the two limit maps. `PUT /api/settings/ai` refuses any other, and each
/// has a row in the Assistant's settings catalog (`assistant::settings_collab`, enforced by its tests).
pub(crate) const SETTING_KEYS: &[&str] =
    &["askBeforeCreate", "askBeforeManagerCreate", "pairLimitOn", "maxDepth", "maxAutoMessagesPerPair", "pairLimitWindowMinutes", "maxRunningSpawned", "waitTimeoutMinutes"];

/// A number of `ai.session_collab` as the reference's `resolveSessionCollabSettings` reads it: a finite number rounded
/// (half up, as `Math.round`) and held to its range, anything else its default. Saving clamps too, but a value stored
/// before that or written by hand (`ppm config set`) must not give a wait of hours or a depth of 50.
pub(crate) fn collab_setting(ai: &serde_json::Value, key: &str) -> i64 {
    let (min, max, default) = match key {
        "maxDepth" => (1, 5, 3),
        "maxAutoMessagesPerPair" => (1, 200, 20),
        "maxRunningSpawned" => (1, 20, 5),
        "waitTimeoutMinutes" => (1, 60, 10),
        "pairLimitWindowMinutes" => (5, 1440, 60),
        _ => unreachable!("ai.session_collab has no number named {key}"),
    };
    match ai["session_collab"][key].as_f64().filter(|n| n.is_finite()) {
        Some(n) => ((n + 0.5).floor() as i64).clamp(min, max),
        None => default,
    }
}

#[cfg(test)]
mod status_tests;
#[cfg(test)]
mod agy_caller_tests;

#[cfg(test)]
mod tests {
    use super::ai_text_read;

    /// ppm/88: an Antigravity caller's waits end by its deadline; every other caller's keep their length.
    #[tokio::test]
    async fn waits_are_capped_only_inside_an_antigravity_call() {
        use super::{capped_wait, ANSWER_BY};
        use std::time::Duration;
        let hour = Duration::from_secs(3600);
        assert_eq!(capped_wait(hour), hour);
        let by = tokio::time::Instant::now() + Duration::from_secs(2);
        let capped = ANSWER_BY.scope(Some(by), async { capped_wait(hour) }).await;
        assert!(capped <= Duration::from_secs(2), "{capped:?}");
        let gone = ANSWER_BY.scope(Some(tokio::time::Instant::now()), async { capped_wait(hour) }).await;
        assert_eq!(gone, Duration::ZERO);
        assert_eq!(ANSWER_BY.scope(None, async { capped_wait(hour) }).await, hour);
    }

    #[test]
    fn collab_settings_are_rounded_and_held_to_the_ts_ranges() {
        use super::collab_setting;
        let at = |key: &str, v: serde_json::Value| collab_setting(&json!({"session_collab": {key: v}}), key);
        // (key, min, max, default)
        for (key, min, max, default) in [
            ("maxDepth", 1, 5, 3),
            ("maxAutoMessagesPerPair", 1, 200, 20),
            ("maxRunningSpawned", 1, 20, 5),
            ("waitTimeoutMinutes", 1, 60, 10),
        ] {
            assert_eq!(collab_setting(&json!({}), key), default, "{key} missing");
            assert_eq!(collab_setting(&json!({"session_collab": []}), key), default, "{key} under a non-object");
            assert_eq!(at(key, json!("4")), default, "{key} as a string");
            assert_eq!(at(key, json!(true)), default, "{key} as a bool");
            assert_eq!(at(key, json!(null)), default, "{key} null");
            assert_eq!(at(key, json!(500)), max, "{key} above its range");
            assert_eq!(at(key, json!(1e300)), max, "{key} far above its range");
            assert_eq!(at(key, json!(0)), min, "{key} zero");
            assert_eq!(at(key, json!(-3)), min, "{key} negative");
            assert_eq!(at(key, json!(2.5)), 3, "{key} rounds half up");
            assert_eq!(at(key, json!(2.4)), 2, "{key} rounds down");
        }
        assert_eq!(at("waitTimeoutMinutes", json!(10.6)), 11);
        assert_eq!(at("maxRunningSpawned", json!(0.4)), 1);
    }
    use serde_json::json;

    #[test]
    fn ai_text_read_matches_ts_note_ai_text_read() {
        let clean = [json!({"sessionId": "s1", "lastAssistantText": null})];
        let empty_text = [json!({"sessionId": "s1", "lastAssistantText": ""})];
        let with_last = [json!({"sessionId": "s1", "lastAssistantText": "Done building."})];
        assert!(!ai_text_read(&[], None));
        assert!(!ai_text_read(&clean, None));
        assert!(!ai_text_read(&empty_text, None));
        assert!(!ai_text_read(&clean, Some(&json!({"replied": false, "reason": "timeout"}))));
        assert!(!ai_text_read(&clean, Some(&json!({"replied": false, "reason": "turn_ended_without_reply"}))));
        assert!(ai_text_read(&with_last, None));
        assert!(ai_text_read(&clean, Some(&json!({"replied": true, "text": "ok"}))));
        assert!(ai_text_read(&clean, Some(&json!({"replied": false, "reason": "waiting_for_user", "card": {"kind": "approval", "title": "Bash"}}))));
    }
}
