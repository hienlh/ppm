//! `ppm_task_create` on the `ppm-sessions` MCP endpoint (`ppm-task-write-tools.ts`, `ppm-task-tool-caller.ts`,
//! `ppm-task-chat-scope.ts`).
//!
//! Derives actor identity and turn provenance strictly from the server-bound session token and live
//! `Chats::turn_origin` (never from tool arguments), re-validates tool availability, design/extension
//! exclusion, and current target-project manager identity from successful reads inside the
//! `BEGIN IMMEDIATE` creation transaction (failing closed on any DB error), commits the task + history
//! row first, and emits `TaskCreatedEvent` only after `tx.commit()` succeeds.
use super::{list, store, write};
use crate::{
    api,
    assistant::{
        full_mode::TurnOrigin,
        sessions::PROJECT as ASSISTANT_PROJECT,
        telegram::tasks_deck::format_task_ref,
    },
    mcp_http::text_result,
    Server,
};
use axum::http::StatusCode;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};

pub(crate) const PPM_TASK_CREATE_TOOL: &str = "ppm_task_create";
const MAX_LABEL: usize = 200;
const MAX_REASON: usize = 500;

enum Resolve<T> {
    Ok(T),
    Refuse(String),
}

/// Whether `ppm-sessions` should be attached to a project chat for `ppm_task_create` (`ppmTasksAttachFor`).
/// Fails closed (`false`, not attached) on any read error.
pub(crate) fn attach_for(
    db: &Connection,
    ai: &Value,
    project: &str,
    design: bool,
    bound: bool,
) -> bool {
    if design || bound || project == ASSISTANT_PROJECT || ai["ppm_tools"][PPM_TASK_CREATE_TOOL] == false {
        return false;
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects p JOIN task_projects t ON t.project_key=p.path WHERE p.name=? AND t.enabled=1)",
        [project],
        |r| r.get(0),
    )
    .unwrap_or(false)
}

fn push_unique(out: &mut Vec<String>, val: String) {
    if !val.is_empty() && !out.iter().any(|x| x == &val) {
        out.push(val);
    }
}

fn resolve_live_id(db: &Connection, id: &str) -> rusqlite::Result<String> {
    for (table, column) in crate::basic::sessions::PROVIDER_ID_MAPS {
        if let Some(mapped) = db
            .query_row(
                &format!("SELECT {column} FROM {table} WHERE id=?1 AND {column} IS NOT NULL"),
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            return Ok(mapped);
        }
    }
    Ok(id.to_owned())
}

fn session_aliases(db: &Connection, session: &str, canonical: &str) -> rusqlite::Result<Vec<String>> {
    let mut out = Vec::with_capacity(4);
    push_unique(&mut out, session.to_owned());
    push_unique(&mut out, canonical.to_owned());
    let seeds = out.clone();
    for seed in &seeds {
        push_unique(&mut out, resolve_live_id(db, seed)?);
        for (table, column) in crate::basic::sessions::PROVIDER_ID_MAPS {
            if let Some(row_id) = db
                .query_row(
                    &format!("SELECT id FROM {table} WHERE {column}=?1"),
                    [seed],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                push_unique(&mut out, row_id);
            }
        }
    }
    Ok(out)
}

fn is_extension_bound(db: &Connection, aliases: &[String]) -> rusqlite::Result<bool> {
    for alias in aliases {
        let hit: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM extension_sessions WHERE id=?1)",
            [alias],
            |r| r.get(0),
        )?;
        if hit {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_design_session(db: &Connection, aliases: &[String]) -> rusqlite::Result<bool> {
    for alias in aliases {
        let hit: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?1)",
            [alias],
            |r| r.get(0),
        )?;
        if hit {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Checks whether a session (or any of its provider aliases) is bound to an extension, failing closed on DB error.
pub(crate) fn is_extension_bound_for(
    db: &Connection,
    session: &str,
    canonical: &str,
) -> rusqlite::Result<bool> {
    let aliases = session_aliases(db, session, canonical)?;
    is_extension_bound(db, &aliases)
}

/// Why `ppm_task_create` is unavailable for this chat, or `Ok(None)` when allowed (`ppmTaskToolOffReason`).
/// Propagates every DB error so callers fail closed rather than permitting a restricted chat.
pub(crate) fn off_reason(
    db: &Connection,
    ai: &Value,
    project: &str,
    session: &str,
    canonical: &str,
    is_assistant: bool,
) -> rusqlite::Result<Option<String>> {
    if ai["ppm_tools"][PPM_TASK_CREATE_TOOL] == false {
        return Ok(Some(format!(
            "The user turned off {PPM_TASK_CREATE_TOOL} in PPM's settings (Settings → Tools), so it did nothing."
        )));
    }
    if is_assistant {
        let any_enabled: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_projects WHERE enabled=1)",
            [],
            |r| r.get(0),
        )?;
        return Ok(if any_enabled {
            None
        } else {
            Some(format!(
                "{PPM_TASK_CREATE_TOOL} did nothing: no project has Tasks switched on in PPM."
            ))
        });
    }
    let aliases = session_aliases(db, session, canonical)?;
    if is_extension_bound(db, &aliases)? || is_design_session(db, &aliases)? {
        return Ok(Some(format!("{PPM_TASK_CREATE_TOOL} is not available in this chat.")));
    }
    let project_key: Option<String> = db
        .query_row("SELECT path FROM projects WHERE name=?", [project], |r| r.get(0))
        .optional()?;
    let Some(project_key) = project_key else {
        return Ok(Some(format!("{PPM_TASK_CREATE_TOOL} did nothing: this chat has no project.")));
    };
    let enabled: bool = db.query_row(
        "SELECT coalesce((SELECT enabled FROM task_projects WHERE project_key=?),0)",
        [&project_key],
        |r| r.get(0),
    )?;
    if !enabled {
        return Ok(Some(format!(
            "{PPM_TASK_CREATE_TOOL} did nothing: Tasks is switched off for this chat's project in PPM."
        )));
    }
    Ok(None)
}

fn read_ai_settings_strict(db: &Connection) -> Result<Value, api::Failure> {
    let raw: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
        .optional()?;
    let ai: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
    if !ai.is_object() {
        return Err(api::Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Invalid ai settings".into(),
        ));
    }
    Ok(ai)
}

