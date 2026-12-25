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
fn sanitize_title(raw: &str) -> String {
    raw.split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(60)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

pub(crate) fn resolve_target_project(
    db: &Connection,
    caller_project: &str,
    raw: Option<&Value>,
) -> Result<(String, String), Failure> {
    if caller_project != crate::assistant::sessions::PROJECT {
        if raw.is_some_and(|v| v != caller_project) {
            return Err(api::bad(format!(
                "Sessions are created in your own project only (\"{caller_project}\"). Leave `project` out."
            )));
        }
        let path = api::project_path(db, caller_project)?;
        return Ok((caller_project.to_owned(), path));
    }
    let Some(name) = raw.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(api::bad("`project` is required: the registered project to open the chat in (see projects_list)."));
    };
    if name == crate::assistant::sessions::PROJECT {
        return Err(api::bad("The Assistant's own chats are not a project. Name one of the user's projects (see projects_list)."));
    }
    let Some(path) = db
        .query_row("SELECT path FROM projects WHERE name=?1", [name], |r| r.get::<_, String>(0))
        .optional()?
    else {
        return Err(api::bad(format!(
            "No registered project is named \"{}\". Call projects_list for the names.",
            name.chars().take(100).collect::<String>()
        )));
    };
    Ok((name.to_owned(), path))
}

async fn create_manager(
    s: Server,
    caller_project: String,
    caller: String,
    args: Value,
) -> Result<Value, Failure> {
    if args.get("design").is_some() {
        return Err(api::bad("`design` and `manager` cannot go together."));
    }
    if args.get("role").is_some() {
        return Err(api::bad(
            "`role` and `manager` cannot go together: an agent is an ordinary chat, a manager chat is made with `manager` alone.",
        ));
    }
    let title = match args.get("title") {
        None => None,
        Some(v) => {
            let clean = v.as_str().map(sanitize_title).filter(|t| !t.is_empty());
            let Some(clean) = clean else {
                return Err(api::bad("`title` must be a few words the user will see in the session list."));
            };
            Some(clean)
        }
    };
    if args.get("task").is_some_and(|v| !v.is_string()) {
        return Err(api::bad("`task` must be text."));
    }
    let task = args["task"].as_str().unwrap_or("").to_owned();
    if task.len() > 24576 {
        return Err(api::bad(format!(
            "`task` is {} KB; one call carries at most 24 KB (about 24,000 characters of English, fewer in scripts that take more bytes a character). Shorten it, or write the details to a file in the project and send its path.",
            task.len().div_ceil(1024)
        )));
    }
    if args.get("wait").is_some_and(|v| !v.is_boolean()) {
        return Err(api::bad("`wait` must be true or false."));
    }
    if caller_project != crate::assistant::sessions::PROJECT {
        return Err(api::bad("Only PPM Assistant creates manager chats; leave out `manager`."));
    }
    if args.get("provider").is_some_and(|v| v != crate::assistant::managers::MANAGER_PROVIDER_ID) {
        return Err(api::bad("The manager chat runs on Claude for now."));
    }
    if args.get("model").is_some() {
        return Err(api::bad("A manager chat starts on the provider's default model; leave out `model`."));
    }
    let scope = caller_project.clone();
    let req_project = args.get("project").cloned();
    let (parent, target_project, target_path, perm_mode, minutes) = api::db(s.clone(), move |db| {
        let ai = crate::chat::prepare::config(db)?;
        let parent = super::send::resolve_caller(db, &scope, &caller, &ai)?;
        let (target_project, target_path) = resolve_target_project(db, &scope, req_project.as_ref())?;
        if let Some(existing) = db
            .query_row("SELECT session_id FROM manager_chats WHERE project_key=?1", [&target_path], |r| r.get::<_, String>(0))
            .optional()?
        {
            return Err(api::bad(format!(
                "{target_project} already has a manager chat (session {existing}): message it with send_to_session."
            )));
        }
        let aset = crate::assistant::settings::current(db)?;
        let perm_mode = aset["manager_default_mode"].as_str().unwrap_or("default").to_owned();
        let minutes = super::collab_setting(&ai, "waitTimeoutMinutes") as u64;
        Ok((parent, target_project, target_path, perm_mode, minutes))
    })
    .await?;
    let title = title.unwrap_or_else(|| format!("QL {target_project}"));
    let card = json!({
        "kind": "create",
        "manager": true,
        "askedBy": "assistant",
        "title": title,
        "providerId": "claude",
        "model": Value::Null,
        "task": task,
        "depth": 0,
        "projectName": target_project,
        "permissionMode": perm_mode,
    });
    if let Err(e) = approvals::ask(&s, &caller_project, &parent.original, card, false).await {
        return Ok(text_result(&format!("The manager chat was not created. {e}"), true));
    }
    let child = uuid::Uuid::new_v4().to_string();
    let p_name = target_project.clone();
    let p_path = target_path.clone();
    let c_id = child.clone();
    let c_title = title.clone();
    let c_mode = perm_mode.clone();
    let already: Option<String> = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(existing) = tx
            .query_row("SELECT session_id FROM manager_chats WHERE project_key=?1", [&p_path], |r| r.get::<_, String>(0))
            .optional()?
        {
            return Ok(Some(existing));
        }
        tx.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES(?,?,?,strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![c_id, p_name, c_title],
        )?;
        tx.execute("INSERT INTO session_titles(session_id,title) VALUES(?,?)", params![c_id, c_title])?;
        tx.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?,?)", params![c_id, c_mode])?;
        tx.commit()?;
        Ok(None)
    })
    .await?;
    if let Some(existing) = already {
        return Ok(text_result(
            &format!("{target_project} got a manager chat meanwhile (session {existing}), so none was created."),
            true,
        ));
    }
    let _ = s.events.send(
        json!({"type":"session:created","sessionId":child,"providerId":"claude","projectName":target_project,"title":title,"spawnedBy":Value::Null,"depth":0,"createdAt":format!("{:.3}",jiff::Timestamp::now())}).to_string(),
    );
    let assign_error = crate::assistant::managers::assign_by_assistant(s.clone(), target_project.clone(), child.clone())
        .await
        .err()
        .map(|e| e.1);
    let mut reply = None;
    let mut task_note = None;
    if !task.trim().is_empty() {
        let delivery = format!("{}{}", crate::chat::turn_bindings::CLIENT_ID_PREFIX, uuid::Uuid::new_v4());
        let wait = if args["wait"] == true {
            Some(s.collab_waits.start(&parent.original, &child, &delivery).map_err(api::bad)?)
        } else {
            None
        };
        let body = if assign_error.is_none() {
            let turn_id = s.chats.assistant_canonical(&parent.id);
            let prov = s.assistant_provenance.provenance(&turn_id, None);
            crate::assistant::provenance::encode_provenance(&task, &prov)
        } else {
            task.clone()
        };
        // Work handed down in a turn another project opened carries that project (`turn_routing`).
        let origin = super::route::origin_meta(&s, &caller_project, &[parent.id.as_str(), parent.original.as_str()]);
        let message = super::send::envelope_with(&caller_project, &parent, &body, false, origin.as_ref());
        match crate::chat::socket::deliver_collab(
            s.clone(),
            target_project.clone(),
            child.clone(),
            &delivery,
            &parent.original,
            message,
            &perm_mode,
            None,
        )
        .await
        {
            Ok(_) => {
                if let Some(w) = wait {
                    reply = Some(w.outcome(Duration::from_secs(minutes.saturating_mul(60))).await);
                }
                name_in_provider(&s, &child, "claude", &target_project, &title, &delivery);
                // The manager's answer to its task, when nothing waited for it, comes back as wake news.
                let claimed = reply.as_ref().is_some_and(|r: &Value| r["replied"] == true || r["reason"] == "turn_ended_without_reply");
                if assign_error.is_none() && !claimed {
                    crate::assistant::manager_signals::note_manager_asked(&parent.original, &child, false);
                }
            }
            Err(e) => {
                task_note = Some(format!("Its task was not delivered: {} Send it again with send_to_session.", e.1));
            }
        }
    }
    let view = super::status(s.clone(), caller_project.clone(), parent.original.clone(), json!({"session_ids":[child]}), reply.is_some()).await?;
    let data: Value = serde_json::from_str(view["content"][0]["text"].as_str().unwrap_or("{}"))?;
    super::note_ai_text_read(&s, &caller_project, &parent.original, &[data["sessions"][0].clone()], reply.as_ref());
    let mut result = json!({
        "sessionId": child,
        "title": title,
        "providerId": "claude",
        "model": Value::Null,
        "status": data["sessions"][0],
        "project": target_project,
        "manager": assign_error.is_none(),
    });
    if let Some(r) = reply {
        result["reply"] = r;
    }
    let notes: Vec<String> = [
        assign_error.as_ref().map(|e| format!("The chat was created but is not the manager chat: {e} It stays an ordinary chat.")),
        task_note,
    ]
    .into_iter()
    .flatten()
    .collect();
    if !notes.is_empty() {
        result["note"] = json!(notes.join(" "));
    }
    Ok(text_result(&serde_json::to_string_pretty(&result)?, assign_error.is_some()))
}

