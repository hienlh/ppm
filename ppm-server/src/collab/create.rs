use super::*;
use crate::mcp_http::text_result;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
#[derive(Clone, Default)]
pub(crate) struct SpawnSlots(Arc<Mutex<HashMap<String, HashSet<String>>>>);
impl SpawnSlots {
    pub(crate) fn finish(&self, project: &str, id: &str) {
        let mut slots = self.0.lock().unwrap();
        if let Some(ids) = slots.get_mut(project) {
            ids.remove(id);
            if ids.is_empty() {
                slots.remove(project);
            }
        }
    }
}
struct Reservation {
    slots: SpawnSlots,
    project: String,
    id: String,
    handed_off: bool,
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.handed_off {
            self.slots.finish(&self.project, &self.id);
        }
    }
}
pub(super) async fn call(
    s: Server,
    project: String,
    caller: String,
    args: Value,
) -> Result<Value, Failure> {
    if args.get("manager").is_some_and(|v| !v.is_boolean()) {
        return Err(api::bad("`manager` must be true or false."));
    }
    if args["manager"] == true {
        return Err(api::bad(
            "Only the PPM Assistant can create a project's manager chat.",
        ));
    }
    let raw = args["title"].as_str().unwrap_or("");
    let title = raw
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(60)
        .collect::<String>()
        .trim_end()
        .to_owned();
    if title.is_empty() {
        return Err(api::bad(
            "`title` is required: a few words the user will see in the session list.",
        ));
    }
    let task = args["task"].as_str().unwrap_or("");
    if task.trim().is_empty() {
        return Err(api::bad("`task` is required."));
    }
    if task.len() > 24576 {
        return Err(api::bad(format!("`task` is {} KB; one call carries at most 24 KB (about 24,000 characters of English, fewer in scripts that take more bytes a character). Shorten it, or write the details to a file in the project and send its path.",task.len().div_ceil(1024))));
    }
    if args.get("project").is_some_and(|v| v != &project) {
        return Err(api::bad(format!(
            "Sessions are created in your own project only (\"{project}\"). Leave `project` out."
        )));
    }
    if args.get("wait").is_some_and(|v| !v.is_boolean()) {
        return Err(api::bad("`wait` must be true or false."));
    }
    if args.get("role").is_some() && args.get("design").is_some() {
        return Err(api::bad("`role` and `design` cannot go together: an agent is an ordinary chat."));
    }
    if args.get("design").is_some() {
        return Err(api::bad(
            "Design session creation is unavailable in this build.",
        ));
    }
    if args.get("model").is_some_and(|v| {
        v.as_str()
            .is_none_or(|x| x.trim().is_empty() || x.encode_utf16().count() > 100)
    }) {
        return Err(api::bad("`model` must be a model name."));
    }
    let scope = project.clone();
    let state = s.clone();
    let preferred = args.get("provider").cloned();
    let child = uuid::Uuid::new_v4().to_string();
    let reserved = child.clone();
    let requested_role = args.get("role").cloned();
    let (parent,provider,depth,ask,minutes,role,mut slot)=api::db(s.clone(),move|db|{
        let ai=crate::chat::prepare::config(db)?;
        let parent=super::send::session(db,&scope,&caller,&ai)?;
        let provider=preferred.as_ref().map_or(Some(parent.provider),Value::as_str).unwrap_or("").to_owned();
        if !crate::chat::prepare::available().as_array().unwrap().iter().any(|p|p["id"]==provider){return Err(api::bad("`provider` must be claude, codex or antigravity, and available in this PPM."))}
        let role=requested_role.as_ref().map(|v|crate::org::role::Role::parse(db,&scope,&parent.id,v)).transpose()?;
        let settings=&ai["session_collab"];
        let max=settings["maxDepth"].as_i64().unwrap_or(3);
        let depth=db.query_row("WITH RECURSIVE parents(id,d) AS (SELECT ?1,1 UNION ALL SELECT p.parent,d+1 FROM chat_spawns p JOIN parents ON p.child=parents.id WHERE d<=64) SELECT max(d) FROM parents",[&parent.original],|r|r.get::<_,i64>(0))?;
        if depth>max{return Err(api::bad(format!("Sessions created by sessions may go {max} levels deep, and yours is already at that depth. Do the work yourself, or report back to the session that created yours.")))}
        let ask=settings["askBeforeCreate"]!=false && !db.query_row("SELECT EXISTS(SELECT 1 FROM collab_create_grants WHERE session=?)",[&parent.original],|r|r.get::<_,bool>(0))?;
        let max=settings["maxRunningSpawned"].as_u64().unwrap_or(5) as usize;
        let mut q=db.prepare("SELECT child FROM chat_spawns JOIN chat_sessions s ON s.id=child WHERE s.project=?")?;
        let mut slots=state.spawn_slots.0.lock().unwrap();
        let pending=slots.entry(scope.clone()).or_default();
        let mut active=pending.clone();
        for id in q.query_map([&scope],|r|r.get::<_,String>(0))?{let id=id?;if state.chats.phase(&scope,&id)["running"]==true{active.insert(id);}}
        if active.len()>=max{return Err(api::bad(format!("{max} AI-created sessions of this project are already running, the most the user allows at once. Wait for one to finish (session_status shows which), or do the work yourself.")))}
        pending.insert(reserved.clone());drop(slots);
        let slot=Reservation{slots:state.spawn_slots.clone(),project:scope,id:reserved,handed_off:false};
        Ok((parent,provider,depth,ask,settings["waitTimeoutMinutes"].as_u64().unwrap_or(10),role,slot))
    }).await?;
    let inherited = s.chats.collab_status(&project, &parent.original);
    let model = args["model"].as_str().map(str::trim).or_else(|| {
        if parent.provider == provider {
            inherited["model"].as_str()
        } else {
            None
        }
    });
    let grant = if ask || role.is_some() {
        let card = if let Some(role) = &role { role.card(&project,&parent.title,&provider,&parent.mode,task) } else {json!({"kind":"create","title":title,"providerId":provider,"model":model,"task":task,"depth":depth})};
        match approvals::ask(&s, &project, &parent.original, card, role.is_none()).await {
            Ok(a) => a == "allow_session",
            Err(e) => {
                return Ok(text_result(
                    &format!("The session was not created. {e}"),
                    true,
                ))
            }
        }
    } else {
        false
    };
    let scope = project.clone();
    let id = child.clone();
    let parent_id = parent.original.clone();
    let name = title.clone();
    let mode = parent.mode.clone();
    let codex = provider == "codex";
    let approved_role=role.clone();
    api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,?,?,strftime('%Y-%m-%dT%H:%M:%fZ','now'))",params![id,scope,name])?;
        tx.execute("INSERT INTO session_titles(session_id,title) VALUES(?,?)",params![id,name])?;
        tx.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?,?)",params![id,mode])?;
        if codex{tx.execute("INSERT INTO codex_sessions(id) VALUES(?)",[&id])?;}
        if grant{tx.execute("INSERT OR IGNORE INTO collab_create_grants VALUES(?)",[&parent_id])?;}
        super::record_spawn(&tx,&id,&parent_id,&scope)?;
        let pair=if id<parent_id{[&id,&parent_id]}else{[&parent_id,&id]};
        tx.execute("INSERT INTO chat_pairs(first,second,last_at) VALUES(?,?,?)",params![pair[0],pair[1],jiff::Timestamp::now().as_millisecond()])?;
        tx.execute("INSERT INTO collab_budget(first,second,used) VALUES(?,?,1)",params![pair[0],pair[1]])?;
        if let Some(role)=approved_role {role.insert(&tx,&scope,&id,if codex {"codex"}else{"claude"})?;}
        tx.commit()?;Ok(())
    }).await?;
    let _=s.events.send(json!({"type":"session:created","sessionId":child,"providerId":provider,"projectName":project,"title":title,"spawnedBy":parent.id,"parentTitle":parent.title,"parentProviderId":parent.provider,"depth":depth,"createdAt":format!("{:.3}",jiff::Timestamp::now())}).to_string());
    if role.is_some(){let _=s.events.send(json!({"type":"org:changed","projects":[project]}).to_string());}
    let delivery = uuid::Uuid::new_v4().to_string();
    let wait = if args["wait"] == true {
        Some(
            s.collab_waits
                .start(&parent.original, &child, &delivery)
                .map_err(api::bad)?,
        )
    } else {
        None
    };
    let message = super::send::envelope(&project, &parent, task);
    if let Err(e) = crate::chat::socket::deliver_collab(
        s.clone(),
        project.clone(),
        child.clone(),
        &delivery,
        &parent.original,
        message,
        &parent.mode,
        model,
    )
    .await
    {
        return Err(api::bad(format!("Session {child} (\"{title}\") was created, but its task was not delivered: {} Send it again with send_to_session.",e.1)));
    }
    slot.handed_off = true;
    let reply = match wait {
        Some(w) => Some(
            w.outcome(Duration::from_secs(minutes.saturating_mul(60)))
                .await,
        ),
        None => None,
    };
    let view = super::status(s, project, parent.original, json!({"session_ids":[child]}),reply.is_some()).await?;
    let data: Value = serde_json::from_str(view["content"][0]["text"].as_str().unwrap_or("{}"))?;
    let mut result = json!({"sessionId":child,"title":title,"providerId":provider,"model":model,"status":data["sessions"][0]});
    if let Some(role)=role {
        result["agent"]=json!({"title":role.title,"icon":role.icon,"department":role.department,"reportsTo":role.reports_to});
    }
    if let Some(reply) = reply {
        result["reply"] = reply
    }
    Ok(text_result(&serde_json::to_string_pretty(&result)?, false))
}