fn list_enabled_projects_strict(db: &Connection) -> rusqlite::Result<Vec<store::TaskProjectInfo>> {
    let mut stmt = db.prepare(
        "SELECT tp.project_key, tp.project_path, p.name
         FROM task_projects tp
         LEFT JOIN projects p ON p.path = tp.project_key
         WHERE tp.enabled = 1",
    )?;
    let mut out: Vec<store::TaskProjectInfo> = stmt
        .query_map([], |r| {
            let key: String = r.get(0)?;
            let path: String = r.get(1)?;
            let registered: Option<String> = r.get(2)?;
            let name = registered
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| {
                    std::path::Path::new(&path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&path)
                        .to_owned()
                });
            Ok(store::TaskProjectInfo { project_key: key, project_path: path, name })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

fn list_statuses_strict(db: &Connection, project_key: &str) -> rusqlite::Result<Vec<store::TaskStatusInfo>> {
    let mut stmt = db.prepare(
        "SELECT id, name, base_group, closed_as, position
         FROM task_statuses
         WHERE project_key = ?
         ORDER BY position, name",
    )?;
    let out = stmt
        .query_map([project_key], |r| {
            Ok(store::TaskStatusInfo {
                id: r.get(0)?,
                name: r.get(1)?,
                base_group: r.get(2)?,
                closed_as: r.get(3)?,
                position: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>();
    out
}

fn current_target_manager(
    db: &Connection,
    project_key: &str,
    aliases: &[String],
) -> rusqlite::Result<(bool, bool)> {
    let manager_sid: Option<String> = db
        .query_row(
            "SELECT session_id FROM manager_chats WHERE project_key=?",
            [project_key],
            |r| r.get(0),
        )
        .optional()?;
    let Some(mgr_sid) = manager_sid else {
        return Ok((false, false));
    };
    let mgr_live = resolve_live_id(db, &mgr_sid)?;
    let is_mgr = aliases.iter().any(|a| a == &mgr_sid || a == &mgr_live);
    Ok((true, is_mgr))
}

fn session_title_strict(db: &Connection, aliases: &[String]) -> rusqlite::Result<Option<String>> {
    for alias in aliases {
        if let Some(title) = db
            .query_row(
                "SELECT coalesce(nullif((SELECT title FROM session_titles WHERE session_id=s.id),''), s.title)
                 FROM chat_sessions s
                 LEFT JOIN codex_sessions c ON c.id = s.id
                 WHERE s.id = ?1 OR c.thread_id = ?1
                 LIMIT 1",
                [alias],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                return Ok(Some(trimmed.to_owned()));
            }
        }
    }
    Ok(None)
}

fn clean_inline(text: &str, max: usize) -> String {
    let neutral = crate::schedules::neutralize_ppm_tags(text);
    let collapsed: String = neutral.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(max).collect()
}

fn ask_whom(has_manager: bool) -> &'static str {
    if has_manager {
        "Ask the project's manager chat to do it (send_to_session to the chat that handed you this task)."
    } else {
        "This project has no manager chat: tell the user, who can do it in PPM."
    }
}

fn enabled_list_text(enabled: &[store::TaskProjectInfo]) -> String {
    if enabled.is_empty() {
        "none".into()
    } else {
        enabled.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
    }
}

fn resolve_target_project(
    db: &Connection,
    is_assistant: bool,
    own_project: &str,
    named: Option<&str>,
) -> rusqlite::Result<Resolve<(String, String)>> {
    let enabled = list_enabled_projects_strict(db)?;
    let named = named.map(str::trim).filter(|s| !s.is_empty());
    if is_assistant {
        let Some(name) = named else {
            return Ok(Resolve::Refuse(format!(
                "Name the project: pass `project`. Projects with Tasks on: {}.",
                enabled_list_text(&enabled)
            )));
        };
        let registered: Option<(String, String)> = db
            .query_row(
                "SELECT name, path FROM projects WHERE lower(name)=lower(?)",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((reg_name, reg_path)) = registered else {
            return Ok(Resolve::Refuse(format!(
                "No project named \"{}\" in PPM. Projects with Tasks on: {}.",
                clean_inline(name, 100),
                enabled_list_text(&enabled)
            )));
        };
        if !enabled.iter().any(|p| p.project_key == reg_path) {
            return Ok(Resolve::Refuse(format!(
                "Tasks is switched off for {reg_name} in PPM. Projects with Tasks on: {}.",
                enabled_list_text(&enabled)
            )));
        }
        return Ok(Resolve::Ok((reg_name, reg_path)));
    }
    if let Some(name) = named {
        if !name.eq_ignore_ascii_case(own_project) {
            return Ok(Resolve::Refuse(format!(
                "This chat can only access tasks in {own_project}, not \"{}\".",
                clean_inline(name, 100)
            )));
        }
    }
    let path: Option<String> = db
        .query_row("SELECT path FROM projects WHERE name=?", [own_project], |r| r.get(0))
        .optional()?;
    let Some(project_key) = path else {
        return Ok(Resolve::Refuse("This chat has no project.".into()));
    };
    if !enabled.iter().any(|p| p.project_key == project_key) {
        return Ok(Resolve::Refuse(format!(
            "Tasks is switched off for {own_project} in PPM."
        )));
    }
    Ok(Resolve::Ok((own_project.to_owned(), project_key)))
}

fn resolve_status(
    db: &Connection,
    project_key: &str,
    raw: &Value,
) -> rusqlite::Result<Resolve<(String, String)>> {
    let Some(s) = raw.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Resolve::Refuse(
            "status must be a status name or id of the project.".into(),
        ));
    };
    let statuses = list_statuses_strict(db, project_key)?;
    let hit = statuses
        .iter()
        .find(|st| st.id == s)
        .or_else(|| statuses.iter().find(|st| st.name.eq_ignore_ascii_case(s)));
    Ok(match hit {
        Some(st) => Resolve::Ok((st.id.clone(), st.base_group.clone())),
        None => {
            let names = statuses
                .iter()
                .map(|st| clean_inline(&st.name, 60))
                .collect::<Vec<_>>()
                .join(", ");
            Resolve::Refuse(format!(
                "No status \"{}\" in this project. Its statuses: {names}.",
                clean_inline(s, 60)
            ))
        }
    })
}

fn resolve_member(
    db: &Connection,
    project_key: &str,
    raw: &Value,
) -> rusqlite::Result<Resolve<Value>> {
    if raw.is_null() {
        return Ok(Resolve::Ok(Value::Null));
    }
    let Some(s) = raw.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Resolve::Refuse(
            "A member is named by name or id, `me` for the user, or null.".into(),
        ));
    };
    if s.eq_ignore_ascii_case("me") || s.eq_ignore_ascii_case("you") {
        return Ok(Resolve::Ok(json!("me")));
    }
    let mut stmt = db.prepare(
        "SELECT id, name FROM task_members WHERE project_key=? AND archived_at IS NULL ORDER BY position, name",
    )?;
    let members: Vec<(String, String)> = stmt
        .query_map([project_key], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some((id, _)) = members
        .iter()
        .find(|(id, _)| id == s)
        .or_else(|| members.iter().find(|(_, name)| name.eq_ignore_ascii_case(s)))
    {
        return Ok(Resolve::Ok(json!(id)));
    }
    let names = if members.is_empty() {
        "none".to_owned()
    } else {
        members
            .iter()
            .map(|(_, n)| clean_inline(n, 100))
            .collect::<Vec<_>>()
            .join(", ")
    };
    Ok(Resolve::Refuse(format!(
        "No member \"{}\" in this project. Members: {names} (add one with ppm_task_project_update).",
        clean_inline(s, 100)
    )))
}

fn resolve_parent(
    db: &Connection,
    project_key: &str,
    project_name: &str,
    raw: &Value,
) -> rusqlite::Result<Resolve<Value>> {
    if raw.is_null() {
        return Ok(Resolve::Ok(Value::Null));
    }
    let Some(text) = raw.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Resolve::Refuse("Name the task: project/123, #123 or its id.".into()));
    };
    if uuid::Uuid::parse_str(text).is_ok() {
        let found: Option<String> = db
            .query_row(
                "SELECT id FROM tasks WHERE id=? AND project_key=? AND deleted_at IS NULL",
                rusqlite::params![text, project_key],
                |r| r.get(0),
            )
            .optional()?;
        return Ok(match found {
            Some(id) => Resolve::Ok(json!(id)),
            None => Resolve::Refuse(format!("No task {text} in {project_name}.")),
        });
    }
    let num_str = if let Some((proj, num)) = text.split_once('/') {
        if !proj.eq_ignore_ascii_case(project_name) {
            return Ok(Resolve::Refuse(format!("No task {text} in {project_name}.")));
        }
        num
    } else {
        text.strip_prefix('#').unwrap_or(text)
    };
    let Ok(number) = num_str.parse::<i64>() else {
        return Ok(Resolve::Refuse(format!(
            "\"{}\" is not a task reference: use project/123, #123 or the task's id.",
            clean_inline(text, 80)
        )));
    };
    let found: Option<String> = db
        .query_row(
            "SELECT id FROM tasks WHERE project_key=? AND number=? AND deleted_at IS NULL",
            rusqlite::params![project_key, number],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match found {
        Some(id) => Resolve::Ok(json!(id)),
        None => Resolve::Refuse(format!("No task {text} in {project_name}.")),
    })
}