/// Validate `design` and look up its `(slug, title)` in `<target_path>/designs/<slug>`, matching TS `designFor`.
fn resolve_design(
    s: &Server,
    target_project: &str,
    target_path: &str,
    provider: &str,
    raw: Option<&Value>,
) -> Result<Option<(String, String)>, Failure> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let Some(slug) = raw.as_str().filter(|slug| crate::design_preview::slug_ok(slug)) else {
        return Err(api::bad(
            "`design` must be a design's slug: the name of its folder under designs/.",
        ));
    };
    // provider-lint: allow(TS collab-create.ts:75 `providerRunsDesign` = `supportsDesignInstructions`, which only the Claude and Codex providers set)
    if provider != "claude" && provider != "codex" {
        return Err(api::bad(format!(
            "{provider} cannot run a Design chat; leave `provider` out or pick another."
        )));
    }
    let missing = || {
        api::bad(format!(
            "Project \"{target_project}\" has no design \"{slug}\". Create it first (`ppm design create`), then open its Design chat."
        ))
    };
    let Some(root) = crate::design_crud::store::designs_root(s, target_path, false)
        .ok()
        .flatten()
    else {
        return Err(missing());
    };
    let dir = root.join(slug);
    let is_dir = crate::design_comments::store::lstat(&dir)
        .ok()
        .flatten()
        .is_some_and(|m| m.is_dir() && !crate::storage::platform_win::is_symlink_or_reparse(&m));
    if !is_dir {
        return Err(missing());
    }
    let has_file = |name: &str| {
        crate::design_comments::store::lstat(&dir.join(name))
            .ok()
            .flatten()
            .is_some_and(|m| m.is_file() && !crate::storage::platform_win::is_symlink_or_reparse(&m))
    };
    if !has_file(crate::design_crud::manifest::FILE)
        && !has_file(crate::design_crud::manifest::DEFAULT_ENTRY)
    {
        return Err(missing());
    }
    let (manifest, _, _) = crate::design_crud::store::load(&dir, slug).map_err(|_| missing())?;
    Ok(Some((slug.to_owned(), manifest.title)))
}

pub(super) async fn call(
    s: Server,
    project: String,
    caller: String,
    args: Value,
) -> Result<Value, Failure> {
    call_with_deliver(
        s,
        project,
        caller,
        args,
        |provider| {
            crate::chat::prepare::available()
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == provider)
        },
        |s, project, child, delivery, sender, message, perm_mode, model| async move {
            crate::chat::socket::deliver_collab(
                s,
                project,
                child,
                &delivery,
                &sender,
                message,
                &perm_mode,
                model.as_deref(),
            )
            .await
            .map(|_| ())
        },
    )
    .await
}

async fn call_with_deliver<P, F, Fut>(
    s: Server,
    project: String,
    caller: String,
    args: Value,
    provider_available: P,
    deliver: F,
) -> Result<Value, Failure>
where
    P: Fn(&str) -> bool + Send + 'static,
    F: FnOnce(Server, String, String, String, String, String, String, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<(), Failure>>,
{
    if args.get("manager").is_some_and(|v| !v.is_boolean()) {
        return Err(api::bad("`manager` must be true or false."));
    }
    if args["manager"] == true {
        return create_manager(s, project, caller, args).await;
    }
    let is_assistant = project == crate::assistant::sessions::PROJECT;
    let title = sanitize_title(args["title"].as_str().unwrap_or(""));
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
    if args.get("wait").is_some_and(|v| !v.is_boolean()) {
        return Err(api::bad("`wait` must be true or false."));
    }
    if args.get("role").is_some() && args.get("design").is_some() {
        return Err(api::bad("`role` and `design` cannot go together: an agent is an ordinary chat."));
    }
    if args.get("model").is_some_and(|v| {
        v.as_str()
            .is_none_or(|x| x.trim().is_empty() || x.encode_utf16().count() > 100)
    }) {
        return Err(api::bad("`model` must be a model name."));
    }
    if args.get("effort").is_some_and(|v| crate::chat::session_picks::valid_effort(v).is_none()) {
        return Err(api::bad(format!(
            "`effort` must be one of: {}.",
            crate::chat::session_picks::EFFORT_LEVELS.join(", ")
        )));
    }
    // What the work is decides whether Codex may take it once the Codex week is down to its reserve (see `routing`).
    let (declared_kind, kind_reason) = super::create_kind::parse_kind(&args)?;
    let scope = project.clone();
    let req_project = args.get("project").cloned();
    let state = s.clone();
    let mut preferred = args.get("provider").cloned();
    let claude_enabled = provider_available("claude");
    let routing = super::create_kind::route_for_reserve(&s, &project, &caller, preferred.as_ref(), &declared_kind, claude_enabled).await?;
    if routing.is_some() {
        preferred = Some(json!("claude"));
    }
    let child = uuid::Uuid::new_v4().to_string();
    let reserved = child.clone();
    let requested_role = args.get("role").cloned();
    let requested_design = args.get("design").cloned();
    let (parent,target_project,provider,perm_mode,mode_source,more_rights,bypass_unallowed,depth,ask,minutes,design,role,mut slot)=api::db(s.clone(),move|db|{
        let ai=crate::chat::prepare::config(db)?;
        let parent=super::send::resolve_caller(db,&scope,&caller,&ai)?;
        let (target_project, target_path) = resolve_target_project(db, &scope, req_project.as_ref())?;
        let provider=preferred.as_ref().map_or(Some(parent.provider),Value::as_str).unwrap_or("").to_owned();
        if !provider_available(&provider){return Err(api::bad("`provider` must be claude, codex or antigravity, and available in this PPM."))}
        let design = resolve_design(&state, &target_project, &target_path, &provider, requested_design.as_ref())?;
        let role=requested_role.as_ref().map(|v|crate::org::role::Role::parse(db,&target_project,&parent.id,is_assistant,v)).transpose()?;
        let settings=&ai["session_collab"];
        let max=super::collab_setting(&ai,"maxDepth");
        let depth=if is_assistant { 0 } else {
            db.query_row("WITH RECURSIVE parents(id,d) AS (SELECT ?1,1 UNION ALL SELECT p.parent,d+1 FROM chat_spawns p JOIN parents ON p.child=parents.id WHERE d<=64) SELECT max(d) FROM parents",[&parent.original],|r|r.get::<_,i64>(0))?
        };
        if depth>max{return Err(api::bad(format!("Sessions created by sessions may go {max} levels deep, and yours is already at that depth. Do the work yourself, or report back to the session that created yours.")))}
        // The Assistant's chat gets the mode a chat the user opens there gets; a session's, its own as the project's mode
        // for new chats allows (`childPermissionMode`). A project whose chats the user allowed into Bypass once is a
        // Bypass project for the Assistant and the project's manager chat, unless the project names a mode for new chats.
        use crate::chat::permission_mode as pm;
        let project_default = pm::project_default_mode(db, &target_project);
        if !is_assistant && !pm::is_chat_permission_mode(&parent.mode) {
            return Err(api::bad("PPM cannot tell which permission mode your session runs under, so it will not create a session that might get more rights than yours. The user can pick a mode for this chat and ask again."));
        }
        let caller_is_manager = !is_assistant
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?1 AND session_id IN (?2,?3))",
                params![target_path, parent.original, parent.id],
                |r| r.get::<_, bool>(0),
            )?;
        let bypass_project = (is_assistant || caller_is_manager) && pm::project_bypass_allowed(db, &target_project);
        let new_chat_mode = project_default.or_else(|| bypass_project.then(|| "bypassPermissions".to_owned()));
        let perm_mode = if is_assistant {
            new_chat_mode.clone().unwrap_or_else(|| {
                ai["providers"][&provider]["permission_mode"]
                    .as_str()
                    .filter(|m| pm::is_chat_permission_mode(m))
                    .unwrap_or("bypassPermissions")
                    .to_owned()
            })
        } else {
            pm::child_permission_mode(&parent.mode, new_chat_mode.as_deref()).to_owned()
        };
        let mode_source = if new_chat_mode.is_some() { "project-default" } else { "provider-default" };
        // The project's mode can give the child more than its creator has; a card shown says so. A child it puts in
        // Bypass above its creator asks whatever the create settings say until the user allows Bypass once.
        let more_rights = (!is_assistant && pm::is_mode_raise(Some(&parent.mode), &perm_mode)).then(|| parent.mode.clone());
        let bypass_unallowed = more_rights.is_some()
            && perm_mode == "bypassPermissions"
            && !pm::project_bypass_allowed(db, &target_project);
        // The user can let a project's manager chat create chats without asking. That covers its creates only, and
        // only a chat with no more rights than the manager has: more is the user's to give, on a card.
        let manager_unasked = caller_is_manager && settings["askBeforeManagerCreate"] == false && more_rights.is_none();
        let ask=is_assistant || (settings["askBeforeCreate"]!=false && !manager_unasked && !db.query_row("SELECT EXISTS(SELECT 1 FROM collab_create_grants WHERE session=?)",[&parent.original],|r|r.get::<_,bool>(0))?);
        let max=super::collab_setting(&ai,"maxRunningSpawned") as usize;
        let mut q=db.prepare("SELECT child FROM chat_spawns JOIN chat_sessions s ON s.id=child WHERE s.project=?")?;
        let mut slots=state.spawn_slots.0.lock().unwrap();
        let pending=slots.entry(target_project.clone()).or_default();
        let mut active=pending.clone();
        for id in q.query_map([&target_project],|r|r.get::<_,String>(0))?{let id=id?;if state.chats.phase(&target_project,&id)["running"]==true{active.insert(id);}}
        if active.len()>=max{return Err(api::bad(format!("{max} AI-created sessions of this project are already running, the most the user allows at once. Wait for one to finish (session_status shows which), or do the work yourself.")))}
        pending.insert(reserved.clone());drop(slots);
        let slot=Reservation{slots:state.spawn_slots.clone(),project:target_project.clone(),id:reserved,handed_off:false};
        Ok((parent,target_project,provider,perm_mode,mode_source,more_rights,bypass_unallowed,depth,ask,super::collab_setting(&ai,"waitTimeoutMinutes") as u64,design,role,slot))
    }).await?;
    // A model or effort asked for is the new chat's own pick, kept from its first turn (as the chat footer's chip does).
    // It must be one the chat's provider offers: refused here, before anything is asked or created, never replaced by a default.
    // A model named for Codex means nothing to the Claude chat the work was routed to, so it is dropped, not checked.
    let own_model = if routing.is_some() { None } else { args["model"].as_str().map(str::trim).map(str::to_owned) };
    let own_effort = args["effort"].as_str().map(str::to_owned);
    if own_model.is_some() || own_effort.is_some() {
        if !crate::chat::model_change::provider_has_picks(&provider) {
            return Err(api::bad(format!(
                "`model` and `effort` cannot be set for a {provider} chat. PPM changes the model and effort of Claude and Codex chats only; leave them out."
            )));
        }
        if let Some(m) = &own_model {
            crate::chat::model_change::check_model(&s, &provider, &target_project, m)
                .await
                .map_err(api::bad)?;
        }
    }
    // ppm/232: a chat whose first turn its account would refuse (Daily guard, usage cap, or for ordinary work on Codex
    // the Codex reserve) is not made. This is before the approval card and before any row is written, so the user is
    // not asked to allow work that cannot start and a retry does not leave an empty chat behind. The reserve's class is
    // the one the chat will be recorded with: the kind its caller declared.
    if !task.trim().is_empty() {
        let class = crate::accounts::chat_work_kind::class_of(&declared_kind, crate::accounts::chat_work_kind::ORIGIN_AI);
        if let Some((name, why)) = crate::accounts::cold_refusal_for(&s, &provider, &child, class).await? {
            return Ok(text_result(&format!("The session was not created: the {name} account refused it. {why} Nothing was created; try again once that lifts."), true));
        }
    }
    let inherited = if is_assistant { json!({}) } else { s.chats.collab_status(&project, &parent.original) };
    let model = own_model.as_deref().or_else(|| {
        if !is_assistant && parent.provider == provider {
            inherited["model"].as_str()
        } else {
            None
        }
    });
    // An agent (`role`) is made without asking, whatever Settings say: the user is told after, on a note card.
    let grant = if (role.is_none() && ask) || bypass_unallowed {
        let mut card = if is_assistant {
            json!({"kind":"create","title":title,"providerId":provider,"model":model,"effort":own_effort,"task":task,"depth":0,"askedBy":"assistant","projectName":target_project,"permissionMode":perm_mode,"modeSource":mode_source})
        } else {
            json!({"kind":"create","title":title,"providerId":provider,"model":model,"effort":own_effort,"task":task,"depth":depth})
        };
        if let Some((slug, design_title)) = &design {
            card["design"] = json!({"slug": slug, "title": design_title});
            if !is_assistant {
                card["permissionMode"] = json!(perm_mode);
            }
        }
        // What the creator says the work is, for the user to judge the provider by. Never in `kind`: that names what the
        // card asks, and every reader, remembered rule and answer keys on it.
        if provider == "codex" || routing.is_some() {
            card["workKind"] = json!(declared_kind);
            if let Some(reason) = &kind_reason {
                card["kindReason"] = json!(reason);
            }
        }
        if let Some(reason) = &routing {
            card["routed"] = json!({"from": "codex", "to": "claude", "reason": reason});
        }
        if let Some(creator_mode) = &more_rights {
            card["permissionMode"] = json!(perm_mode);
            card["modeSource"] = json!("project-default");
            card["moreRightsThanCreator"] = json!({"creatorMode": creator_mode});
        }
        let granted = match approvals::ask(&s, &project, &parent.original, card, !is_assistant).await {
            Ok(a) => !is_assistant && a == "allow_session",
            Err(e) => {
                return Ok(text_result(
                    &format!("The session was not created. {e}"),
                    true,
                ))
            }
        };
        if bypass_unallowed {
            let scope = target_project.clone();
            api::db(s.clone(), move |db| Ok(crate::chat::permission_mode::record_project_bypass_approval(db, &scope)?)).await?;
        }
        granted
    } else {
        false
    };
    // The chart may have changed since the role was parsed (another create took the last place).
    if let Some(role) = role.clone() {
        let scope = target_project.clone();
        if let Some(unfit) = api::db(s.clone(), move |db| role.still_fits(db, &scope)).await? {
            return Ok(text_result(&unfit, true));
        }
    }
    let scope = target_project.clone();
    let id = child.clone();
    let parent_id = parent.original.clone();
    let name = title.clone();
    let mode = perm_mode.clone();
    let codex = provider == "codex";
    let row_provider = provider.clone();
    let approved_role=role.clone();
    let design_slug_for_tx = design.as_ref().map(|(slug, _)| slug.clone());
    let (tx_model, tx_effort) = (own_model.clone(), own_effort.clone());
    let (kind_for_tx, kind_reason_for_tx) = (declared_kind.clone(), kind_reason.clone());
    api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,?,?,strftime('%Y-%m-%dT%H:%M:%fZ','now'))",params![id,scope,name])?;
        tx.execute("INSERT INTO session_titles(session_id,title) VALUES(?,?)",params![id,name])?;
        tx.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?,?)",params![id,mode])?;
        if codex{
            tx.execute("INSERT INTO codex_sessions(id) VALUES(?)",[&id])?;
            // What its creator said the work is: the Codex reserve holds ordinary work back and lets the rest through.
            crate::accounts::chat_work_kind::record(&tx,&id,&kind_for_tx,crate::accounts::chat_work_kind::ORIGIN_AI,kind_reason_for_tx.as_deref())?;
        }
        // The rows `chat::sessions::create` writes: without them the opener (`open_session_inner`) runs the chat on Claude.
        if matches!(row_provider.as_str(),"antigravity"|"cursor"|"mock"){tx.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?,?)",params![id,row_provider])?;}
        if row_provider=="antigravity"{tx.execute("INSERT INTO antigravity_sessions(id) VALUES(?)",[&id])?;}
        if row_provider=="cursor"{tx.execute("INSERT INTO cursor_sessions(id) VALUES(?)",[&id])?;}
        if let Some(slug) = design_slug_for_tx {
            tx.execute("INSERT INTO session_designs(session_id,design_slug) VALUES(?,?)", params![id, slug])?;
        }
        if !is_assistant {
            if grant{tx.execute("INSERT OR IGNORE INTO collab_create_grants VALUES(?)",[&parent_id])?;}
            super::record_spawn(&tx,&id,&parent_id,&scope)?;
            let pair=if id<parent_id{[&id,&parent_id]}else{[&parent_id,&id]};
            tx.execute("INSERT INTO chat_pairs(first,second,last_at) VALUES(?,?,?)",params![pair[0],pair[1],jiff::Timestamp::now().as_millisecond()])?;
            tx.execute("INSERT INTO collab_budget(first,second,used,window_start) VALUES(?,?,1,?)",params![pair[0],pair[1],jiff::Timestamp::now().as_millisecond()])?;
        }
        if let Some(role)=approved_role {role.insert(&tx,&scope,&id,&row_provider)?;}
        // The chat's own picks, written with the chat so its first turn and every later one run on them.
        if let Some(m)=&tx_model{crate::chat::session_picks::store_model(&tx,&id,m)?;}
        if let Some(e)=&tx_effort{crate::chat::session_picks::store_effort(&tx,&id,e)?;}
        tx.commit()?;Ok(())
    }).await?;
    if is_assistant {
        let _=s.events.send(json!({"type":"session:created","sessionId":child,"providerId":provider,"projectName":target_project,"title":title,"spawnedBy":Value::Null,"depth":0,"createdAt":format!("{:.3}",jiff::Timestamp::now())}).to_string());
    } else {
        let _=s.events.send(json!({"type":"session:created","sessionId":child,"providerId":provider,"projectName":target_project,"title":title,"spawnedBy":parent.id,"parentTitle":parent.title,"parentProviderId":parent.provider,"depth":depth,"createdAt":format!("{:.3}",jiff::Timestamp::now())}).to_string());
    }
    let mut role_problem: Option<String> = None;
    if let Some(role) = &role {
        let _=s.events.send(json!({"type":"org:changed","projects":[target_project]}).to_string());
        // The agent's first rules go in after the agent exists, as the AI's own change (or held on a card).
        let rules = match role.rules.as_deref() {
            Some(text) => Some(crate::org::save_own_rules(&s, &child, text, role.actor).await),
            None => None,
        };
        if let Some(Err(why)) = &rules {
            role_problem = Some(format!("the agent exists, but its rules were not saved: {why} Tell the user; they can write them on the Rules screen."));
        }
        announce_agent_created(&s, role, &target_project, &child, &provider, &perm_mode, rules.as_ref()).await;
    }
    let delivery = format!("{}{}", crate::chat::turn_bindings::CLIENT_ID_PREFIX, uuid::Uuid::new_v4());
    let wait = if args["wait"] == true {
        Some(
            s.collab_waits
                .start(&parent.original, &child, &delivery)
                .map_err(api::bad)?,
        )
    } else {
        None
    };
    let origin = super::route::origin_meta(&s, &project, &[parent.id.as_str(), parent.original.as_str()]);
    let message = super::send::envelope_with(&project, &parent, task, design.is_some(), origin.as_ref());
    if let Err(e) = deliver(
        s.clone(),
        target_project.clone(),
        child.clone(),
        delivery.clone(),
        parent.original.clone(),
        message,
        perm_mode.clone(),
        model.map(str::to_owned),
    )
    .await
    {
        return Err(api::bad(format!("Session {child} (\"{title}\") was created, but its task was not delivered: {} Send it again with send_to_session.",e.1)));
    }
    slot.handed_off = true;
    // A Codex chat is named while its turn still runs: RS keeps no app-server between turns (see `name_in_provider`).
    if provider != "claude" { // provider-lint: allow(name_in_provider takes only Claude and Codex and ignores any other provider)
        name_in_provider(&s, &child, &provider, &target_project, &title, &delivery);
    }
    let reply = match wait {
        Some(w) => {
            let mut r = w
                .outcome(Duration::from_secs(minutes.saturating_mul(60)))
                .await;
            if design.is_some() && r["replied"] != true && r["reason"] == "turn_ended_without_reply" {
                if let Some(answer) = s.chats.design_answer_reply(&target_project, &child, &delivery) {
                    r = answer;
                }
            }
            Some(r)
        }
        None => None,
    };
    if provider == "claude" { // provider-lint: allow(Claude is named after the wait, as TS does; a Codex chat before it, see name_in_provider)
        name_in_provider(&s, &child, &provider, &target_project, &title, &delivery);
    }
    let view = super::status(s.clone(), project.clone(), parent.original.clone(), json!({"session_ids":[child]}),reply.is_some()).await?;
    let data: Value = serde_json::from_str(view["content"][0]["text"].as_str().unwrap_or("{}"))?;
    super::note_ai_text_read(&s, &project, &parent.original, &[data["sessions"][0].clone()], reply.as_ref());
    let shown_id = data["sessions"][0]["sessionId"].as_str().unwrap_or(&child).to_owned();
    let mut result = json!({"sessionId":shown_id,"title":title,"providerId":provider,"model":model,"status":data["sessions"][0]});
    if let Some(effort) = &own_effort {
        result["effort"] = json!(effort);
    }
    if is_assistant {
        result["project"] = json!(target_project);
    }
    if let Some((slug, _)) = &design {
        result["design"] = json!(slug);
    }
    if provider == "codex" {
        result["kind"] = json!(declared_kind);
    }
    if let Some(reason) = &routing {
        result["routed"] = json!({"from": "codex", "to": "claude", "reason": reason, "note": "The Codex week is down to its reserve for images, video and scripts, so this ordinary work runs on Claude. Say so in your report; do not retry it on Codex."});
    }
    if let Some(role)=role {
        result["agent"]=json!({"title":role.title,"icon":role.icon,"department":role.department,"reportsTo":role.reports_to});
    }
    if let Some(note) = role_problem {
        result["note"] = json!(note);
    }
    if let Some(reply) = reply {
        result["reply"] = reply
    }
    Ok(text_result(&serde_json::to_string_pretty(&result)?, false))
}