/// Handles `tools/call` for `ppm_task_create` on `/api/sessions-mcp`.
/// Enforces tool availability, design/extension exclusion, and current target-project manager identity
/// strictly from fresh, successful reads inside the `BEGIN IMMEDIATE` creation transaction.
pub(crate) async fn call(
    s: Server,
    project: String,
    session: String,
    args: Value,
) -> Result<Value, api::Failure> {
    let is_assistant = project == ASSISTANT_PROJECT;
    let canonical = if is_assistant {
        s.chats.assistant_canonical(&session)
    } else {
        s.chats.canonical_of(&session)
    };
    let turn_origin = if is_assistant {
        s.chats
            .turn_origin(ASSISTANT_PROJECT, &session)
            .or_else(|| s.chats.turn_origin(ASSISTANT_PROJECT, &canonical))
    } else {
        None
    };
    let unattended = is_assistant && turn_origin == Some(TurnOrigin::Watch);
    let via: &'static str = if is_assistant && !unattended && turn_origin == Some(TurnOrigin::Telegram) {
        "telegram"
    } else {
        "tool"
    };
    let a = match args {
        Value::Object(map) => map,
        Value::Null => Map::new(),
        _ => return Ok(text_result("Arguments must be a JSON object.", true)),
    };
    let chats = s.chats.clone();
    let events = s.events.clone();
    let now = jiff::Timestamp::now().as_millisecond();

    api::db(s, move |db| {
        #[cfg(test)]
        tx_barrier::pause_before_begin(&session);
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        // 1. Re-enforce tool availability, design/extension exclusion, and Tasks switch inside tx.
        let ai = read_ai_settings_strict(&tx)?;
        if let Some(reason) = off_reason(&tx, &ai, &project, &session, &canonical, is_assistant)? {
            return Ok(text_result(&reason, true));
        }

        let (project_name, project_key) = match resolve_target_project(
            &tx,
            is_assistant,
            &project,
            a.get("project").and_then(Value::as_str),
        )? {
            Resolve::Ok(pair) => pair,
            Resolve::Refuse(msg) => return Ok(text_result(&msg, true)),
        };

        let Some(title) = a.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(text_result("A task needs a title.", true));
        };

        let mut body = Map::new();
        body.insert("title".into(), json!(title));
        for (src, dst) in [
            ("type", "type"),
            ("urgency", "urgency"),
            ("importance", "importance"),
            ("why", "why"),
            ("next_step", "nextStep"),
            ("notes", "notes"),
            ("due_date", "dueDate"),
            ("tags", "tags"),
            ("fields", "fields"),
            ("snoozed_until", "snoozedUntil"),
            ("snooze_until_change", "snoozeUntilChange"),
            ("links", "links"),
            ("decision", "decision"),
        ] {
            if let Some(v) = a.get(src) {
                body.insert(dst.into(), v.clone());
            }
        }

        let mut resolved_status_group: Option<String> = None;
        if let Some(raw_status) = a.get("status") {
            match resolve_status(&tx, &project_key, raw_status)? {
                Resolve::Ok((status_id, group)) => {
                    body.insert("statusId".into(), json!(status_id));
                    resolved_status_group = Some(group);
                }
                Resolve::Refuse(msg) => return Ok(text_result(&msg, true)),
            }
        }
        if let Some(raw_assignee) = a.get("assignee") {
            match resolve_member(&tx, &project_key, raw_assignee)? {
                Resolve::Ok(v) => {
                    body.insert("assigneeMemberId".into(), v);
                }
                Resolve::Refuse(msg) => return Ok(text_result(&msg, true)),
            }
        }
        if let Some(raw_waiting) = a.get("waiting_on") {
            match resolve_member(&tx, &project_key, raw_waiting)? {
                Resolve::Ok(v) => {
                    body.insert("waitingOnMemberId".into(), v);
                }
                Resolve::Refuse(msg) => return Ok(text_result(&msg, true)),
            }
        }
        if let Some(raw_parent) = a.get("parent") {
            match resolve_parent(&tx, &project_key, &project_name, raw_parent)? {
                Resolve::Ok(v) => {
                    body.insert("parentId".into(), v);
                }
                Resolve::Refuse(msg) => return Ok(text_result(&msg, true)),
            }
        }
        let mut working_session: Option<String> = None;
        if let Some(raw_working) = a.get("working_session") {
            if raw_working.is_null() {
                body.insert("workingSessionId".into(), Value::Null);
            } else if let Some(w) = raw_working.as_str() {
                if w == "self" {
                    if is_assistant {
                        return Ok(text_result(
                            "A PPM Assistant session cannot be a task's working session.",
                            true,
                        ));
                    }
                    body.insert("workingSessionId".into(), json!(canonical));
                    working_session = Some(canonical.clone());
                } else {
                    body.insert("workingSessionId".into(), json!(w));
                    if !w.trim().is_empty() {
                        working_session = Some(w.to_owned());
                    }
                }
            } else {
                body.insert("workingSessionId".into(), raw_working.clone());
            }
        }

        let reason = match a.get("reason") {
            None | Some(Value::Null) => None,
            Some(Value::String(r)) => {
                let t = r.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.chars().take(MAX_REASON).collect::<String>())
                }
            }
            Some(_) => return Ok(text_result("reason must be text.", true)),
        };

        // 2. Resolve current target-project manager identity strictly inside tx (never from preflight).
        let aliases = if is_assistant {
            Vec::new()
        } else {
            session_aliases(&tx, &session, &canonical)?
        };
        let (has_manager, caller_is_manager) = if is_assistant {
            let has: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)",
                [&project_key],
                |r| r.get(0),
            )?;
            (has, false)
        } else {
            current_target_manager(&tx, &project_key, &aliases)?
        };
        let actor_kind: &'static str = if is_assistant {
            "assistant"
        } else if caller_is_manager {
            "manager"
        } else {
            "chat"
        };
        if actor_kind == "chat" {
            if let Some(w) = working_session.as_deref() {
                if !aliases.iter().any(|a| a == w) {
                    return Ok(text_result(
                        &format!(
                            "This chat may not hand a task to another chat (working_session): only the project's manager chat does. {}",
                            ask_whom(has_manager)
                        ),
                        true,
                    ));
                }
            }
            if resolved_status_group.as_deref() == Some("closed") {
                return Ok(text_result(
                    &format!("This chat may not create a task already closed. {}", ask_whom(has_manager)),
                    true,
                ));
            }
        }

        let actor_label: String = match actor_kind {
            "assistant" => "Assistant".into(),
            "manager" => format!("Manager {project_name}").chars().take(MAX_LABEL).collect(),
            _ => session_title_strict(&tx, &aliases)?
                .unwrap_or_else(|| format!("Chat {}", canonical.chars().take(8).collect::<String>()))
                .chars()
                .take(MAX_LABEL)
                .collect(),
        };

        let actor = write::WriteActor {
            kind: actor_kind,
            session_id: Some(canonical.as_str()),
            label: &actor_label,
            via,
            unattended,
            reason: reason.as_deref(),
        };

        let (id, history_id) = match write::create_row_with(&tx, &project_key, &Value::Object(body), now, &actor) {
            Ok(pair) => pair,
            Err(api::Failure(StatusCode::BAD_REQUEST, msg)) => {
                return Ok(text_result(&clean_inline(&msg, 2_000), true));
            }
            Err(e) => return Err(e),
        };
        let task = list::one(&tx, &chats, &id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        tx.commit()?;

        // Only broadcast and emit `TaskCreatedEvent` AFTER the SQLite transaction commits.
        let _ = events.send(json!({"type":"tasks:changed","project":project_name,"taskIds":[id]}).to_string());
        store::emit_task_created(store::TaskCreatedEvent {
            task_id: id,
            history_id: Some(history_id),
            actor_kind: actor_kind.to_owned(),
            actor_session_id: Some(canonical),
            via: via.to_owned(),
            unattended,
        });

        let ref_str = format_task_ref(task["number"].as_i64().unwrap_or(0), &project_name);
        let title_shown = clean_inline(task["title"].as_str().unwrap_or(title), 200);
        let rev = task["revision"].as_i64().unwrap_or(1);
        let mut lines = vec![format!("Created: {ref_str} \"{title_shown}\" — now revision {rev}.")];
        if unattended {
            lines.push(
                "This turn was started by PPM, not by the user: the change is marked as made while the user was away and listed on a card the user gets when this turn ends."
                    .into(),
            );
        }
        if is_assistant && has_manager {
            if unattended {
                lines.push(format!(
                    "The {project_name} manager chat reads this change at its next turn. Do not wake it: an unattended turn never does."
                ));
            } else {
                lines.push(format!(
                    "The {project_name} manager chat reads this change at its next turn. Ask the user whether to tell it now (AskUserQuestion, \"Tell the {project_name} manager now?\"); call ppm_task_notify_manager only if they say yes. Never message the manager about it with send_to_session."
                ));
            }
        }
        Ok(text_result(&lines.join("\n"), false))
    })
    .await
}