/// TS `nameInProvider` (`collab-env.ts:105-116`): once the task's turn is named (`waitForTurnBinding`, two minutes at most,
/// then it goes ahead anyway), the chat's title goes where its provider keeps one. A failure is a warning, as in TS.
/// - Claude, with the SDK host on: `renameSession(id, title, { dir: projectPath })` into the transcript.
/// - Codex: the chat's id may have become its thread's (`resolveMigratedSession`), and the title follows it
///   (`setSessionTitle`); then `provider.setThreadName` is `thread/name/set` on the app-server a running turn of the chat
///   holds (`Chats::name_codex_thread`). Between turns RS holds no app-server (TS keeps one warm), so the name is kept in
///   the chat and sent at the start of its next turn when no running turn can take it (ppm/82).
/// - Antigravity has no `setThreadName` in TS either: nothing.
fn name_in_provider(s: &Server, child: &str, provider: &str, project: &str, title: &str, delivery: &str) {
    // Only Claude and Codex keep a title of their own for TS to set (`renameSession`, `setThreadName`); Antigravity has none.
    let claude = match provider {
        "claude" => true,
        "codex" => false,
        "antigravity" | "cursor" => return,
        _ => return,
    };
    if claude && !crate::chat::sdk_host::enabled() {
        return;
    }
    let (s, child, project, title, delivery) = (s.clone(), child.to_owned(), project.to_owned(), title.to_owned(), delivery.to_owned());
    tokio::spawn(async move {
        crate::chat::turn_bindings::wait(&delivery, NAME_WAIT).await;
        if !claude {
            let (id, named) = (child.clone(), title.clone());
            let migrated = api::db(s.clone(), move |db| {
                let now = crate::assistant::hub_tools::resolve_migrated_in_db(db, &id);
                if now != id {
                    db.execute(
                        "INSERT INTO session_titles(session_id,title) VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET title=excluded.title",
                        rusqlite::params![now, named],
                    )?;
                }
                Ok(now)
            })
            .await;
            match migrated {
                Ok(id) => {
                    // A name no running turn can take is kept for the chat's next one (`Named::Held`), so only a chat with
                    // no live actor at all goes unnamed.
                    use crate::chat::socket::Named;
                    let named = match s.chats.name_codex_thread(&project, &id, &title) {
                        Named::No => s.chats.name_codex_thread(&project, &child, &title),
                        named => named,
                    };
                    if named == Named::No {
                        plog!(Warn, "session-collab", "[WARN] ", "session={child} could not be named in codex: no live chat holds its thread");
                    }
                }
                Err(e) => plog!(Warn, "session-collab", "[WARN] ", "session={child} could not be named in codex: {}", e.1),
            }
            return;
        }
        let home = s.home.clone();
        let named = match api::db(s, move |db| api::chat_project_path(db, &home, &project)).await {
            Ok(path) => {
                let id = child.clone();
                tokio::task::spawn_blocking(move || crate::chat::sdk_host::rename_session(&id, &title, &path)).await.unwrap_or_else(|e| Err(e.to_string()))
            }
            Err(e) => Err(e.1),
        };
        if let Err(e) = named {
            plog!(Warn, "session-collab", "[WARN] ", "session={child} could not be named in claude: {e}");
        }
    });
}