#[cfg(test)]
mod tx_barrier {
    use std::{
        collections::HashMap,
        sync::{mpsc, Mutex, OnceLock},
        time::Duration,
    };
    use tokio::sync::oneshot;

    struct Slot {
        entered: oneshot::Sender<()>,
        proceed: mpsc::Receiver<()>,
    }

    static SLOTS: OnceLock<Mutex<HashMap<String, Slot>>> = OnceLock::new();

    fn slots() -> &'static Mutex<HashMap<String, Slot>> {
        SLOTS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(super) struct Gate {
        key: String,
        entered: Option<oneshot::Receiver<()>>,
        proceed: Option<mpsc::SyncSender<()>>,
    }

    impl Gate {
        pub(super) fn arm(session: &str) -> Self {
            let (entered_tx, entered_rx) = oneshot::channel();
            let (proceed_tx, proceed_rx) = mpsc::sync_channel(1);
            let prev = slots().lock().unwrap().insert(
                session.to_owned(),
                Slot { entered: entered_tx, proceed: proceed_rx },
            );
            assert!(prev.is_none(), "duplicate tx barrier for session {session}");
            Self {
                key: session.to_owned(),
                entered: Some(entered_rx),
                proceed: Some(proceed_tx),
            }
        }

        /// Blocks until `specs/mcp.rs` preflight has completed and `mcp_create::call` is paused
        /// strictly before `BEGIN IMMEDIATE`.
        pub(super) async fn wait_entered(&mut self) {
            let rx = self.entered.take().expect("wait_entered called once");
            tokio::time::timeout(Duration::from_secs(5), rx)
                .await
                .expect("timed out waiting for mcp_create::call to reach BEGIN IMMEDIATE")
                .expect("tx barrier sender dropped before entering BEGIN IMMEDIATE");
        }