/// TS `NAME_WAIT_MS`.
const NAME_WAIT: Duration = Duration::from_secs(120);

/// Tells the user, after the fact, that an AI made this agent: the note card in PPM and on Telegram
/// (`collab-create-role.ts:announceAgentCreated`).
#[allow(clippy::too_many_arguments)]
async fn announce_agent_created(
    s: &Server,
    role: &crate::org::role::Role,
    project: &str,
    agent: &str,
    provider: &str,
    permission_mode: &str,
    rules: Option<&Result<crate::org::OwnRules, String>>,
) {
    use crate::org::{OrgChange, OrgChangeKind, OrgFieldChange, OwnRules};
    let provider_label = match provider {
        "claude" => "Claude",
        "codex" => "Codex",
        other => other,
    };
    let mode_label = match permission_mode {
        "plan" => "Plan",
        "default" => "Ask",
        "acceptEdits" => "Smart",
        "bypassPermissions" => "Bypass permissions",
        other => other,
    };
    let saved = matches!(rules, Some(Ok(OwnRules::Saved)));
    let mut warning = Vec::new();
    if permission_mode == "bypassPermissions" {
        warning.push("This agent runs every tool without asking.");
    }
    if role.rules.is_some() && matches!(rules, Some(Err(_))) {
        warning.push("Its first rules were not saved: write them on the Rules screen.");
    }
    if role.rules.is_some() && matches!(rules, Some(Ok(OwnRules::Held))) {
        warning.push("Its first rules wait for your approval on their own card.");
    }
    let mut changes = vec![
        OrgFieldChange { label: "Title", from: None, to: role.title.clone() },
        OrgFieldChange { label: "Icon", from: None, to: role.icon.clone() },
    ];
    if let Some(department) = &role.department {
        changes.push(OrgFieldChange { label: "Department", from: None, to: department.clone() });
    }
    changes.push(OrgFieldChange { label: "Reports to", from: None, to: role.reports_to.clone() });
    changes.push(OrgFieldChange { label: "Runs on", from: None, to: format!("{provider_label} · {mode_label}") });
    crate::org::announce_org_change(
        s,
        OrgChange {
            kind: OrgChangeKind::AgentCreated,
            project_name: project.to_owned(),
            project_key: role.project_key().to_owned(),
            agent_session_id: agent.to_owned(),
            agent_provider_id: Some(provider.to_owned()),
            agent_title: role.title.clone(),
            by_chat: role.by_chat.clone(),
            changes,
            rules: if saved { role.rules.clone() } else { None },
            warning: (!warning.is_empty()).then(|| warning.join(" ")),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrated_codex_manager_creates_agents_with_decidable_starting_rules() {
        for provider in ["claude", "codex"] {
            let dir = tempfile::tempdir().unwrap();
            let server = crate::test_server(dir.path().join("home"));
            let project = dir.path().join("project");
            std::fs::create_dir_all(&project).unwrap();
            let parent = "11111111-1111-4111-8111-111111111111";
            let live = "22222222-2222-4222-8222-222222222222";
            {
                let db = server._db_anchor.lock().unwrap();
                db.execute("INSERT INTO projects(name,path,sort_order) VALUES('identity',?1,0)", [project.to_str().unwrap()]).unwrap();
                db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'identity','Manager','2026-01-01')", [parent]).unwrap();
                db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES(?1,?2)", params![parent,live]).unwrap();
                db.execute("INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,?2,'codex','user',1)", params![project.to_str().unwrap(),parent]).unwrap();
                db.execute_batch("INSERT OR REPLACE INTO settings(key,value) VALUES('agent_org','{\"enabled\":true}'),('ai','{\"session_collab\":{\"askBeforeCreate\":false}}');").unwrap();
            }
            let out = call_with_deliver(server.clone(), "identity".into(), live.into(),
                json!({"title":"Designer","task":"Design a screen","provider":provider,"role":{"title":"Designer","rules":"- Ask before publishing."}}),
                |_| true, |_, _, _, _, _, _, _, _| async { Ok(()) }).await.unwrap();
            assert_ne!(out["isError"], true, "{out}");
            let made: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
            let child = made["sessionId"].as_str().unwrap();
            let thread = "33333333-3333-4333-8333-333333333333";
            let hash: String;
            {
                let db = server._db_anchor.lock().unwrap();
                hash = db.query_row("SELECT pending_hash FROM org_rules WHERE scope_kind='self' AND scope_id=?1", [child], |r|r.get(0)).unwrap();
                if provider == "codex" { db.execute("UPDATE codex_sessions SET thread_id=?1 WHERE id=?2", params![thread,child]).unwrap(); }
                for id in [parent,live] {
                    assert!(crate::assistant::report_tools::is_reporting_manager(&db, id).unwrap());
                }
                for id in [child, if provider == "codex" { thread } else { child }] {
                    let resolved = super::super::send::session(&db, "identity", id, &json!({})).unwrap();
                    assert_eq!(resolved.original, child);
                    assert_eq!(resolved.id, if provider == "codex" { thread } else { child });
                }
            }
            for caller in [parent,live] {
                let status = super::super::status(server.clone(), "identity".into(), caller.into(), json!({}), false).await.unwrap();
                let status: Value = serde_json::from_str(status["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(status["sessions"][0]["sessionId"], if provider == "codex" { thread } else { child });
            }
            crate::org::decide_layer_from_telegram(server, "self", if provider == "codex" {thread} else {child}, "approve", &hash).await.unwrap();
        }
    }

    #[test]
    fn resolve_design_validates_slug_provider_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        let server = crate::test_server(&home);
        let proj_str = proj.to_str().unwrap();

        // None -> Ok(None)
        assert_eq!(resolve_design(&server, "demo", proj_str, "claude", None).unwrap(), None);

        // Invalid slug -> bad request
        let bad_slug = resolve_design(&server, "demo", proj_str, "claude", Some(&json!("../escape"))).unwrap_err();
        assert!(bad_slug.1.contains("design's slug"), "{}", bad_slug.1);
        let non_str = resolve_design(&server, "demo", proj_str, "claude", Some(&json!(42))).unwrap_err();
        assert!(non_str.1.contains("design's slug"), "{}", non_str.1);

        // Unsupported provider -> bad request
        let bad_prov = resolve_design(&server, "demo", proj_str, "antigravity", Some(&json!("landing"))).unwrap_err();
        assert!(bad_prov.1.contains("cannot run a Design chat"), "{}", bad_prov.1);

        // Missing design -> bad request naming project & slug
        let missing = resolve_design(&server, "demo", proj_str, "claude", Some(&json!("landing"))).unwrap_err();
        assert_eq!(
            missing.1,
            "Project \"demo\" has no design \"landing\". Create it first (`ppm design create`), then open its Design chat."
        );

        // Empty design folder without design.json or index.html -> missing
        let empty_dir = proj.join("designs").join("empty-one");
        std::fs::create_dir_all(&empty_dir).unwrap();
        assert!(resolve_design(&server, "demo", proj_str, "claude", Some(&json!("empty-one"))).is_err());

        // Valid design with design.json -> returns (slug, manifest.title)
        let landing_dir = proj.join("designs").join("landing");
        std::fs::create_dir_all(&landing_dir).unwrap();
        std::fs::write(
            landing_dir.join("design.json"),
            r#"{"title":"Landing Hero","kind":"page","entry":"index.html"}"#,
        )
        .unwrap();
        let found = resolve_design(&server, "demo", proj_str, "claude", Some(&json!("landing")))
            .unwrap()
            .unwrap();
        assert_eq!(found, ("landing".to_owned(), "Landing Hero".to_owned()));

        // Codex is also allowed for Design chats
        let found_codex = resolve_design(&server, "demo", proj_str, "codex", Some(&json!("landing")))
            .unwrap()
            .unwrap();
        assert_eq!(found_codex, ("landing".to_owned(), "Landing Hero".to_owned()));

        // Valid design with index.html only (no design.json) -> falls back to slug/title
        let html_only = proj.join("designs").join("quick-sketch");
        std::fs::create_dir_all(&html_only).unwrap();
        std::fs::write(html_only.join("index.html"), "<h1>Hi</h1>").unwrap();
        let found2 = resolve_design(&server, "demo", proj_str, "claude", Some(&json!("quick-sketch")))
            .unwrap()
            .unwrap();
        assert_eq!(found2.0, "quick-sketch");
    }

    #[test]
    fn design_envelope_sets_reply_via_answer_and_header() {
        let sender = super::super::send::Session {
            original: "caller-1".into(),
            id: "caller-1".into(),
            title: "Main chat".into(),
            provider: "claude",
            mode: "acceptEdits".into(),
            project: "demo".into(),
            project_path: "/tmp/demo".into(),
            design: false,
        };
        let env = super::super::send::envelope_for("demo", &sender, "Draw the login page", true);
        assert!(env.contains("Answer in your reply to this message; PPM passes that answer back to that session."), "{env}");
        assert!(env.contains("\"replyVia\":\"answer\""), "{env}");
        let ordinary = super::super::send::envelope_for("demo", &sender, "Check tests", false);
        assert!(ordinary.contains("Reply with send_to_session if a reply is needed."), "{ordinary}");
        assert!(!ordinary.contains("replyVia"), "{ordinary}");
    }

    #[tokio::test]
    async fn create_session_design_rejects_bad_combos_and_persists_session_designs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(proj.join("designs").join("hero")).unwrap();
        std::fs::write(
            proj.join("designs").join("hero").join("design.json"),
            r#"{"title":"Hero Page","kind":"page","entry":"index.html"}"#,
        )
        .unwrap();
        std::fs::write(proj.join("designs").join("hero").join("index.html"), "<main>Hero</main>").unwrap();

        let server = crate::test_server(&home);
        let caller_id = "11111111-1111-4111-8111-111111111111";
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'demo','Parent','2026-12-01T00:00:00.000Z')",
                [caller_id],
            )
            .unwrap();
            db.execute(
                "INSERT INTO chat_permission_modes(id,mode) VALUES(?,'acceptEdits')",
                [caller_id],
            )
            .unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({"session_collab": {"askBeforeCreate": false}}).to_string()],
            )
            .unwrap();
        }

        let allow_providers = |p: &str| matches!(p, "claude" | "codex" | "antigravity");

        // 1. role + design -> refused
        let err = call_with_deliver(
            server.clone(),
            "demo".into(),
            caller_id.into(),
            json!({"title":"Bad","task":"do","design":"hero","role":{"title":"Designer"}}),
            allow_providers,
            |_, _, _, _, _, _, _, _| async { Ok(()) },
        )
        .await
        .unwrap_err();
        assert!(err.1.contains("`role` and `design` cannot go together"), "{}", err.1);

        // 2. manager + design -> refused
        let err = call_with_deliver(
            server.clone(),
            "__assistant__".into(),
            caller_id.into(),
            json!({"manager":true,"design":"hero","project":"demo"}),
            allow_providers,
            |_, _, _, _, _, _, _, _| async { Ok(()) },
        )
        .await
        .unwrap_err();
        assert!(err.1.contains("`design` and `manager` cannot go together"), "{}", err.1);

        // 3. missing design -> refused, no session_designs written
        let err = call_with_deliver(
            server.clone(),
            "demo".into(),
            caller_id.into(),
            json!({"title":"Sketch","task":"draw","design":"nope"}),
            allow_providers,
            |_, _, _, _, _, _, _, _| async { Ok(()) },
        )
        .await
        .unwrap_err();
        assert!(err.1.contains("has no design \"nope\""), "{}", err.1);

        // 4. valid design -> creates chat_sessions + session_designs(id, 'hero'), sends replyVia=answer envelope, returns design slug!
        let delivered_body = Arc::new(Mutex::new(None::<String>));
        let capture = delivered_body.clone();
        let out = call_with_deliver(
            server.clone(),
            "demo".into(),
            caller_id.into(),
            json!({"title":"Hero sketch","task":"draw a hero section","design":"hero","model":"claude-sonnet-5-5"}),
            allow_providers,
            move |_s, _proj, _child, _delivery, _sender, body, _mode, _model| {
                *capture.lock().unwrap() = Some(body);
                async { Ok(()) }
            },
        )
        .await
        .unwrap();
        assert_ne!(out["isError"], true, "{out}");
        let body: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["design"], "hero");
        let sent_envelope = delivered_body.lock().unwrap().clone().expect("delivered");
        assert!(sent_envelope.contains("\"replyVia\":\"answer\""), "{sent_envelope}");
        let child_id = body["sessionId"].as_str().unwrap();
        {
            let db = server._db_anchor.lock().unwrap();
            let slug: String = db
                .query_row("SELECT design_slug FROM session_designs WHERE session_id=?", [child_id], |r| r.get(0))
                .unwrap();
            assert_eq!(slug, "hero");
            let mode: String = db
                .query_row("SELECT mode FROM chat_permission_modes WHERE id=?", [child_id], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "acceptEdits");
            // TS `persistChild`: the model the creator named is the chat's own pick, so `session_status` and later turns keep it.
            assert_eq!(crate::chat::session_picks::stored(&db, child_id).unwrap().0.as_deref(), Some("claude-sonnet-5-5"));
        }
        // Verify open_for_delivery STILL refuses the Design chat (ordinary-only policy preserved).
        let ordinary_err = crate::chat::socket::open_for_delivery(
            server.clone(),
            "demo".into(),
            child_id.to_owned(),
        )
        .await
        .err()
        .expect("open_for_delivery must reject design chats");
        assert_eq!(ordinary_err.1, "No ordinary project chat for this task");
    }

    /// ppm/339: `create_session { model, effort }` keeps both as the new chat's own picks, written with the chat, so the first
    /// turn and every later one run on them and `session_status` shows them as the chat's own. A request with no model
    /// leaves the picks alone, and one the provider does not offer is refused before anything is created.
    #[tokio::test]
    async fn create_session_keeps_the_requested_model_and_effort_as_the_chats_own_picks() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        let server = crate::test_server(&home);
        let caller_id = "22222222-2222-4222-8222-222222222222";
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)", [proj.to_str().unwrap()]).unwrap();
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'demo','Parent','2026-12-01T00:00:00.000Z')", [caller_id]).unwrap();
            db.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?,'acceptEdits')", [caller_id]).unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({"session_collab": {"askBeforeCreate": false}}).to_string()],
            )
            .unwrap();
        }
        let delivered: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let run = |args: Value| {
            let (server, delivered) = (server.clone(), delivered.clone());
            async move {
                call_with_deliver(
                    server,
                    "demo".into(),
                    caller_id.into(),
                    args,
                    |p| matches!(p, "claude" | "codex" | "antigravity"),
                    move |_, _, _, _, _, _, _, model| async move {
                        delivered.lock().unwrap().push(model);
                        Ok(())
                    },
                )
                .await
            }
        };
        let chats = || -> i64 {
            server._db_anchor.lock().unwrap().query_row("SELECT count(*) FROM chat_sessions", [], |r| r.get(0)).unwrap()
        };
        let created_of = |out: &Value| -> Value {
            assert_ne!(out["isError"], true, "{out}");
            serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap()
        };

        // A model and an effort: the chat's own picks from its first turn.
        let out = run(json!({"title":"Picked","task":"do it","provider":"claude","model":"claude-sonnet-5-5","effort":"medium"})).await.unwrap();
        let created = created_of(&out);
        assert_eq!(created["model"], "claude-sonnet-5-5", "{created}");
        assert_eq!(created["effort"], "medium", "{created}");
        let picks = &created["status"]["picks"];
        assert_eq!(picks["model"], "claude-sonnet-5-5", "{created}");
        assert_eq!(picks["effort"], "medium", "{created}");
        assert_eq!((&picks["modelIsChatsOwn"], &picks["effortIsChatsOwn"]), (&json!(true), &json!(true)), "{created}");
        assert_eq!(delivered.lock().unwrap().last().unwrap().as_deref(), Some("claude-sonnet-5-5"));
        // What the first turn reads: the chat's stored picks, then the message's.
        let child = created["sessionId"].as_str().unwrap();
        let (stored_model, stored_effort) = crate::chat::session_picks::stored(&server._db_anchor.lock().unwrap(), child).unwrap();
        let mut turn = json!({"type":"message","content":"do it"});
        crate::chat::session_picks::apply_to_turn(&mut turn, stored_model, stored_effort);
        assert_eq!((turn["model"].as_str(), turn["effort"].as_str()), (Some("claude-sonnet-5-5"), Some("medium")));

        // Effort alone, a model with a `[1m]` context choice, and no pick at all.
        let created = created_of(&run(json!({"title":"Effort only","task":"do it","provider":"claude","effort":"low"})).await.unwrap());
        let picks = &created["status"]["picks"];
        assert_eq!((&picks["effort"], &picks["effortIsChatsOwn"], &picks["modelIsChatsOwn"]), (&json!("low"), &json!(true), &json!(false)), "{created}");
        let created = created_of(&run(json!({"title":"Long context","task":"do it","provider":"claude","model":"claude-sonnet-5-5[1m]"})).await.unwrap());
        assert_eq!(created["status"]["picks"]["model"], "claude-sonnet-5-5[1m]", "{created}");
        let created = created_of(&run(json!({"title":"Plain","task":"do it","provider":"claude"})).await.unwrap());
        let picks = &created["status"]["picks"];
        assert_eq!((&picks["modelIsChatsOwn"], &picks["effortIsChatsOwn"]), (&json!(false), &json!(false)), "{created}");
        assert_eq!(delivered.lock().unwrap().last().unwrap(), &None);
        let child = created["sessionId"].as_str().unwrap();
        assert_eq!(crate::chat::session_picks::stored(&server._db_anchor.lock().unwrap(), child).unwrap(), (None, None));

        // Refused, with nothing created and nothing delivered.
        let (before_chats, before_delivered) = (chats(), delivered.lock().unwrap().len());
        for (args, expect) in [
            (json!({"title":"Bad","task":"x","provider":"claude","model":"claude-nonexistent-9"}), "not a Claude model"),
            (json!({"title":"Bad","task":"x","provider":"claude","model":"gpt-5"}), "not a Claude model"),
            (json!({"title":"Bad","task":"x","provider":"claude","effort":"extra"}), "`effort` must be one of"),
            (json!({"title":"Bad","task":"x","provider":"antigravity","model":"claude-sonnet-5-5"}), "Claude and Codex chats only"),
        ] {
            let err = run(args.clone()).await.unwrap_err();
            assert!(err.1.contains(expect), "{args}: {}", err.1);
        }
        assert_eq!((chats(), delivered.lock().unwrap().len()), (before_chats, before_delivered));
    }

    /// ppm/67: `create_session { provider: "antigravity" }` made a chat with no provider rows, which the opener runs on Claude,
    /// and `session_status` answered "claude" for any chat that was not Codex.
    #[tokio::test]
    async fn create_session_records_the_chosen_provider_and_status_reports_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        let server = crate::test_server(&home);
        let caller_id = "22222222-2222-4222-8222-222222222222";
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)", [proj.to_str().unwrap()]).unwrap();
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'demo','Parent','2026-12-01T00:00:00.000Z')", [caller_id]).unwrap();
            db.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?,'acceptEdits')", [caller_id]).unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({"session_collab": {"askBeforeCreate": false}}).to_string()],
            )
            .unwrap();
        }
        let allow_providers = |p: &str| matches!(p, "claude" | "codex" | "antigravity");
        for provider in ["antigravity", "codex", "claude"] {
            let out = call_with_deliver(
                server.clone(),
                "demo".into(),
                caller_id.into(),
                json!({"title": format!("{provider} chat"), "task": "do it", "provider": provider}),
                allow_providers,
                |_, _, _, _, _, _, _, _| async { Ok(()) },
            )
            .await
            .unwrap();
            assert_ne!(out["isError"], true, "{out}");
            let created: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(created["providerId"], provider, "{created}");
            assert_eq!(created["status"]["providerId"], provider, "{created}");
            let child = created["sessionId"].as_str().unwrap();
            let db = server._db_anchor.lock().unwrap();
            let count = |table: &str| -> i64 {
                db.query_row(&format!("SELECT count(*) FROM {table} WHERE id=?"), [child], |r| r.get(0)).unwrap()
            };
            assert_eq!(count("antigravity_sessions"), (provider == "antigravity") as i64, "{provider}");
            assert_eq!(count("codex_sessions"), (provider == "codex") as i64, "{provider}");
            assert_eq!(count("other_chat_providers"), (provider == "antigravity") as i64, "{provider}");
            assert_eq!(crate::basic::sessions::row_provider(&db, child), provider);
            drop(db);
            // `session_status` on its own (the path the manager used) reports the same.
            let status = super::super::status(server.clone(), "demo".into(), caller_id.into(), json!({"session_ids":[child]}), false).await.unwrap();
            let status: Value = serde_json::from_str(status["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(status["sessions"][0]["providerId"], provider, "{status}");
        }
    }

    /// ppm/76: TS `nameInProvider` gives a Codex child's title to codex itself (`provider.setThreadName`, `thread/name/set`
    /// on the app-server holding the thread). A fake app-server records what it is asked.
    #[cfg(unix)] // the fake app-server is a shell script
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn create_session_names_a_codex_thread_with_thread_name_set() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        let cli_dir = dir.path().join("cli");
        for d in [&home, &proj, &cli_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        let cli = cli_dir.join("fake-codex.py");
        crate::test_fakes::write_fake(&cli, &include_str!("../../../tests/e2e/fixtures/name-thread-fake-codex.py"));
        crate::chat::socket::set_test_cli(&proj, cli.as_os_str());
        let server = crate::test_server(&home);
        let caller_id = "33333333-3333-4333-8333-333333333333";
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)", [proj.to_str().unwrap()]).unwrap();
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'demo','Parent','2026-12-01T00:00:00.000Z')", [caller_id]).unwrap();
            db.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?,'acceptEdits')", [caller_id]).unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({"session_collab": {"askBeforeCreate": false}}).to_string()],
            )
            .unwrap();
        }
        // HOLD keeps the child's turn open, so its app-server is live when the name is sent.
        let out = call_with_deliver(
            server.clone(),
            "demo".into(),
            caller_id.into(),
            json!({"title": "Codex worker", "task": "HOLD", "provider": "codex"}),
            |p: &str| p == "codex",
            |s, project, child, delivery, sender, body, mode, model| async move {
                crate::chat::socket::deliver_collab(s, project, child, &delivery, &sender, body, &mode, model.as_deref()).await.map(|_| ())
            },
        )
        .await
        .unwrap();
        assert_ne!(out["isError"], true, "{out}");
        let created: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
        let child = created["sessionId"].as_str().unwrap().to_owned();
        let names = cli_dir.join("names.jsonl");
        let mut asked = Vec::new();
        for _ in 0..300 {
            asked = std::fs::read_to_string(&names).unwrap_or_default().lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect();
            if !asked.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let requests = std::fs::read_to_string(cli_dir.join("requests.log")).unwrap_or_default();
        assert_eq!(asked.len(), 1, "codex is asked to name the thread once; it was asked {requests:?}");
        assert_eq!(asked[0]["name"], "Codex worker", "{asked:?}");
        let thread = asked[0]["threadId"].as_str().unwrap();
        assert!(!thread.is_empty(), "{asked:?}");
        // The thread the title names is the chat the creator was told about.
        let db = server._db_anchor.lock().unwrap();
        let held: Option<String> = db.query_row("SELECT thread_id FROM codex_sessions WHERE id=?", [&child], |r| r.get(0)).ok();
        assert!(held.as_deref().is_none_or(|t| t == thread), "child {child} holds {held:?}, codex named {thread}");
        drop(db);
        let _ = server.chats.cancel_by("demo", &child, "ppm");
    }

    /// ppm/82: RS opens a Codex app-server per turn, so a name that reaches a chat between turns (its turn was short and
    /// ended first) used to be lost with one WARN. It is kept in the chat and sent at the start of the next turn, after
    /// `thread/resume`.
    #[cfg(unix)] // the fake app-server is a shell script
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_name_given_between_turns_reaches_codex_when_the_next_turn_starts() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        let cli_dir = dir.path().join("cli");
        for d in [&home, &proj, &cli_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        let cli = cli_dir.join("fake-codex.py");
        crate::test_fakes::write_fake(&cli, &include_str!("../../../tests/e2e/fixtures/name-thread-fake-codex.py"));
        crate::chat::socket::set_test_cli(&proj, cli.as_os_str());
        let server = crate::test_server(&home);
        let caller_id = "44444444-4444-4444-8444-444444444444";
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)", [proj.to_str().unwrap()]).unwrap();
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'demo','Parent','2026-12-01T00:00:00.000Z')", [caller_id]).unwrap();
            db.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?,'acceptEdits')", [caller_id]).unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({"session_collab": {"askBeforeCreate": false}}).to_string()],
            )
            .unwrap();
        }
        // No HOLD: the child's turn completes at once.
        let out = call_with_deliver(
            server.clone(),
            "demo".into(),
            caller_id.into(),
            json!({"title": "Quick worker", "task": "quick", "provider": "codex"}),
            |p: &str| p == "codex",
            |s, project, child, delivery, sender, body, mode, model| async move {
                crate::chat::socket::deliver_collab(s, project, child, &delivery, &sender, body, &mode, model.as_deref()).await.map(|_| ())
            },
        )
        .await
        .unwrap();
        assert_ne!(out["isError"], true, "{out}");
        let created: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
        let child = created["sessionId"].as_str().unwrap().to_owned();
        // Wait for the turn to end: its app-server is closed, nothing holds the thread.
        for _ in 0..200 {
            let turns = std::fs::read_to_string(cli_dir.join("requests.log")).unwrap_or_default().matches("turn/start").count();
            let idle = server.chats.running(Some("demo")).is_empty();
            if turns >= 1 && idle {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let named = server.chats.name_codex_thread("demo", &child, "Late name");
        assert_ne!(named, crate::chat::socket::Named::No, "the chat is live, so something carries the name");
        // The next turn names the thread before it starts.
        crate::chat::socket::deliver_collab(server.clone(), "demo".into(), child.clone(), "second-delivery", caller_id, "again".into(), "acceptEdits", None)
            .await
            .unwrap();
        let names = cli_dir.join("names.jsonl");
        let mut asked: Vec<Value> = Vec::new();
        let mut requests = String::new();
        // Until the name was asked for and the turn it belongs to has started: the name is logged before that turn's
        // `turn/start`, and under a loaded test run reading the log as soon as the name appeared found only the first
        // turn's `turn/start`, which made the order below look wrong.
        let started_after_name = |log: &str| {
            let lines: Vec<&str> = log.lines().collect();
            lines.iter().rposition(|l| *l == "thread/name/set").is_some_and(|n| lines[n..].contains(&"turn/start"))
        };
        for _ in 0..200 {
            asked = std::fs::read_to_string(&names).unwrap_or_default().lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect();
            requests = std::fs::read_to_string(cli_dir.join("requests.log")).unwrap_or_default();
            if asked.iter().any(|a| a["name"] == "Late name") && started_after_name(&requests) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(asked.iter().filter(|a| a["name"] == "Late name").count(), 1, "named once, by the next turn; asked {asked:?}, requests {requests:?}");
        // Before `turn/start` of that turn, right after the thread was resumed.
        let lines: Vec<&str> = requests.lines().collect();
        let name_at = lines.iter().rposition(|l| *l == "thread/name/set").expect("a naming request");
        let resume_at = lines.iter().rposition(|l| *l == "thread/resume").expect("the next turn resumes the thread");
        let start_at = lines.iter().rposition(|l| *l == "turn/start").expect("the next turn starts");
        assert!(resume_at < name_at && name_at < start_at, "name goes after thread/resume and before turn/start: {lines:?}");
        let _ = server.chats.cancel_by("demo", &child, "ppm");
    }

    /// ppm/232: a Codex chat whose first turn its account would refuse is not made at all: no row, no spawn link, no
    /// budget, nothing delivered — so a retry cannot leave an empty chat behind.
    #[tokio::test]
    async fn create_session_for_codex_is_refused_before_anything_is_made_when_the_account_is_held_back() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        let server = crate::test_server(&home);
        let caller_id = "33333333-3333-4333-8333-333333333333";
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)", [proj.to_str().unwrap()]).unwrap();
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'demo','Parent','2026-12-01T00:00:00.000Z')", [caller_id]).unwrap();
            db.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?,'acceptEdits')", [caller_id]).unwrap();
            db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)", [json!({"session_collab": {"askBeforeCreate": false}}).to_string()]).unwrap();
        }
        // Monday 2026-12-07 10:00Z, a week that resets 2026-12-14: 30% used against a 20% cap.
        server.account_codex.set_clock(1_796_637_600_000);
        crate::accounts::seed_codex_guarded(&server, "c0", std::path::Path::new("/homes/c0"), true);
        let weekly = |used: f64| json!({"sevenDay":used,"weekly":{"utilization":used,"windowHours":168.0,"resetsAt":"2026-12-14T00:00:00Z"}});
        server.account_codex.set_quota("c0", weekly(0.3));
        let delivered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = delivered.clone();
        let out = call_with_deliver(
            server.clone(),
            "demo".into(),
            caller_id.into(),
            json!({"title": "review", "task": "review it", "provider": "codex"}),
            |p: &str| matches!(p, "claude" | "codex"),
            move |_, _, _, _, _, _, _, _| {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                async { Ok(()) }
            },
        )
        .await
        .unwrap();
        assert_eq!(out["isError"], true, "{out}");
        let text = out["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("The session was not created: the Codex account refused it. Daily guard reached"), "{text}");
        {
            let db = server._db_anchor.lock().unwrap();
            let count = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap() };
            assert_eq!(count("SELECT count(*) FROM chat_sessions"), 1, "only the parent");
            assert_eq!(count("SELECT count(*) FROM codex_sessions"), 0);
            assert_eq!(count("SELECT count(*) FROM chat_spawns"), 0);
            assert_eq!(count("SELECT count(*) FROM collab_budget"), 0);
        }
        assert!(!delivered.load(std::sync::atomic::Ordering::SeqCst));
        // A retry under the cap makes exactly one chat.
        server.account_codex.set_quota("c0", weekly(0.1));
        let out = call_with_deliver(
            server.clone(),
            "demo".into(),
            caller_id.into(),
            json!({"title": "review", "task": "review it", "provider": "codex"}),
            |p: &str| matches!(p, "claude" | "codex"),
            |_, _, _, _, _, _, _, _| async { Ok(()) },
        )
        .await
        .unwrap();
        assert_ne!(out["isError"], true, "{out}");
        let db = server._db_anchor.lock().unwrap();
        assert_eq!(db.query_row::<i64, _, _>("SELECT count(*) FROM codex_sessions", [], |r| r.get(0)).unwrap(), 1);
    }
}

#[cfg(test)]
#[path = "create_kind_tests.rs"]
mod kind_tests;

#[cfg(test)]
#[path = "create_approval_tests.rs"]
mod approval_tests;