        /// Releases `mcp_create::call` to execute `BEGIN IMMEDIATE`.
        pub(super) fn release(mut self) {
            if let Some(tx) = self.proceed.take() {
                let _ = tx.send(());
            }
        }
    }

    impl Drop for Gate {
        fn drop(&mut self) {
            slots().lock().unwrap().remove(&self.key);
            if let Some(tx) = self.proceed.take() {
                let _ = tx.send(());
            }
        }
    }

    pub(super) fn pause_before_begin(session: &str) {
        let slot = slots().lock().unwrap().remove(session);
        if let Some(slot) = slot {
            let _ = slot.entered.send(());
            let _ = slot.proceed.recv();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        assistant::full_mode::TurnOrigin,
        specs::mcp,
        tasks,
    };
    use axum::{body::{to_bytes, Body}, http::Request, routing::post, Router};
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    async fn post_mcp(app: &Router, token: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri("/api/sessions-mcp")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, val)
    }

    async fn post_http_task(app: &Router, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri("/api/tasks")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, val)
    }

    fn seed_project(server: &Server, name: &str, path: &str, with_manager: bool) {
        let db = store::open_db(server).unwrap();
        db.execute(
            "INSERT INTO projects(name,path,sort_order) VALUES(?,?,0)",
            rusqlite::params![name, path],
        )
        .unwrap();
        db.execute(
            "INSERT INTO task_projects(project_key,project_path,enabled) VALUES(?,?,1)",
            rusqlite::params![path, path],
        )
        .unwrap();
        db.execute(
            "INSERT INTO task_statuses(id,project_key,name,base_group,position) VALUES(?,?, 'To do', 'not_started', 0)",
            rusqlite::params![format!("{name}-todo"), path],
        )
        .unwrap();
        db.execute(
            "INSERT INTO task_statuses(id,project_key,name,base_group,closed_as,position) VALUES(?,?, 'Done', 'closed', 'done', 1)",
            rusqlite::params![format!("{name}-done"), path],
        )
        .unwrap();
        if with_manager {
            db.execute(
                "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,telegram_detail) VALUES(?, ?, ?, 'claude', 'user', 1, 'full')",
                rusqlite::params![path, path, format!("{name}-mgr")],
            )
            .unwrap();
        }
    }

    fn drain_events(rx: &mut broadcast::Receiver<store::TaskCreatedEvent>) -> Vec<store::TaskCreatedEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            out.push(ev);
        }
        out
    }

    fn assert_no_task_history_or_event(
        server: &Server,
        rx: &mut broadcast::Receiver<store::TaskCreatedEvent>,
        actor_sid: &str,
    ) {
        let db = store::open_db(server).unwrap();
        let task_count: i64 = db.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0)).unwrap();
        let hist_count: i64 = db
            .query_row("SELECT COUNT(*) FROM task_history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(task_count, 0, "refused/failed call must not write a task");
        assert_eq!(hist_count, 0, "refused/failed call must not write task_history");
        let events = drain_events(rx);
        assert!(
            !events.iter().any(|e| e.actor_session_id.as_deref() == Some(actor_sid)),
            "refused/failed call must not emit TaskCreatedEvent: {events:?}"
        );
    }

    #[tokio::test]
    async fn assistant_mcp_create_emits_server_trusted_provenance_after_commit() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let alpha_path = server.home.join("alpha").to_string_lossy().into_owned();
        seed_project(&server, "alpha", &alpha_path, true);

        let assistant_sid = "asst-mcp-prov-1";
        let mcp_token = "tok-asst-prov-1";
        server.sessions_tokens.insert_test(mcp_token, ASSISTANT_PROJECT, assistant_sid);

        let mut rx = store::subscribe_task_created();
        let app = tasks::routes()
            .route("/api/sessions-mcp", post(mcp::sessions))
            .with_state(server.clone());

        // 1. tools/list offers ppm_task_create when at least one project has Tasks enabled.
        let (st_list, list_res) = post_mcp(
            &app,
            mcp_token,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
        )
        .await;
        assert_eq!(st_list, StatusCode::OK);
        let names: Vec<&str> = list_res["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"ppm_task_create"), "tools/list missing ppm_task_create: {names:?}");

        // 2. Ordinary PPM HTTP POST /api/tasks -> emits user/ppm with no session.
        let _ = drain_events(&mut rx);
        let (st_http, http_res) = post_http_task(
            &app,
            json!({"project":"alpha","title":"Created in PPM UI","urgency":"today"}),
        )
        .await;
        assert_eq!(st_http, StatusCode::OK, "{http_res}");
        let http_task_id = http_res["data"]["task"]["id"].as_str().unwrap().to_owned();
        let ev_http = drain_events(&mut rx)
            .into_iter()
            .find(|e| e.task_id == http_task_id)
            .expect("HTTP create event");
        assert_eq!(ev_http.actor_kind, "user");
        assert_eq!(ev_http.actor_session_id, None);
        assert_eq!(ev_http.via, "ppm");
        assert!(!ev_http.unattended);

        // 3. Assistant browser turn (TurnOrigin::Ws) -> via=tool, unattended=false.
        server.chats.set_test_origin(ASSISTANT_PROJECT, assistant_sid, Some(TurnOrigin::Ws));
        let _ = drain_events(&mut rx);
        let (_, ws_res) = post_mcp(
            &app,
            mcp_token,
            json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"ppm_task_create","arguments":{"project":"alpha","title":"From browser turn"}}
            }),
        )
        .await;
        assert_ne!(ws_res["result"]["isError"], true, "{ws_res}");
        let ev_ws = drain_events(&mut rx)
            .into_iter()
            .find(|e| e.actor_session_id.as_deref() == Some(assistant_sid))
            .expect("WS create event");
        assert_eq!(ev_ws.actor_kind, "assistant");
        assert_eq!(ev_ws.via, "tool");
        assert!(!ev_ws.unattended);

        // 4. Unattended Assistant turn (TurnOrigin::Watch) -> via=tool, unattended=true.
        server.chats.set_test_origin(ASSISTANT_PROJECT, assistant_sid, Some(TurnOrigin::Watch));
        let _ = drain_events(&mut rx);
        let (_, watch_res) = post_mcp(
            &app,
            mcp_token,
            json!({
                "jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":"ppm_task_create","arguments":{"project":"alpha","title":"From unattended watch"}}
            }),
        )
        .await;
        assert_ne!(watch_res["result"]["isError"], true, "{watch_res}");
        let watch_txt = watch_res["result"]["content"][0]["text"].as_str().unwrap();
        assert!(watch_txt.contains("while the user was away"), "{watch_txt}");
        assert!(watch_txt.contains("Do not wake it"), "{watch_txt}");
        let ev_watch = drain_events(&mut rx)
            .into_iter()
            .find(|e| e.actor_session_id.as_deref() == Some(assistant_sid))
            .expect("Watch create event");
        assert_eq!(ev_watch.actor_kind, "assistant");
        assert_eq!(ev_watch.via, "tool");
        assert!(ev_watch.unattended);

        // 5. Failed ppm_task_create during Telegram turn rolls back and emits NO event.
        server.chats.set_test_origin(ASSISTANT_PROJECT, assistant_sid, Some(TurnOrigin::Telegram));
        let _ = drain_events(&mut rx);
        let (_, bad_res) = post_mcp(
            &app,
            mcp_token,
            json!({
                "jsonrpc":"2.0","id":4,"method":"tools/call",
                "params":{"name":"ppm_task_create","arguments":{"project":"alpha","title":"   "}}
            }),
        )
        .await;
        assert_eq!(bad_res["result"]["isError"], true);
        assert!(
            !drain_events(&mut rx).iter().any(|e| e.actor_session_id.as_deref() == Some(assistant_sid)),
            "failed create must not emit TaskCreatedEvent"
        );

        // 6. Qualifying Telegram Assistant turn -> assistant / telegram / session / history_id, committed in DB!
        let _ = drain_events(&mut rx);
        let (st_tg, tg_res) = post_mcp(
            &app,
            mcp_token,
            json!({
                "jsonrpc":"2.0","id":5,"method":"tools/call",
                "params":{
                    "name":"ppm_task_create",
                    "arguments":{
                        "project":"alpha",
                        "title":"Call accountant",
                        "urgency":"today",
                        "importance":"must",
                        "reason":"asked on Telegram"
                    }
                }
            }),
        )
        .await;
        assert_eq!(st_tg, StatusCode::OK);
        assert_ne!(tg_res["result"]["isError"], true, "{tg_res}");
        let tg_txt = tg_res["result"]["content"][0]["text"].as_str().unwrap();
        assert!(tg_txt.contains("Created: alpha/4 \"Call accountant\" — now revision 1."), "{tg_txt}");
        assert!(tg_txt.contains("ppm_task_notify_manager"), "{tg_txt}");

        let ev_tg = drain_events(&mut rx)
            .into_iter()
            .find(|e| e.actor_session_id.as_deref() == Some(assistant_sid))
            .expect("Telegram Assistant create event");
        assert_eq!(ev_tg.actor_kind, "assistant");
        assert_eq!(ev_tg.via, "telegram");
        assert!(!ev_tg.unattended);
        assert!(ev_tg.history_id.is_some());

        // Event fires AFTER commit, so the row and its history are already visible in SQLite.
        let db = store::open_db(&server).unwrap();
        let (kind, sid, via, unatt, reason): (String, Option<String>, String, i64, Option<String>) = db
            .query_row(
                "SELECT actor_kind, actor_session_id, via, unattended, reason FROM task_history WHERE id=?",
                [ev_tg.history_id.unwrap()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(kind, "assistant");
        assert_eq!(sid.as_deref(), Some(assistant_sid));
        assert_eq!(via, "telegram");
        assert_eq!(unatt, 0);
        assert_eq!(reason.as_deref(), Some("asked on Telegram"));
    }

    #[tokio::test]
    async fn ordinary_chat_scope_and_tool_gating_refusals_work_without_emitting() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let alpha_path = server.home.join("alpha").to_string_lossy().into_owned();
        seed_project(&server, "alpha", &alpha_path, true);

        let chat_sid = "chat-ordinary-1";
        let chat_tok = "tok-ordinary-1";
        {
            let db = store::open_db(&server).unwrap();
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'alpha','Ordinary worker','2026-11-16T00:00:00Z')",
                [chat_sid],
            )
            .unwrap();
        }
        server.sessions_tokens.insert_test(chat_tok, "alpha", chat_sid);
        let mut rx = store::subscribe_task_created();
        let app = tasks::routes()
            .route("/api/sessions-mcp", post(mcp::sessions))
            .with_state(server.clone());

        // Ordinary chat cannot create an already-closed task or hand off to another chat.
        let _ = drain_events(&mut rx);
        let (_, closed_res) = post_mcp(
            &app,
            chat_tok,
            json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"ppm_task_create","arguments":{"title":"Already done","status":"Done"}}
            }),
        )
        .await;
        assert_eq!(closed_res["result"]["isError"], true);
        assert!(closed_res["result"]["content"][0]["text"].as_str().unwrap().contains("already closed"));
        assert_no_task_history_or_event(&server, &mut rx, chat_sid);

        let (_, handoff_res) = post_mcp(
            &app,
            chat_tok,
            json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"ppm_task_create","arguments":{"title":"For Bob","working_session":"other-chat"}}
            }),
        )
        .await;
        assert_eq!(handoff_res["result"]["isError"], true);
        assert!(handoff_res["result"]["content"][0]["text"].as_str().unwrap().contains("hand a task to another chat"));
        assert_no_task_history_or_event(&server, &mut rx, chat_sid);

        // Ordinary chat CAN create a task for itself (`working_session: "self"`).
        let (_, self_res) = post_mcp(
            &app,
            chat_tok,
            json!({
                "jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":"ppm_task_create","arguments":{"title":"My follow-up","working_session":"self"}}
            }),
        )
        .await;
        assert_ne!(self_res["result"]["isError"], true, "{self_res}");
        let ev_self = drain_events(&mut rx)
            .into_iter()
            .find(|e| e.actor_session_id.as_deref() == Some(chat_sid))
            .expect("ordinary chat create event");
        assert_eq!(ev_self.actor_kind, "chat");
        assert_eq!(ev_self.via, "tool");
        {
            let db = store::open_db(&server).unwrap();
            let (kind, label, via): (String, String, String) = db
                .query_row(
                    "SELECT actor_kind, actor_label, via FROM task_history WHERE id=?",
                    [ev_self.history_id.unwrap()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(kind, "chat");
            assert_eq!(label, "Ordinary worker");
            assert_eq!(via, "tool");
        }

        // Turning ppm_task_create off in Settings → Tools refuses calls and removes it from tools/list.
        {
            let db = store::open_db(&server).unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({"ppm_tools":{"ppm_task_create":false}}).to_string()],
            )
            .unwrap();
        }
        let (_, off_res) = post_mcp(
            &app,
            chat_tok,
            json!({
                "jsonrpc":"2.0","id":4,"method":"tools/call",
                "params":{"name":"ppm_task_create","arguments":{"title":"Blocked"}}
            }),
        )
        .await;
        assert_eq!(off_res["result"]["isError"], true);
        assert!(off_res["result"]["content"][0]["text"].as_str().unwrap().contains("turned off ppm_task_create"));
    }

    #[tokio::test]
    async fn design_and_extension_chats_are_refused_with_no_task_history_or_event() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let alpha_path = server.home.join("alpha").to_string_lossy().into_owned();
        seed_project(&server, "alpha", &alpha_path, true);

        let design_sid = "chat-design-excl-1";
        let design_tok = "tok-design-excl-1";
        let ext_sid = "chat-ext-excl-1";
        let ext_tok = "tok-ext-excl-1";
        {
            let db = store::open_db(&server).unwrap();
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'alpha','Ext chat','2026-11-16T00:00:00Z')",
                [ext_sid],
            )
            .unwrap();
            db.execute(
                "INSERT INTO session_designs(session_id,design_slug) VALUES(?,'hero')",
                [design_sid],
            )
            .unwrap();
            db.execute(
                "INSERT INTO extension_sessions(id,owner,bindable,binding,closed) VALUES(?,'ext-1',1,'{}',0)",
                [ext_sid],
            )
            .unwrap();
        }
        server.sessions_tokens.insert_test(design_tok, "alpha", design_sid);
        server.sessions_tokens.insert_test(ext_tok, "alpha", ext_sid);

        let mut rx = store::subscribe_task_created();
        let app = tasks::routes()
            .route("/api/sessions-mcp", post(mcp::sessions))
            .with_state(server.clone());

        for (label, tok, sid) in [("design", design_tok, design_sid), ("extension", ext_tok, ext_sid)] {
            let _ = drain_events(&mut rx);
            // Both via HTTP /api/sessions-mcp and direct mcp_create::call (inside tx).
            let (_, http_res) = post_mcp(
                &app,
                tok,
                json!({
                    "jsonrpc":"2.0","id":1,"method":"tools/call",
                    "params":{"name":"ppm_task_create","arguments":{"title":format!("Blocked {label}")}}
                }),
            )
            .await;
            assert_eq!(http_res["result"]["isError"], true, "{label} HTTP must refuse: {http_res}");
            assert!(
                http_res["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("not available in this chat"),
                "{label}: {http_res}"
            );
            assert_no_task_history_or_event(&server, &mut rx, sid);

            let direct = call(
                server.clone(),
                "alpha".into(),
                sid.into(),
                json!({"title": format!("Direct blocked {label}")}),
            )
            .await
            .unwrap();
            assert_eq!(direct["isError"], true, "{label} direct call must refuse: {direct}");
            assert_no_task_history_or_event(&server, &mut rx, sid);
        }
    }

    #[tokio::test]
    async fn failed_guard_reads_fail_closed_with_no_task_history_or_event() {
        let cases: &[(&str, &str)] = &[
            ("extension_sessions", "DROP TABLE extension_sessions"),
            ("session_designs", "DROP TABLE session_designs"),
            ("manager_chats", "DROP TABLE manager_chats"),
            ("task_projects", "DROP TABLE task_projects"),
            ("codex_sessions", "DROP TABLE codex_sessions"),
            (
                "corrupt_ai_json",
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai','{not-json')",
            ),
            (
                "non_object_ai_json",
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai','null')",
            ),
        ];

        for (idx, (label, sabotage_sql)) in cases.iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let server = crate::test_server(dir.path());
            let alpha_path = server.home.join("alpha").to_string_lossy().into_owned();
            seed_project(&server, "alpha", &alpha_path, true);

            let sid = format!("chat-guard-fail-{idx}");
            let tok = format!("tok-guard-fail-{idx}");
            server.sessions_tokens.insert_test(&tok, "alpha", &sid);

            // Sabotage the guard table/setting BEFORE the call.
            {
                let db = store::open_db(&server).unwrap();
                db.execute_batch(sabotage_sql).unwrap();
            }

            let mut rx = store::subscribe_task_created();
            let app = tasks::routes()
                .route("/api/sessions-mcp", post(mcp::sessions))
                .with_state(server.clone());

            let _ = drain_events(&mut rx);
            let (_, http_res) = post_mcp(
                &app,
                &tok,
                json!({
                    "jsonrpc":"2.0","id":1,"method":"tools/call",
                    "params":{"name":"ppm_task_create","arguments":{"title":"Must fail closed","status":"Done"}}
                }),
            )
            .await;
            assert_eq!(
                http_res["error"]["code"], -32603,
                "case {label} via HTTP must return JSON-RPC -32603: {http_res}"
            );
            assert_no_task_history_or_event(&server, &mut rx, &sid);

            // Direct call (bypassing preflight) must also fail closed inside the creation transaction.
            let direct = call(
                server.clone(),
                "alpha".into(),
                sid.clone(),
                json!({"title":"Must fail closed direct","status":"Done"}),
            )
            .await;
            assert!(
                direct.is_err(),
                "case {label} direct call must fail closed inside tx, got {direct:?}"
            );
            assert_no_task_history_or_event(&server, &mut rx, &sid);
        }
    }

    #[tokio::test]
    async fn manager_reassignment_and_guard_changes_between_preflight_and_write_are_enforced_in_tx() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let alpha_path = server.home.join("alpha").to_string_lossy().into_owned();
        seed_project(&server, "alpha", &alpha_path, false);

        let mgr1_sid = "chat-mgr-race-1";
        let mgr1_tok = "tok-mgr-race-1";
        let mgr2_sid = "chat-mgr-race-2";
        let mgr2_tok = "tok-mgr-race-2";
        let worker_sid = "chat-worker-race-1";
        {
            let db = store::open_db(&server).unwrap();
            for (id, title) in [
                (mgr1_sid, "Former manager"),
                (mgr2_sid, "New manager"),
                (worker_sid, "Worker"),
            ] {
                db.execute(
                    "INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'alpha',?,'2026-11-16T00:00:00Z')",
                    rusqlite::params![id, title],
                )
                .unwrap();
            }
            db.execute(
                "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,telegram_detail) VALUES(?,?,?,'claude','user',1,'full')",
                rusqlite::params![&alpha_path, &alpha_path, mgr1_sid],
            )
            .unwrap();
        }
        server.sessions_tokens.insert_test(mgr1_tok, "alpha", mgr1_sid);
        server.sessions_tokens.insert_test(mgr2_tok, "alpha", mgr2_sid);

        let mut rx = store::subscribe_task_created();
        let app = tasks::routes()
            .route("/api/sessions-mcp", post(mcp::sessions))
            .with_state(server.clone());

        // Helper: arm a deterministic barrier right before `BEGIN IMMEDIATE` in `mcp_create::call`.
        // `wait_entered` proves HTTP preflight completed on the old state and dispatched into `call`;
        // we then commit the mutation and release `call` into `BEGIN IMMEDIATE`.
        async fn race_between_preflight_and_write(
            server: &Server,
            app: &Router,
            sid: &str,
            tok: &str,
            args: Value,
            mutation_sql: &str,
            mutation_param: &str,
        ) -> Value {
            let mut gate = tx_barrier::Gate::arm(sid);
            let app_bg = app.clone();
            let tok_bg = tok.to_owned();
            let handle = tokio::spawn(async move {
                post_mcp(
                    &app_bg,
                    &tok_bg,
                    json!({
                        "jsonrpc":"2.0","id":1,"method":"tools/call",
                        "params":{"name":"ppm_task_create","arguments":args}
                    }),
                )
                .await
            });
            gate.wait_entered().await;
            assert!(
                !handle.is_finished(),
                "request must be paused strictly at the BEGIN IMMEDIATE boundary"
            );
            {
                let db = store::open_db(server).unwrap();
                if mutation_param.is_empty() {
                    db.execute_batch(mutation_sql).unwrap();
                } else {
                    db.execute(mutation_sql, [mutation_param]).unwrap();
                }
            }
            gate.release();
            let (status, body) = handle.await.unwrap();
            assert_eq!(status, StatusCode::OK);
            body
        }

        // 1. Manager reassigned to mgr2 between preflight and BEGIN IMMEDIATE -> mgr1 loses closed-create privilege.
        let _ = drain_events(&mut rx);
        let reassigned_res = race_between_preflight_and_write(
            &server,
            &app,
            mgr1_sid,
            mgr1_tok,
            json!({"title":"Stale manager closed","status":"Done"}),
            "UPDATE manager_chats SET session_id='chat-mgr-race-2' WHERE project_key=?",
            &alpha_path,
        )
        .await;
        assert_eq!(reassigned_res["result"]["isError"], true, "{reassigned_res}");
        assert!(
            reassigned_res["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("already closed"),
            "{reassigned_res}"
        );
        assert_no_task_history_or_event(&server, &mut rx, mgr1_sid);

        // 2. Manager cleared between preflight and BEGIN IMMEDIATE -> mgr2 loses handoff privilege.
        let _ = drain_events(&mut rx);
        let cleared_res = race_between_preflight_and_write(
            &server,
            &app,
            mgr2_sid,
            mgr2_tok,
            json!({"title":"Stale manager handoff","working_session":worker_sid}),
            "DELETE FROM manager_chats WHERE project_key=?",
            &alpha_path,
        )
        .await;
        assert_eq!(cleared_res["result"]["isError"], true, "{cleared_res}");
        assert!(
            cleared_res["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("hand a task to another chat"),
            "{cleared_res}"
        );
        assert_no_task_history_or_event(&server, &mut rx, mgr2_sid);

        // 3. Tool turned off in Settings -> Tools between preflight and BEGIN IMMEDIATE -> refused in tx.
        let _ = drain_events(&mut rx);
        let tool_off_res = race_between_preflight_and_write(
            &server,
            &app,
            mgr1_sid,
            mgr1_tok,
            json!({"title":"Tool turned off mid-call"}),
            "INSERT OR REPLACE INTO settings(key,value) VALUES('ai','{\"ppm_tools\":{\"ppm_task_create\":false}}')",
            "",
        )
        .await;
        assert_eq!(tool_off_res["result"]["isError"], true, "{tool_off_res}");
        assert!(
            tool_off_res["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("turned off ppm_task_create"),
            "{tool_off_res}"
        );
        assert_no_task_history_or_event(&server, &mut rx, mgr1_sid);

        // Re-enable tool for next race checks.
        store::open_db(&server)
            .unwrap()
            .execute("DELETE FROM settings WHERE key='ai'", [])
            .unwrap();

        // 4. Design exclusion inserted between preflight and BEGIN IMMEDIATE -> refused in tx.
        let _ = drain_events(&mut rx);
        let design_race_res = race_between_preflight_and_write(
            &server,
            &app,
            mgr1_sid,
            mgr1_tok,
            json!({"title":"Became design chat mid-call"}),
            "INSERT INTO session_designs(session_id,design_slug) VALUES(?,'hero')",
            mgr1_sid,
        )
        .await;
        assert_eq!(design_race_res["result"]["isError"], true, "{design_race_res}");
        assert!(
            design_race_res["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("not available in this chat"),
            "{design_race_res}"
        );
        assert_no_task_history_or_event(&server, &mut rx, mgr1_sid);

        // 5. Extension exclusion inserted between preflight and BEGIN IMMEDIATE -> refused in tx.
        let _ = drain_events(&mut rx);
        let ext_race_res = race_between_preflight_and_write(
            &server,
            &app,
            mgr2_sid,
            mgr2_tok,
            json!({"title":"Became extension chat mid-call"}),
            "INSERT INTO extension_sessions(id,owner,bindable,binding,closed) VALUES(?,'ext-1',1,'{}',0)",
            mgr2_sid,
        )
        .await;
        assert_eq!(ext_race_res["result"]["isError"], true, "{ext_race_res}");
        assert!(
            ext_race_res["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("not available in this chat"),
            "{ext_race_res}"
        );
        assert_no_task_history_or_event(&server, &mut rx, mgr2_sid);

        // 6. Clean up restrictions and confirm the current manager CAN create a closed handed-off task.
        {
            let db = store::open_db(&server).unwrap();
            db.execute("DELETE FROM extension_sessions WHERE id=?", [mgr2_sid]).unwrap();
            db.execute(
                "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,telegram_detail) VALUES(?,?,?,'claude','user',2,'full')",
                rusqlite::params![&alpha_path, &alpha_path, mgr2_sid],
            )
            .unwrap();
        }
        let _ = drain_events(&mut rx);
        let (_, ok_res) = post_mcp(
            &app,
            mgr2_tok,
            json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"ppm_task_create","arguments":{"title":"Current manager done","status":"Done","working_session":worker_sid}}
            }),
        )
        .await;
        assert_ne!(ok_res["result"]["isError"], true, "{ok_res}");
        let ev = drain_events(&mut rx)
            .into_iter()
            .find(|e| e.actor_session_id.as_deref() == Some(mgr2_sid))
            .expect("current manager create event");
        assert_eq!(ev.actor_kind, "manager");
    }
}
