//! All 10 `ppm_task_*` tools on `/api/sessions-mcp` (`ppm-task-tools.ts`, `ppm-task-write-tools.ts`,
//! `ppm-task-tool-caller.ts`, `ppm-tasks-close-proposal.ts`).
//!
//! Preserves the server-trusted security invariants from `mcp_create.rs`:
//! - Actor identity and turn provenance come strictly from the bearer-bound session token and live
//!   `Chats::turn_origin`, never from tool arguments.
//! - Every tool re-validates tool availability, design/extension exclusion, and current target
//!   manager identity inside its SQLite transaction (failing closed on DB errors).
//! - Write tools share a 60-writes/min sliding-window rate limiter per chat session.
use super::{
    config, detail, history, lifecycle, list, mcp_create, mcp_format, mcp_scope, wake, write,
};
use crate::{
    api,
    assistant::{
        card_store::WAITING_CARD_KINDS,
        full_mode::TurnOrigin,
        report_tools,
        sessions::PROJECT as ASSISTANT_PROJECT,
        telegram::card_format::prefix as utf16_prefix,
    },
    mcp_http::text_result,
    Server,
};
use axum::http::StatusCode;
use regex::Regex;
use rusqlite::{named_params, params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, LazyLock, Mutex},
};

pub(crate) const PPM_TASK_LIST_TOOL: &str = "ppm_task_list";
pub(crate) const PPM_TASK_GET_TOOL: &str = "ppm_task_get";
pub(crate) const PPM_TASK_PROJECT_TOOL: &str = "ppm_task_project";
pub(crate) const PPM_TASK_CREATE_TOOL: &str = "ppm_task_create";
pub(crate) const PPM_TASK_UPDATE_TOOL: &str = "ppm_task_update";
pub(crate) const PPM_TASK_CLOSE_TOOL: &str = "ppm_task_close";
pub(crate) const PPM_TASK_REORDER_TOOL: &str = "ppm_task_reorder";
pub(crate) const PPM_TASK_UNDO_TOOL: &str = "ppm_task_undo";
pub(crate) const PPM_TASK_PROJECT_UPDATE_TOOL: &str = "ppm_task_project_update";
pub(crate) const PPM_TASK_NOTIFY_MANAGER_TOOL: &str = "ppm_task_notify_manager";

pub(crate) const ALL_PPM_TASK_TOOLS: &[&str] = &[
    PPM_TASK_LIST_TOOL,
    PPM_TASK_GET_TOOL,
    PPM_TASK_PROJECT_TOOL,
    PPM_TASK_CREATE_TOOL,
    PPM_TASK_UPDATE_TOOL,
    PPM_TASK_CLOSE_TOOL,
    PPM_TASK_REORDER_TOOL,
    PPM_TASK_UNDO_TOOL,
    PPM_TASK_PROJECT_UPDATE_TOOL,
    PPM_TASK_NOTIFY_MANAGER_TOOL,
];

pub(crate) const TASK_WRITES_PER_MINUTE: usize = 60;
const LIMITER_WINDOW_MS: i64 = 60_000;
const LIMITER_MAX_KEYS: usize = 2_048;
const DEFAULT_LIST_LIMIT: usize = 30;
const MAX_LIST_LIMIT: usize = 100;
const MAX_LABEL: usize = 200;
const MAX_REASON: usize = 500;
const CLOSE_PROPOSAL_FIELD: &str = "closeProposal";

static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap()
});
static TASK_REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:([A-Za-z0-9_.-]{1,100})/)?#?(\d{1,9})$").unwrap());

pub(crate) fn is_task_tool(name: &str) -> bool {
    ALL_PPM_TASK_TOOLS.contains(&name)
}

pub(crate) fn is_write_tool(name: &str) -> bool {
    matches!(
        name,
        PPM_TASK_CREATE_TOOL
            | PPM_TASK_UPDATE_TOOL
            | PPM_TASK_CLOSE_TOOL
            | PPM_TASK_REORDER_TOOL
            | PPM_TASK_UNDO_TOOL
            | PPM_TASK_PROJECT_UPDATE_TOOL
            | PPM_TASK_NOTIFY_MANAGER_TOOL
    )
}

/// Sliding-window rate limiter for task writes (`createTaskWriteLimiter`: 60/min per session, max 2048 keys).
#[derive(Clone, Default)]
pub(crate) struct WriteLimiter(Arc<Mutex<HashMap<String, VecDeque<i64>>>>);

impl WriteLimiter {
    /// Records a write at `now_ms`, returning `Some(retry_ms)` if the chat exceeded the per-minute limit.
    pub(crate) fn take(&self, session_id: &str, now_ms: i64) -> Option<i64> {
        let mut map = self.0.lock().unwrap();
        let cutoff = now_ms - LIMITER_WINDOW_MS;
        if let Some(q) = map.get_mut(session_id) {
            while q.front().is_some_and(|&t| t <= cutoff) {
                q.pop_front();
            }
            if q.len() >= TASK_WRITES_PER_MINUTE {
                let oldest = *q.front().unwrap();
                return Some((oldest + LIMITER_WINDOW_MS - now_ms).max(1));
            }
            q.push_back(now_ms);
            return None;
        }
        if map.len() >= LIMITER_MAX_KEYS {
            map.retain(|_, q| {
                while q.front().is_some_and(|&t| t <= cutoff) {
                    q.pop_front();
                }
                !q.is_empty()
            });
            if map.len() >= LIMITER_MAX_KEYS {
                if let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, q)| q.back().copied().unwrap_or(i64::MIN))
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                }
            }
        }
        let mut q = VecDeque::with_capacity(4);
        q.push_back(now_ms);
        map.insert(session_id.to_owned(), q);
        None
    }
}

/// Whether `ppm-sessions` should be attached to a project chat for any `ppm_task_*` tool (`ppmTasksAttachFor`).
pub(crate) fn attach_for(
    db: &Connection,
    ai: &Value,
    project: &str,
    design: bool,
    bound: bool,
) -> bool {
    if design || bound || project == ASSISTANT_PROJECT {
        return false;
    }
    let any_on = ALL_PPM_TASK_TOOLS
        .iter()
        .any(|t| ai["ppm_tools"][*t] != false);
    if !any_on {
        return false;
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects p JOIN task_projects t ON t.project_key=p.path WHERE p.name=? AND t.enabled=1)",
        [project],
        |r| r.get(0),
    )
    .unwrap_or(false)
}

/// Why `tool` is not offered to the chat now, or `Ok(None)` when allowed (`ppmTaskToolOffReason`).
/// Propagates every DB error so callers fail closed rather than permitting a restricted chat.
pub(crate) fn off_reason(
    db: &Connection,
    ai: &Value,
    tool: &str,
    project: &str,
    session: &str,
    canonical: &str,
    is_assistant: bool,
) -> rusqlite::Result<Option<String>> {
    if ai["ppm_tools"][tool] == false {
        return Ok(Some(format!(
            "The user turned off {tool} in PPM's settings (Settings → Tools), so it did nothing."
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
                "{tool} did nothing: no project has Tasks switched on in PPM."
            ))
        });
    }
    if tool == PPM_TASK_NOTIFY_MANAGER_TOOL {
        return Ok(Some(format!(
            "{tool} is for the PPM Assistant only; PPM tells the manager about task changes by itself."
        )));
    }
    let aliases = mcp_create::session_aliases(db, session, canonical)?;
    if mcp_create::is_extension_bound(db, &aliases)? || mcp_create::is_design_session(db, &aliases)? {
        return Ok(Some(format!("{tool} is not available in this chat.")));
    }
    let project_key: Option<String> = db
        .query_row("SELECT path FROM projects WHERE name=?", [project], |r| r.get(0))
        .optional()?;
    let Some(project_key) = project_key else {
        return Ok(Some(format!("{tool} did nothing: this chat has no project.")));
    };
    let enabled: bool = db.query_row(
        "SELECT coalesce((SELECT enabled FROM task_projects WHERE project_key=?),0)",
        [&project_key],
        |r| r.get(0),
    )?;
    if !enabled {
        return Ok(Some(format!(
            "{tool} did nothing: Tasks is switched off for this chat's project in PPM."
        )));
    }
    Ok(None)
}

/// Computes the per-tool disabled reasons for all 10 `ppm_task_*` tools in one DB pass.
/// Propagates DB errors so callers fail closed.
pub(crate) fn off_reasons(
    db: &Connection,
    ai: &Value,
    project: &str,
    session: &str,
    canonical: &str,
    is_assistant: bool,
) -> rusqlite::Result<HashMap<&'static str, String>> {
    let mut out = HashMap::new();
    let base_reason: Option<String> = if is_assistant {
        let any_enabled: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_projects WHERE enabled=1)",
            [],
            |r| r.get(0),
        )?;
        if any_enabled {
            None
        } else {
            Some("did nothing: no project has Tasks switched on in PPM.".into())
        }
    } else {
        let aliases = mcp_create::session_aliases(db, session, canonical)?;
        if mcp_create::is_extension_bound(db, &aliases)? || mcp_create::is_design_session(db, &aliases)? {
            Some("is not available in this chat.".into())
        } else {
            let project_key: Option<String> = db
                .query_row("SELECT path FROM projects WHERE name=?", [project], |r| r.get(0))
                .optional()?;
            match project_key {
                None => Some("did nothing: this chat has no project.".into()),
                Some(pk) => {
                    let enabled: bool = db.query_row(
                        "SELECT coalesce((SELECT enabled FROM task_projects WHERE project_key=?),0)",
                        [&pk],
                        |r| r.get(0),
                    )?;
                    if enabled {
                        None
                    } else {
                        Some("did nothing: Tasks is switched off for this chat's project in PPM.".into())
                    }
                }
            }
        }
    };
    for &tool in ALL_PPM_TASK_TOOLS {
        if ai["ppm_tools"][tool] == false {
            out.insert(
                tool,
                format!(
                    "The user turned off {tool} in PPM's settings (Settings → Tools), so it did nothing."
                ),
            );
        } else if !is_assistant && tool == PPM_TASK_NOTIFY_MANAGER_TOOL {
            out.insert(
                tool,
                format!(
                    "{tool} is for the PPM Assistant only; PPM tells the manager about task changes by itself."
                ),
            );
        } else if let Some(ref suffix) = base_reason {
            out.insert(tool, format!("{tool} {suffix}"));
        }
    }
    Ok(out)
}

#[derive(Clone, Debug)]
struct ProjectRef {
    key: String,
    name: String,
}

enum Resolve<T> {
    Ok(T),
    Refuse(String),
}

fn refuse_res(msg: &str) -> Value {
    text_result(&mcp_format::clean(msg, 2_000), true)
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn project_list(refs: &[ProjectRef]) -> String {
    if refs.is_empty() {
        "none".into()
    } else {
        refs.iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn enabled_task_projects(db: &Connection) -> rusqlite::Result<Vec<ProjectRef>> {
    let mut stmt = db.prepare(
        "SELECT tp.project_key, p.name
         FROM task_projects tp
         JOIN projects p ON p.path = tp.project_key
         WHERE tp.enabled = 1
         ORDER BY tp.project_path",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(ProjectRef {
                key: r.get(0)?,
                name: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn resolve_scope(
    db: &Connection,
    is_assistant: bool,
    own_project: &str,
    raw_project: Option<&Value>,
    many: bool,
) -> rusqlite::Result<Resolve<Vec<ProjectRef>>> {
    let named = raw_project
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if !is_assistant {
        let own_path: Option<String> = db
            .query_row("SELECT path FROM projects WHERE name=?", [own_project], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(key) = own_path else {
            return Ok(Resolve::Refuse("This chat has no project.".into()));
        };
        if let Some(n) = named {
            if !same_name(n, own_project) {
                return Ok(Resolve::Refuse(format!(
                    "This chat can act on tasks of its own project ({own_project}) only."
                )));
            }
        }
        let enabled: bool = db.query_row(
            "SELECT coalesce((SELECT enabled FROM task_projects WHERE project_key=?),0)",
            [&key],
            |r| r.get(0),
        )?;
        if !enabled {
            return Ok(Resolve::Refuse(format!(
                "Tasks is switched off for {own_project} in PPM."
            )));
        }
        return Ok(Resolve::Ok(vec![ProjectRef {
            key,
            name: own_project.to_owned(),
        }]));
    }
    let enabled = enabled_task_projects(db)?;
    let Some(named) = named else {
        return Ok(if many {
            Resolve::Ok(enabled)
        } else {
            Resolve::Refuse(format!(
                "Name the project. Projects with Tasks on: {}.",
                project_list(&enabled)
            ))
        });
    };
    let registered: Option<(String, String)> = db
        .query_row(
            "SELECT name, path FROM projects WHERE lower(name)=lower(?)",
            [named],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((reg_name, reg_path)) = registered else {
        return Ok(Resolve::Refuse(format!(
            "No project named \"{named}\" in PPM. Projects with Tasks on: {}.",
            project_list(&enabled)
        )));
    };
    let Some(found) = enabled.into_iter().find(|r| r.key == reg_path) else {
        let enabled = enabled_task_projects(db)?;
        return Ok(Resolve::Refuse(format!(
            "Tasks is switched off for {reg_name} in PPM. Projects with Tasks on: {}.",
            project_list(&enabled)
        )));
    };
    Ok(Resolve::Ok(vec![found]))
}

fn parse_task_ref(input: &str) -> Option<(Option<&str>, i64)> {
    let caps = TASK_REF_RE.captures(input.trim())?;
    let num: i64 = caps.get(2)?.as_str().parse().ok()?;
    if num < 1 {
        return None;
    }
    Some((caps.get(1).map(|m| m.as_str()), num))
}

fn resolve_task_id(
    db: &Connection,
    raw: Option<&Value>,
    scope: &[ProjectRef],
    default_project: Option<&ProjectRef>,
) -> rusqlite::Result<Resolve<(String, ProjectRef)>> {
    let Some(text) = raw
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(Resolve::Refuse(
            "Name the task: project/123, #123 or its id.".into(),
        ));
    };
    let not_found = || {
        format!(
            "No task {text} in {}.",
            if scope.len() == 1 {
                scope[0].name.as_str()
            } else {
                "the projects you can reach"
            }
        )
    };
    if UUID_RE.is_match(text) {
        let row: Option<(String, String)> = db
            .query_row(
                "SELECT id, project_key FROM tasks WHERE id = ? AND deleted_at IS NULL",
                [text],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((id, pkey)) = row {
            if let Some(proj) = scope.iter().find(|s| s.key == pkey) {
                return Ok(Resolve::Ok((id, proj.clone())));
            }
        }
        return Ok(Resolve::Refuse(not_found()));
    }
    let Some((proj_opt, number)) = parse_task_ref(text) else {
        return Ok(Resolve::Refuse(format!(
            "\"{text}\" is not a task reference: use project/123, #123 or the task's id."
        )));
    };
    let proj = match proj_opt {
        Some(pname) => match scope.iter().find(|s| same_name(&s.name, pname)) {
            Some(p) => p,
            None => return Ok(Resolve::Refuse(not_found())),
        },
        None => match default_project {
            Some(p) => p,
            None => return Ok(Resolve::Refuse("Name the project too: project/123.".into())),
        },
    };
    let row: Option<String> = db
        .query_row(
            "SELECT id FROM tasks WHERE project_key = ? AND number = ? AND deleted_at IS NULL",
            params![proj.key, number],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match row {
        Some(id) => Resolve::Ok((id, proj.clone())),
        None => Resolve::Refuse(not_found()),
    })
}

fn required_reason(a: &Map<String, Value>) -> Result<String, String> {
    match a.get("reason").and_then(Value::as_str).map(str::trim) {
        Some(s) if !s.is_empty() => {
            if s.encode_utf16().count() > MAX_REASON {
                Err(format!("reason is longer than {MAX_REASON} characters"))
            } else {
                Ok(s.to_owned())
            }
        }
        _ => Err("Say why in `reason`: it is shown to the user in the task's history.".into()),
    }
}

fn optional_reason(a: &Map<String, Value>) -> Result<Option<String>, String> {
    match a
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => Ok(None),
        Some(s) if s.encode_utf16().count() > MAX_REASON => {
            Err(format!("reason is longer than {MAX_REASON} characters"))
        }
        Some(s) => Ok(Some(s.to_owned())),
    }
}

fn revision_of(a: &Map<String, Value>) -> Result<i64, String> {
    let err = || "Pass the task's `revision` as you last read it (ppm_task_get).".to_owned();
    let Some(v) = a.get("revision") else {
        return Err(err());
    };
    if let Some(n) = v.as_i64() {
        if n >= 0 {
            return Ok(n);
        }
    } else if let Some(f) = v.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&f) {
            return Ok(f as i64);
        }
    }
    Err(err())
}

fn positive_int(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    if let Some(n) = v.as_i64() {
        return (n >= 1).then_some(n);
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&f) {
            return Some(f as i64);
        }
    }
    None
}

fn status_id_for(db: &Connection, project_key: &str, raw: &Value) -> rusqlite::Result<Resolve<String>> {
    let Some(s) = raw.as_str().filter(|s| !s.trim().is_empty()) else {
        return Ok(Resolve::Refuse(
            "status must be a status name or id of the project.".into(),
        ));
    };
    let statuses = mcp_create::list_statuses_strict(db, project_key)?;
    if let Some(hit) = statuses
        .iter()
        .find(|st| st.id == s)
        .or_else(|| statuses.iter().find(|st| same_name(&st.name, s)))
    {
        return Ok(Resolve::Ok(hit.id.clone()));
    }
    let names = statuses
        .iter()
        .map(|st| mcp_format::clean(&st.name, 60))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(Resolve::Refuse(format!(
        "No status \"{}\" in this project. Its statuses: {names}.",
        mcp_format::clean(s, 60)
    )))
}

fn member_id_for(
    db: &Connection,
    project_key: &str,
    raw: &Value,
) -> rusqlite::Result<Resolve<Option<String>>> {
    if raw.is_null() {
        return Ok(Resolve::Ok(None));
    }
    let Some(s) = raw.as_str().filter(|s| !s.trim().is_empty()) else {
        return Ok(Resolve::Refuse(
            "A member is named by name or id, `me` for the user, or null.".into(),
        ));
    };
    if same_name(s, "me") {
        return Ok(Resolve::Ok(Some("me".into())));
    }
    let mut stmt = db.prepare(
        "SELECT id, name FROM task_members WHERE project_key=? AND archived_at IS NULL ORDER BY position, name",
    )?;
    let members: Vec<(String, String)> = stmt
        .query_map([project_key], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some((id, _)) = super::member_name::members_named(&members, s).first() {
        return Ok(Resolve::Ok(Some(id.clone())));
    }
    // Only after the members: a member really called "Owner" or "User" keeps their name.
    if super::member_name::names_the_user(s) {
        return Ok(Resolve::Ok(Some("me".into())));
    }
    // The JSON null written as text: there is no member of that name to mean instead.
    if same_name(s, "null") {
        return Ok(Resolve::Ok(None));
    }
    let names: Vec<String> = members.into_iter().map(|(_, n)| n).collect();
    Ok(Resolve::Refuse(super::member_name::no_member_message(s, &names, "this project")))
}

fn js_val_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn count_snoozed_for_scope(db: &Connection, scope: &[ProjectRef], today: &str) -> rusqlite::Result<usize> {
    if scope.is_empty() {
        return Ok(0);
    }
    let placeholders = vec!["?"; scope.len()].join(",");
    let sql = format!(
        "WITH visible AS (
          SELECT t.id,
            ((t.snoozed_until IS NOT NULL OR t.snooze_until_change)
              AND (t.snoozed_until IS NULL OR t.snoozed_until > ?1)
              AND NOT (t.snooze_until_change AND EXISTS (
                SELECT 1 FROM task_links l JOIN task_link_state s ON s.kind=l.kind AND s.ref=l.ref
                WHERE l.task_id=t.id AND l.kind IN ('pr','jira') AND s.project_key=t.project_key
                AND s.snooze_changed_at > coalesce(t.snoozed_at,0)))) AS snoozed
          FROM tasks t
          JOIN task_projects tp ON tp.project_key=t.project_key AND tp.enabled=1
          LEFT JOIN task_statuses st ON st.id=t.status_id
          WHERE t.deleted_at IS NULL AND coalesce(st.base_group,'') <> 'closed'
            AND t.project_key IN ({placeholders})
        ) SELECT count(*) FROM visible WHERE snoozed"
    );
    let mut param_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(scope.len() + 1);
    param_vals.push(today.to_owned().into());
    for s in scope {
        param_vals.push(s.key.clone().into());
    }
    let count: i64 = db.query_row(&sql, rusqlite::params_from_iter(param_vals), |r| r.get(0))?;
    Ok(count.max(0) as usize)
}

fn working_session_state_text(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    ws: &str,
) -> rusqlite::Result<String> {
    let Some(info) = super::resolve_chat_session(db, ws)? else {
        return Ok("gone".into());
    };
    let Some(proj) = info.project.as_deref() else {
        return Ok("gone".into());
    };
    let state = super::session_state(chats, proj, &info.row_id, &info.live_id);
    let trimmed = info.title.as_deref().unwrap_or("").trim();
    if trimmed.is_empty() {
        Ok(state.to_owned())
    } else {
        Ok(format!("{state} — \"{}\"", mcp_format::clean(trimmed, 120)))
    }
}

struct ResolvedCaller {
    kind: &'static str,
    label: String,
    has_manager: bool,
    aliases: Vec<String>,
}

fn resolve_caller_in_tx(
    tx: &Connection,
    is_assistant: bool,
    project_name: &str,
    project_key: &str,
    session: &str,
    canonical: &str,
) -> rusqlite::Result<ResolvedCaller> {
    let aliases = if is_assistant {
        Vec::new()
    } else {
        mcp_create::session_aliases(tx, session, canonical)?
    };
    let (has_manager, is_mgr) = if is_assistant {
        let has: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)",
            [project_key],
            |r| r.get(0),
        )?;
        (has, false)
    } else {
        mcp_create::current_target_manager(tx, project_key, &aliases)?
    };
    let kind = if is_assistant {
        "assistant"
    } else if is_mgr {
        "manager"
    } else {
        "chat"
    };
    let label = match kind {
        "assistant" => "Assistant".into(),
        "manager" => format!("Manager {project_name}")
            .chars()
            .take(MAX_LABEL)
            .collect(),
        _ => mcp_create::session_title_strict(tx, &aliases)?
            .unwrap_or_else(|| format!("Chat {}", canonical.chars().take(8).collect::<String>()))
            .chars()
            .take(MAX_LABEL)
            .collect(),
    };
    Ok(ResolvedCaller {
        kind,
        label,
        has_manager,
        aliases,
    })
}

fn waiting_cards_about_closed_task(
    db: &Connection,
    ai: &Value,
    task_id: &str,
    tool: &str,
) -> rusqlite::Result<Option<String>> {
    if !report_tools::withdraw_on(ai) {
        return Ok(None);
    }
    let mut stmt = db.prepare(
        "SELECT id, kind, title FROM assistant_cards
         WHERE status = 'open' AND json_extract(payload_json, '$.aboutTask.taskId') = ?
         ORDER BY created_at",
    )?;
    let rows: Vec<(String, String, String)> = stmt
        .query_map([task_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|(_, k, _)| WAITING_CARD_KINDS.contains(&k.as_str()))
        .take(10)
        .collect();
    if rows.is_empty() {
        return Ok(None);
    }
    let list = rows
        .iter()
        .map(|(id, kind, title)| format!("- {id} [{kind}] \"{}\"", utf16_prefix(title, 100)))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Some(format!(
        "Cards about this task still wait on the user:\n{list}\nIf closing the task settled them, withdraw them with {tool} and a reason; keep any the user still has to answer."
    )))
}

/// A task just set to wait on the user that no open card names: nothing will ask the user anything about it, so the
/// writer is told how to tie a card to it. The card → task link (`aboutTask`) is the only one kept: a task stores no
/// card id.
fn waiting_on_user_hint(db: &Connection, task_id: &str, ref_str: &str) -> rusqlite::Result<Option<String>> {
    let carded: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM assistant_cards WHERE status='open' AND json_valid(payload_json)
           AND json_extract(payload_json, '$.aboutTask.taskId') = ?1)",
        [task_id],
        |r| r.get(0),
    )?;
    Ok((!carded).then(|| {
        format!(
            "{ref_str} now waits on the user, but no card asks them anything about it. If they have to decide or check something, ask with report_to_assistant and task={ref_str}, so the card is tied to the task. A task that waits on the user for 3 days with no card is brought back to the project's manager."
        )
    }))
}

fn after_write(
    kind: &str,
    task: &Value,
    lookup: &mcp_format::ProjectLookup,
    actor_kind: &str,
    unattended: bool,
    has_manager: bool,
    waiting_cards: Option<&str>,
) -> String {
    let number = task["number"].as_i64().unwrap_or(0);
    let ref_str = lookup.ref_of(number);
    let title = mcp_format::clean(task["title"].as_str().unwrap_or(""), 200);
    let rev = task["revision"].as_i64().unwrap_or(1);
    let mut lines = vec![format!("{kind}: {ref_str} \"{title}\" — now revision {rev}.")];
    if unattended {
        lines.push(
            "This turn was started by PPM, not by the user: the change is marked as made while the user was away and listed on a card the user gets when this turn ends."
                .into(),
        );
    }
    if let Some(waiting) = waiting_cards {
        lines.push(waiting.to_owned());
    }
    if actor_kind == "assistant" && has_manager {
        if unattended {
            lines.push(format!(
                "The {} manager chat reads this change at its next turn. Do not wake it: an unattended turn never does.",
                lookup.name
            ));
        } else {
            lines.push(format!(
                "The {} manager chat reads this change at its next turn. Ask the user whether to tell it now (AskUserQuestion, \"Tell the {} manager now?\"); call {PPM_TASK_NOTIFY_MANAGER_TOOL} only if they say yes. Never message the manager about it with send_to_session.",
                lookup.name, lookup.name
            ));
        }
    }
    lines.join("\n")
}

fn check_working_chat(
    tx: &Connection,
    caller: &ResolvedCaller,
    task: &Value,
    ref_str: &str,
) -> rusqlite::Result<Option<String>> {
    if caller.kind != "chat" {
        return Ok(None);
    }
    let ws_live = match task["workingSessionId"].as_str() {
        Some(ws) => Some(mcp_create::resolve_live_id(tx, ws)?),
        None => None,
    };
    Ok(mcp_scope::chat_not_working_refusal(
        ws_live.as_deref(),
        &caller.aliases,
        ref_str,
        caller.has_manager,
    ))
}

fn patch_from(
    tx: &Connection,
    a: &Map<String, Value>,
    proj: &ProjectRef,
    scope: &[ProjectRef],
    is_assistant: bool,
    canonical: &str,
) -> rusqlite::Result<Resolve<Vec<(String, Value)>>> {
    let mut out: Vec<(String, Value)> = Vec::new();
    if let Some(v) = a.get("title") {
        out.push(("title".into(), v.clone()));
    }
    if let Some(v) = a.get("type") {
        out.push(("type".into(), v.clone()));
    }
    if let Some(v) = a.get("status") {
        match status_id_for(tx, &proj.key, v)? {
            Resolve::Ok(sid) => out.push(("statusId".into(), json!(sid))),
            Resolve::Refuse(msg) => return Ok(Resolve::Refuse(msg)),
        }
    }
    if let Some(v) = a.get("urgency") {
        out.push(("urgency".into(), v.clone()));
    }
    if let Some(v) = a.get("importance") {
        out.push(("importance".into(), v.clone()));
    }
    if let Some(v) = a.get("why") {
        out.push(("why".into(), v.clone()));
    }
    if let Some(v) = a.get("next_step") {
        out.push(("nextStep".into(), v.clone()));
    }
    if let Some(v) = a.get("notes") {
        out.push(("notes".into(), v.clone()));
    }
    if let Some(v) = a.get("due_date") {
        out.push(("dueDate".into(), v.clone()));
    }
    out.extend(super::milestones::mcp_body_fields(a));
    if let Some(v) = a.get("tags") {
        out.push(("tags".into(), v.clone()));
    }
    if let Some(v) = a.get("fields") {
        out.push(("fields".into(), v.clone()));
    }
    if let Some(v) = a.get("assignee") {
        match member_id_for(tx, &proj.key, v)? {
            Resolve::Ok(mid) => out.push(("assigneeMemberId".into(), json!(mid))),
            Resolve::Refuse(msg) => return Ok(Resolve::Refuse(msg)),
        }
    }
    if let Some(v) = a.get("waiting_on") {
        match member_id_for(tx, &proj.key, v)? {
            Resolve::Ok(mid) => out.push(("waitingOnMemberId".into(), json!(mid))),
            Resolve::Refuse(msg) => return Ok(Resolve::Refuse(msg)),
        }
    }
    if let Some(v) = a.get("parent") {
        if v.is_null() {
            out.push(("parentId".into(), Value::Null));
        } else {
            match resolve_task_id(tx, Some(v), scope, Some(proj))? {
                Resolve::Ok((pid, _)) => out.push(("parentId".into(), json!(pid))),
                Resolve::Refuse(msg) => return Ok(Resolve::Refuse(msg)),
            }
        }
    }
    if let Some(v) = a.get("working_session") {
        if v.as_str() == Some("self") {
            if is_assistant {
                return Ok(Resolve::Refuse(
                    "A PPM Assistant session cannot be a task's working session.".into(),
                ));
            }
            out.push(("workingSessionId".into(), json!(canonical)));
        } else {
            out.push(("workingSessionId".into(), v.clone()));
        }
    }
    if let Some(v) = a.get("snoozed_until") {
        out.push(("snoozedUntil".into(), v.clone()));
    }
    if let Some(v) = a.get("snooze_until_change") {
        out.push(("snoozeUntilChange".into(), v.clone()));
    }
    if let Some(v) = a.get("result") {
        if !v.is_null() && !v.is_string() {
            return Ok(Resolve::Refuse("result must be text, or null to clear it.".into()));
        }
        out.push((
            "result".into(),
            if v.is_null() {
                Value::Null
            } else {
                json!({"text": v})
            },
        ));
    }
    Ok(Resolve::Ok(out))
}

fn links_after(
    task: &Value,
    add: Option<&Value>,
    remove: Option<&Value>,
) -> Result<Option<Vec<Value>>, String> {
    if add.is_none() && remove.is_none() {
        return Ok(None);
    }
    let add_arr = match add {
        None => None,
        Some(Value::Array(arr)) => Some(arr),
        Some(_) => return Err("add_links must be a list.".into()),
    };
    let rem_arr = match remove {
        None => None,
        Some(Value::Array(arr)) => Some(arr),
        Some(_) => return Err("remove_links must be a list of refs.".into()),
    };
    let gone: HashSet<String> = rem_arr
        .into_iter()
        .flatten()
        .map(|r| js_val_str(r).trim().to_lowercase())
        .collect();
    let mut kept: Vec<Value> = task["links"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|l| {
            let r = l["ref"].as_str().unwrap_or("").trim().to_lowercase();
            !gone.contains(&r)
        })
        .map(|l| json!({"kind": l["kind"], "ref": l["ref"], "label": l["label"]}))
        .collect();
    if let Some(added) = add_arr {
        kept.extend(added.iter().cloned());
    }
    Ok(Some(kept))
}

fn turn_provenance(s: &Server, project: &str, session: &str) -> (bool, String, bool, &'static str) {
    let is_assistant = project == ASSISTANT_PROJECT;
    let canonical = if is_assistant {
        s.chats.assistant_canonical(session)
    } else {
        s.chats.canonical_of(session)
    };
    let turn_origin = if is_assistant {
        s.chats
            .turn_origin(ASSISTANT_PROJECT, session)
            .or_else(|| s.chats.turn_origin(ASSISTANT_PROJECT, &canonical))
    } else {
        None
    };
    let unattended = is_assistant && turn_origin.is_some_and(TurnOrigin::is_unattended);
    let via = if is_assistant && !unattended && turn_origin == Some(TurnOrigin::Telegram) {
        "telegram"
    } else {
        "tool"
    };
    (is_assistant, canonical, unattended, via)
}

/// Dispatches any of the 10 `ppm_task_*` tools on `/api/sessions-mcp`.
pub(crate) async fn call(
    s: Server,
    project: String,
    session: String,
    tool: &str,
    args: Value,
) -> Result<Value, api::Failure> {
    let (_, canonical, _, _) = turn_provenance(&s, &project, &session);
    if is_write_tool(tool) {
        let now = jiff::Timestamp::now().as_millisecond();
        if let Some(retry_ms) = s.task_write_limiter.take(&canonical, now) {
            let secs = (retry_ms + 999) / 1000;
            return Ok(text_result(
                &format!(
                    "Too many task changes from this chat: at most {TASK_WRITES_PER_MINUTE} a minute. Try again in {secs} s."
                ),
                true,
            ));
        }
    }
    if tool == PPM_TASK_CREATE_TOOL {
        return mcp_create::call(s, project, session, args).await;
    }
    let a = match args {
        Value::Object(map) => map,
        Value::Null => Map::new(),
        _ => Map::new(),
    };
    match tool {
        PPM_TASK_LIST_TOOL => call_list(s, project, session, a).await,
        PPM_TASK_GET_TOOL => call_get(s, project, session, a).await,
        PPM_TASK_PROJECT_TOOL => call_project(s, project, session, a).await,
        PPM_TASK_UPDATE_TOOL => call_update(s, project, session, a).await,
        PPM_TASK_CLOSE_TOOL => call_close(s, project, session, a).await,
        PPM_TASK_REORDER_TOOL => call_reorder(s, project, session, a).await,
        PPM_TASK_UNDO_TOOL => call_undo(s, project, session, a).await,
        PPM_TASK_PROJECT_UPDATE_TOOL => call_project_update(s, project, session, a).await,
        PPM_TASK_NOTIFY_MANAGER_TOOL => call_notify_manager(s, project, session, a).await,
        _ => Ok(text_result(&format!("Unknown tool {tool}"), true)),
    }
}

async fn call_list(
    s: Server,
    project: String,
    session: String,
    a: Map<String, Value>,
) -> Result<Value, api::Failure> {
    let (is_assistant, canonical, _, _) = turn_provenance(&s, &project, &session);
    let chats = s.chats.clone();
    let today = jiff::Zoned::now().date().to_string();
    api::db(s, move |db| {
        let tx = db.transaction()?;
        let ai = mcp_create::read_ai_settings_strict(&tx)?;
        if let Some(reason) = off_reason(
            &tx,
            &ai,
            PPM_TASK_LIST_TOOL,
            &project,
            &session,
            &canonical,
            is_assistant,
        )? {
            return Ok(text_result(&reason, true));
        }
        let scope = match resolve_scope(&tx, is_assistant, &project, a.get("project"), true)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
        };
        if scope.is_empty() {
            return Ok(text_result("No project has Tasks switched on in PPM.", false));
        }
        let include_closed = a.get("include_closed") == Some(&Value::Bool(true));
        let include_snoozed = a.get("include_snoozed") == Some(&Value::Bool(true));
        let status_group = a.get("status_group").and_then(Value::as_str);
        let asks_closed = include_closed || status_group == Some("closed");
        let groups: Vec<&str> = status_group.into_iter().collect();
        let types: Vec<&str> = a
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .into_iter()
            .collect();
        let tag = a
            .get("tag")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let query_text = a
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_lowercase();
        let project_filter = if scope.len() == 1 {
            scope[0].name.as_str()
        } else {
            "all"
        };
        let scope_keys: HashSet<&str> = scope.iter().map(|s| s.key.as_str()).collect();
        let mut stmt = tx.prepare(include_str!("list.sql"))?;
        let rows = stmt.query_map(
            named_params! {
                ":today": &today,
                ":deleted": false,
                ":parent": Option::<String>::None,
                ":id": Option::<String>::None,
                ":project": project_filter,
                ":closed": asks_closed,
                ":groups": json!(groups).to_string(),
                ":types": json!(types).to_string(),
                ":person": "",
                ":tag": tag,
                ":session": "",
                ":text": query_text,
                ":snoozed": include_snoozed,
            },
            |r| r.get::<_, String>(0),
        )?;
        let mut tasks: Vec<Value> = Vec::new();
        for row in rows {
            let t: Value = serde_json::from_str(&row?)?;
            if t["projectKey"].as_str().is_some_and(|k| scope_keys.contains(k)) {
                tasks.push(t);
            }
        }
        drop(stmt);

        if let Some(person) = a
            .get("person")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut ids: HashSet<String> = HashSet::new();
            // Members first, then the ways of naming the user: a member called "Owner" keeps their name.
            let mut current_names: Vec<String> = Vec::new();
            if !same_name(person, "me") {
                let mut mstmt = tx.prepare("SELECT id, name, archived_at IS NULL FROM task_members WHERE project_key=?")?;
                for s in &scope {
                    let mut members: Vec<(String, String)> = Vec::new();
                    for row in mstmt.query_map([&s.key], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?))
                    })? {
                        let (mid, mname, current) = row?;
                        if current {
                            current_names.push(mname.clone());
                        }
                        members.push((mid, mname));
                    }
                    ids.extend(super::member_name::members_named(&members, person).into_iter().map(|(id, _)| id.clone()));
                }
            }
            if ids.is_empty() && super::member_name::names_the_user(person) {
                ids.insert("me".into());
            }
            if ids.is_empty() {
                let where_text = if scope.len() == 1 {
                    scope[0].name.as_str()
                } else {
                    "these projects"
                };
                return Ok(text_result(
                    &super::member_name::no_member_message(person, &current_names, where_text),
                    false,
                ));
            }
            tasks.retain(|t| {
                t["assigneeMemberId"].as_str().is_some_and(|id| ids.contains(id))
                    || t["waitingOnMemberId"].as_str().is_some_and(|id| ids.contains(id))
            });
        }
        if let Some(urgency) = a.get("urgency").and_then(Value::as_str) {
            tasks.retain(|t| t["effectiveUrgency"].as_str() == Some(urgency));
        }

        let limit = match a.get("limit") {
            Some(v) => {
                if let Some(n) = v.as_i64() {
                    (n.clamp(1, MAX_LIST_LIMIT as i64)) as usize
                } else if let Some(f) = v.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0) {
                    (f.clamp(1.0, MAX_LIST_LIMIT as f64)) as usize
                } else {
                    DEFAULT_LIST_LIMIT
                }
            }
            None => DEFAULT_LIST_LIMIT,
        };
        let total = tasks.len();
        tasks.truncate(limit);
        for t in &mut tasks {
            list::decorate(&tx, &chats, t)?;
        }
        let shown = &tasks;
        let snoozed_out = if include_snoozed {
            0
        } else {
            count_snoozed_for_scope(&tx, &scope, &today)?
        };
        let snoozed_note = if snoozed_out > 0 {
            format!(
                " {snoozed_out} snoozed task{} left out (hidden until a day or a link change; include_snoozed: true lists {}).",
                if snoozed_out == 1 { " is" } else { "s are" },
                if snoozed_out == 1 { "it" } else { "them" }
            )
        } else {
            String::new()
        };
        if shown.is_empty() {
            let names = scope
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(text_result(
                &format!("No tasks match in {names}.{snoozed_note}"),
                false,
            ));
        }
        let mut lookups: HashMap<String, mcp_format::ProjectLookup> = HashMap::new();
        for s in &scope {
            lookups.insert(s.key.clone(), mcp_format::ProjectLookup::load(&tx, &s.key)?);
        }
        let mut lines = Vec::with_capacity(shown.len());
        for t in shown {
            let pkey = t["projectKey"].as_str().unwrap_or("");
            let lookup = match lookups.get(pkey) {
                Some(l) => l,
                None => {
                    lookups.insert(pkey.to_owned(), mcp_format::ProjectLookup::load(&tx, pkey)?);
                    lookups.get(pkey).unwrap()
                }
            };
            lines.push(mcp_format::task_line(t, lookup));
        }
        let more = if total > shown.len() {
            format!(" ({} more: narrow the filter or raise limit)", total - shown.len())
        } else {
            String::new()
        };
        let header = format!(
            "{} of {} task{}, what to do first at the top{more}. Use ppm_task_get for one task's details.{snoozed_note}\n{}",
            shown.len(),
            total,
            if total == 1 { "" } else { "s" },
            mcp_format::fenced(&lines)
        );
        Ok(text_result(&header, false))
    })
    .await
}

async fn call_get(
    s: Server,
    project: String,
    session: String,
    a: Map<String, Value>,
) -> Result<Value, api::Failure> {
    let (is_assistant, canonical, _, _) = turn_provenance(&s, &project, &session);
    let chats = s.chats.clone();
    api::db(s, move |db| {
        let tx = db.transaction()?;
        let ai = mcp_create::read_ai_settings_strict(&tx)?;
        if let Some(reason) = off_reason(
            &tx,
            &ai,
            PPM_TASK_GET_TOOL,
            &project,
            &session,
            &canonical,
            is_assistant,
        )? {
            return Ok(text_result(&reason, true));
        }
        let scope = match resolve_scope(&tx, is_assistant, &project, a.get("project"), is_assistant)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
        };
        let default_proj = (scope.len() == 1).then(|| &scope[0]);
        let (id, _) = match resolve_task_id(&tx, a.get("task"), &scope, default_proj)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
        };
        let Some(task) = list::one(&tx, &chats, &id)? else {
            return Ok(refuse_res("Task not found"));
        };
        let pkey = task["projectKey"].as_str().unwrap_or("");
        let lookup = mcp_format::ProjectLookup::load(&tx, pkey)?;
        let children = list::related(&tx, &chats, None, Some(&id), false)?;
        let hist = history::recent_for_task(&tx, &id, 20)?;
        let link_states = detail::link_states(&tx, &chats, &task)?;
        let session_state = match task["workingSessionId"].as_str().filter(|s| !s.is_empty()) {
            Some(ws) => Some(working_session_state_text(&tx, &chats, ws)?),
            None => None,
        };
        let body = mcp_format::task_detail(&mcp_format::TaskDetail {
            task: &task,
            lookup: &lookup,
            children: &children,
            history: &hist,
            link_states: &link_states,
            session_state: session_state.as_deref(),
        });
        Ok(text_result(&body, false))
    })
    .await
}

async fn call_project(
    s: Server,
    project: String,
    session: String,
    a: Map<String, Value>,
) -> Result<Value, api::Failure> {
    let (is_assistant, canonical, _, _) = turn_provenance(&s, &project, &session);
    api::db(s, move |db| {
        let tx = db.transaction()?;
        let ai = mcp_create::read_ai_settings_strict(&tx)?;
        if let Some(reason) = off_reason(
            &tx,
            &ai,
            PPM_TASK_PROJECT_TOOL,
            &project,
            &session,
            &canonical,
            is_assistant,
        )? {
            return Ok(text_result(&reason, true));
        }
        let scope = match resolve_scope(&tx, is_assistant, &project, a.get("project"), false)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
        };
        let proj = &scope[0];
        let (enabled, interval): (bool, i64) = tx.query_row(
            "SELECT enabled, check_interval_min FROM task_projects WHERE project_key=?",
            [&proj.key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let has_manager: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)",
            [&proj.key],
            |r| r.get(0),
        )?;
        let statuses = mcp_create::list_statuses_strict(&tx, &proj.key)?;
        let mut mstmt = tx.prepare(
            "SELECT id, name, jira_account_id, github_login FROM task_members
             WHERE project_key=? AND archived_at IS NULL ORDER BY position, name",
        )?;
        let members: Vec<(String, String, Option<String>, Option<String>)> = mstmt
            .query_map([&proj.key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut fstmt = tx.prepare(
            "SELECT key, label, type, options_json FROM task_field_defs
             WHERE project_key=? ORDER BY position, key",
        )?;
        let fields: Vec<(String, String, String, Option<String>)> = fstmt
            .query_map([&proj.key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let statuses_line = statuses
            .iter()
            .map(|st| {
                let closed = st
                    .closed_as
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|c| format!(", {c}"))
                    .unwrap_or_default();
                format!(
                    "{} [{}{closed}]",
                    mcp_format::clean(&st.name, 60),
                    st.base_group
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        let members_line = if members.is_empty() {
            "none".to_owned()
        } else {
            members
                .iter()
                .map(|(id, name, jira, gh)| {
                    let j = jira
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(|s| format!(", jira {}", mcp_format::clean(s, 60)))
                        .unwrap_or_default();
                    let g = gh
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(|s| format!(", github {}", mcp_format::clean(s, 60)))
                        .unwrap_or_default();
                    format!("{} (id {id}{j}{g})", mcp_format::clean(name, 100))
                })
                .collect::<Vec<_>>()
                .join("; ")
        };
        let fields_line = if fields.is_empty() {
            "none".to_owned()
        } else {
            fields
                .iter()
                .map(|(k, lbl, ty, opts_raw)| {
                    let opts = opts_raw
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                        .map(|v| {
                            format!(
                                " [{}]",
                                v.iter()
                                    .map(|o| mcp_format::clean(o, 60))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        })
                        .unwrap_or_default();
                    format!(
                        "{} \"{}\" {ty}{opts}",
                        mcp_format::clean(k, 64),
                        mcp_format::clean(lbl, 60)
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        };
        let lines = vec![
            format!(
                "project {}: Tasks {}; {}; handed-off work checked every {interval} min",
                mcp_format::clean(&proj.name, 100),
                if enabled { "on" } else { "off" },
                if has_manager {
                    "has a manager chat"
                } else {
                    "no manager chat"
                }
            ),
            format!("statuses: {statuses_line}"),
            format!("members: {members_line} — `me` is the user"),
            format!("fields: {fields_line}"),
        ];
        Ok(text_result(&mcp_format::fenced(&lines), false))
    })
    .await
}

enum UpdateOutcome {
    Done(Value),
    Proposed {
        project_key: String,
        project_name: String,
        actor_label: String,
        has_manager: bool,
        ref_str: String,
        title: String,
        proposed: &'static str,
        revision: i64,
    },
}

async fn call_update(
    s: Server,
    project: String,
    session: String,
    a: Map<String, Value>,
) -> Result<Value, api::Failure> {
    let (is_assistant, canonical, unattended, via) = turn_provenance(&s, &project, &session);
    let chats = s.chats.clone();
    let events = s.events.clone();
    let unattended_cards = s.task_unattended.clone();
    let now = jiff::Timestamp::now().as_millisecond();
    let s_for_wake = s.clone();

    let outcome = api::db(s, move |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ai = mcp_create::read_ai_settings_strict(&tx)?;
        if let Some(reason) = off_reason(
            &tx,
            &ai,
            PPM_TASK_UPDATE_TOOL,
            &project,
            &session,
            &canonical,
            is_assistant,
        )? {
            return Ok(UpdateOutcome::Done(text_result(&reason, true)));
        }
        let scope = match resolve_scope(&tx, is_assistant, &project, a.get("project"), is_assistant)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(UpdateOutcome::Done(refuse_res(&msg))),
        };
        let default_proj = (scope.len() == 1).then(|| &scope[0]);
        let (id, proj) = match resolve_task_id(&tx, a.get("task"), &scope, default_proj)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(UpdateOutcome::Done(refuse_res(&msg))),
        };
        let Some(current) = list::one(&tx, &chats, &id)? else {
            return Ok(UpdateOutcome::Done(refuse_res("Task not found")));
        };
        let lookup = mcp_format::ProjectLookup::load(&tx, &proj.key)?;
        let ref_str = lookup.ref_of(current["number"].as_i64().unwrap_or(0));
        let caller = resolve_caller_in_tx(&tx, is_assistant, &proj.name, &proj.key, &session, &canonical)?;

        if let Some(msg) = check_working_chat(&tx, &caller, &current, &ref_str)? {
            return Ok(UpdateOutcome::Done(refuse_res(&msg)));
        }
        let reason = match required_reason(&a) {
            Ok(r) => r,
            Err(msg) => return Ok(UpdateOutcome::Done(refuse_res(&msg))),
        };
        let expected_rev = match revision_of(&a) {
            Ok(r) => r,
            Err(msg) => return Ok(UpdateOutcome::Done(refuse_res(&msg))),
        };
        let mut patch = match patch_from(&tx, &a, &proj, &scope, is_assistant, &canonical)? {
            Resolve::Ok(p) => p,
            Resolve::Refuse(msg) => return Ok(UpdateOutcome::Done(refuse_res(&msg))),
        };
        match links_after(&current, a.get("add_links"), a.get("remove_links")) {
            Ok(Some(links)) => patch.push(("links".into(), Value::Array(links))),
            Ok(None) => {}
            Err(msg) => return Ok(UpdateOutcome::Done(refuse_res(&msg))),
        }
        let proposed: Option<&'static str> = if let Some(raw_p) = a.get("propose_close") {
            if caller.kind != "chat" {
                return Ok(UpdateOutcome::Done(refuse_res(&format!(
                    "propose_close is for a chat working on a task; you close it yourself with {PPM_TASK_CLOSE_TOOL}."
                ))));
            }
            match raw_p.as_str() {
                Some("done") => Some("done"),
                Some("dropped") => Some("dropped"),
                _ => {
                    return Ok(UpdateOutcome::Done(refuse_res(
                        "propose_close must be done or dropped.",
                    )))
                }
            }
        } else {
            None
        };
        if patch.is_empty() && proposed.is_none() {
            return Ok(UpdateOutcome::Done(refuse_res(
                "Nothing to change: name at least one field.",
            )));
        }
        if proposed.is_some() && current["baseGroup"] == "closed" {
            return Ok(UpdateOutcome::Done(refuse_res(&format!(
                "{ref_str} is already closed."
            ))));
        }
        if caller.kind == "chat" {
            let status_groups: HashMap<String, String> = mcp_create::list_statuses_strict(&tx, &proj.key)?
                .into_iter()
                .map(|st| (st.id, st.base_group))
                .collect();
            let mut norm_current = current.clone();
            if let Some(ws) = norm_current["workingSessionId"].as_str().map(str::to_owned) {
                norm_current["workingSessionId"] = json!(mcp_create::resolve_live_id(&tx, &ws)?);
            }
            let norm_patch: Vec<(String, Value)> = patch
                .iter()
                .map(|(k, v)| {
                    if k == "workingSessionId" {
                        if let Some(ws) = v.as_str() {
                            if let Ok(live) = mcp_create::resolve_live_id(&tx, ws) {
                                return (k.clone(), json!(live));
                            }
                        }
                    }
                    (k.clone(), v.clone())
                })
                .collect();
            if let Some(msg) = mcp_scope::chat_update_refusal(
                &norm_current,
                &norm_patch,
                &ref_str,
                |sid| status_groups.get(sid).cloned(),
                caller.has_manager,
            ) {
                return Ok(UpdateOutcome::Done(refuse_res(&msg)));
            }
        }

        let cur_rev = current["revision"].as_i64().unwrap_or(0);
        if cur_rev != expected_rev {
            return Ok(UpdateOutcome::Done(text_result(
                &format!(
                    "Task {ref_str} changed since you read it (now revision {cur_rev}). Call ppm_task_get and retry."
                ),
                true,
            )));
        }

        let actor = write::WriteActor {
            kind: caller.kind,
            session_id: Some(canonical.as_str()),
            label: &caller.label,
            via,
            unattended,
            reason: Some(reason.as_str()),
        };

        let mut changed_any = false;
        let mut patch_history_id: Option<i64> = None;
        let task = if !patch.is_empty() {
            let mut body = Map::new();
            for (k, v) in patch {
                body.insert(k, v);
            }
            match write::patch_row_with(&tx, &chats, &id, &Value::Object(body), &current, &actor, now) {
                Ok(hid) => {
                    patch_history_id = hid;
                    changed_any = hid.is_some();
                    list::one(&tx, &chats, &id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?
                }
                Err(api::Failure(StatusCode::BAD_REQUEST, msg)) => {
                    return Ok(UpdateOutcome::Done(refuse_res(&msg)));
                }
                Err(e) => return Err(e),
            }
        } else {
            current.clone()
        };
        let waiting_hint = if caller.kind != "assistant" && current["waitingOnMemberId"] != "me" && task["waitingOnMemberId"] == "me" {
            waiting_on_user_hint(&tx, &id, &ref_str)?
        } else {
            None
        };

        if let Some(closed_as) = proposed {
            if task["baseGroup"] == "closed" {
                return Ok(UpdateOutcome::Done(refuse_res("The task is already closed")));
            }
            write::record_with(
                &tx,
                &id,
                &proj.key,
                "close_proposed",
                &[json!({"field": CLOSE_PROPOSAL_FIELD, "before": null, "after": closed_as})],
                now,
                &actor,
            )?;
            changed_any = true;
        }

        tx.commit()?;
        if changed_any {
            let _ = events.send(
                json!({"type":"tasks:changed","project":proj.name,"taskIds":[id]}).to_string(),
            );
        }

        if let Some(closed_as) = proposed {
            return Ok(UpdateOutcome::Proposed {
                project_key: proj.key,
                project_name: lookup.name,
                actor_label: caller.label,
                has_manager: caller.has_manager,
                ref_str,
                title: task["title"].as_str().unwrap_or("").to_owned(),
                proposed: closed_as,
                revision: task["revision"].as_i64().unwrap_or(1),
            });
        }

        let new_rev = task["revision"].as_i64().unwrap_or(1);
        if new_rev == cur_rev {
            return Ok(UpdateOutcome::Done(text_result(
                &format!(
                    "Nothing changed: {ref_str} already holds those values (revision {new_rev})."
                ),
                false,
            )));
        }
        if unattended {
            if let Some(hid) = patch_history_id {
                unattended_cards.note(
                    &canonical,
                    super::unattended_card::UnattendedChange {
                        history_id: Some(hid),
                        project_key: proj.key.clone(),
                        summary: mcp_format::change_summary("updated", &task, &lookup.name),
                        task_id: Some(id.clone()),
                        task_ref: Some(ref_str.clone()),
                    },
                );
            }
        }
        Ok(UpdateOutcome::Done(text_result(
            &after_write(
                "Updated",
                &task,
                &lookup,
                caller.kind,
                unattended,
                caller.has_manager,
                waiting_hint.as_deref(),
            ),
            false,
        )))
    })
    .await?;

    match outcome {
        UpdateOutcome::Done(v) => Ok(v),
        UpdateOutcome::Proposed {
            project_key,
            project_name,
            actor_label,
            has_manager,
            ref_str,
            title,
            proposed,
            revision,
        } => {
            let head = format!(
                "Proposed closing {ref_str} \"{}\" as {proposed}. It stays open until the manager chat or the user closes it (revision {revision}).",
                mcp_format::clean(&title, 200)
            );
            if !has_manager {
                return Ok(text_result(
                    &format!(
                        "{head}\nThis project has no manager chat: tell the user, who closes it in PPM."
                    ),
                    false,
                ));
            }
            let delivered = matches!(
                wake::wake_manager_with(s_for_wake, project_key, actor_label, false, true).await,
                Ok(wake::DeliveryOutcome::Sent { .. })
            );
            let tail = if delivered {
                format!("The {project_name} manager chat was told now.")
            } else {
                format!("The {project_name} manager chat reads it at its next turn.")
            };
            Ok(text_result(&format!("{head}\n{tail}"), false))
        }
    }
}

async fn call_close(
    s: Server,
    project: String,
    session: String,
    a: Map<String, Value>,
) -> Result<Value, api::Failure> {
    let (is_assistant, canonical, unattended, via) = turn_provenance(&s, &project, &session);
    let chats = s.chats.clone();
    let events = s.events.clone();
    let unattended_cards = s.task_unattended.clone();
    let now = jiff::Timestamp::now().as_millisecond();

    api::db(s, move |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ai = mcp_create::read_ai_settings_strict(&tx)?;
        if let Some(reason) = off_reason(
            &tx,
            &ai,
            PPM_TASK_CLOSE_TOOL,
            &project,
            &session,
            &canonical,
            is_assistant,
        )? {
            return Ok(text_result(&reason, true));
        }
        let scope = match resolve_scope(&tx, is_assistant, &project, a.get("project"), is_assistant)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
        };
        let default_proj = (scope.len() == 1).then(|| &scope[0]);
        let (id, proj) = match resolve_task_id(&tx, a.get("task"), &scope, default_proj)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
        };
        let lookup = mcp_format::ProjectLookup::load(&tx, &proj.key)?;
        let caller = resolve_caller_in_tx(&tx, is_assistant, &proj.name, &proj.key, &session, &canonical)?;

        if caller.kind == "chat" {
            let Some(current) = list::one(&tx, &chats, &id)? else {
                return Ok(refuse_res("Task not found"));
            };
            let ref_str = lookup.ref_of(current["number"].as_i64().unwrap_or(0));
            if let Some(msg) = check_working_chat(&tx, &caller, &current, &ref_str)? {
                return Ok(refuse_res(&msg));
            }
            return Ok(refuse_res(&mcp_scope::chat_close_refusal(
                &ref_str,
                caller.has_manager,
            )));
        }

        let reason = match required_reason(&a) {
            Ok(r) => r,
            Err(msg) => return Ok(refuse_res(&msg)),
        };
        let (status_id, closed_as) = if let Some(raw_status) = a.get("status") {
            match status_id_for(&tx, &proj.key, raw_status)? {
                Resolve::Ok(sid) => (Some(sid), "done"),
                Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
            }
        } else {
            let ca = match a.get("as") {
                None | Some(Value::Null) => "done",
                Some(v) => match v.as_str() {
                    Some("done") => "done",
                    Some("dropped") => "dropped",
                    _ => return Ok(refuse_res("closedAs must be done or dropped")),
                },
            };
            (None, ca)
        };
        let expected_rev = match revision_of(&a) {
            Ok(r) => r,
            Err(msg) => return Ok(refuse_res(&msg)),
        };

        let actor = write::WriteActor {
            kind: caller.kind,
            session_id: Some(canonical.as_str()),
            label: &caller.label,
            via,
            unattended,
            reason: Some(reason.as_str()),
        };

        let (task, close_history_id) = match lifecycle::transition_in_tx_with(
            &tx,
            &chats,
            &id,
            expected_rev,
            true,
            status_id.as_deref(),
            closed_as,
            now,
            &actor,
        )? {
            lifecycle::CloseOutcome::Done { task, history_id } => (task, history_id),
            lifecycle::CloseOutcome::Stale { current } => {
                let ref_str = list::one(&tx, &chats, &id)?
                    .and_then(|t| t["number"].as_i64())
                    .map(|n| lookup.ref_of(n))
                    .unwrap_or_else(|| "The task".into());
                return Ok(text_result(
                    &format!(
                        "Task {ref_str} changed since you read it (now revision {current}). Call ppm_task_get and retry."
                    ),
                    true,
                ));
            }
            lifecycle::CloseOutcome::Error(_, _, msg) => return Ok(refuse_res(&msg)),
        };

        let waiting_cards = if task["baseGroup"] == "closed" && caller.kind != "chat" {
            let tool = if caller.kind == "assistant" {
                "card_withdraw"
            } else {
                "report_withdraw"
            };
            waiting_cards_about_closed_task(&tx, &ai, &id, tool)?
        } else {
            None
        };

        tx.commit()?;
        let kind_label = match task["closedAs"].as_str().filter(|s| !s.is_empty()) {
            Some(ca) => format!("Closed as {ca}"),
            None => "Closed".into(),
        };
        if let Some(hid) = close_history_id {
            let _ = events.send(
                json!({"type":"tasks:changed","project":proj.name,"taskIds":[id]}).to_string(),
            );
            if unattended {
                let ref_str = lookup.ref_of(task["number"].as_i64().unwrap_or(0));
                unattended_cards.note(
                    &canonical,
                    super::unattended_card::UnattendedChange {
                        history_id: Some(hid),
                        project_key: proj.key.clone(),
                        summary: mcp_format::change_summary(
                            &kind_label.to_lowercase(),
                            &task,
                            &lookup.name,
                        ),
                        task_id: Some(id.clone()),
                        task_ref: Some(ref_str),
                    },
                );
            }
        }
        Ok(text_result(
            &after_write(
                &kind_label,
                &task,
                &lookup,
                caller.kind,
                unattended,
                caller.has_manager,
                waiting_cards.as_deref(),
            ),
            false,
        ))
    })
    .await
}

async fn call_reorder(
    s: Server,
    project: String,
    session: String,
    a: Map<String, Value>,
) -> Result<Value, api::Failure> {
    let (is_assistant, canonical, unattended, via) = turn_provenance(&s, &project, &session);
    let chats = s.chats.clone();
    let events = s.events.clone();
    let unattended_cards = s.task_unattended.clone();
    let now = jiff::Timestamp::now().as_millisecond();

    api::db(s, move |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ai = mcp_create::read_ai_settings_strict(&tx)?;
        if let Some(reason) = off_reason(
            &tx,
            &ai,
            PPM_TASK_REORDER_TOOL,
            &project,
            &session,
            &canonical,
            is_assistant,
        )? {
            return Ok(text_result(&reason, true));
        }
        let scope = match resolve_scope(&tx, is_assistant, &project, a.get("project"), is_assistant)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
        };
        let default_proj = (scope.len() == 1).then(|| &scope[0]);
        let (id, proj) = match resolve_task_id(&tx, a.get("task"), &scope, default_proj)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
        };
        let caller = resolve_caller_in_tx(&tx, is_assistant, &proj.name, &proj.key, &session, &canonical)?;
        if caller.kind == "chat" {
            return Ok(refuse_res(&mcp_scope::chat_reorder_refusal(
                caller.has_manager,
            )));
        }
        let reason = match required_reason(&a) {
            Ok(r) => r,
            Err(msg) => return Ok(refuse_res(&msg)),
        };
        let has_before = a.contains_key("before");
        let has_after = a.contains_key("after");
        if has_before == has_after {
            return Ok(refuse_res("Name exactly one of `before` or `after`."));
        }
        let anchor_raw = if has_before {
            a.get("before")
        } else {
            a.get("after")
        };
        let (anchor_id, _) =
            match resolve_task_id(&tx, anchor_raw, std::slice::from_ref(&proj), Some(&proj))? {
                Resolve::Ok(v) => v,
                Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
            };
        let expected_rev = match revision_of(&a) {
            Ok(r) => r,
            Err(msg) => return Ok(refuse_res(&msg)),
        };
        let Some(current) = list::one(&tx, &chats, &id)? else {
            return Ok(refuse_res("Task not found"));
        };
        let lookup = mcp_format::ProjectLookup::load(&tx, &proj.key)?;
        let ref_str = lookup.ref_of(current["number"].as_i64().unwrap_or(0));
        let cur_rev = current["revision"].as_i64().unwrap_or(0);
        if cur_rev != expected_rev {
            return Ok(text_result(
                &format!(
                    "Task {ref_str} changed since you read it (now revision {cur_rev}). Call ppm_task_get and retry."
                ),
                true,
            ));
        }

        let actor = write::WriteActor {
            kind: caller.kind,
            session_id: Some(canonical.as_str()),
            label: &caller.label,
            via,
            unattended,
            reason: Some(reason.as_str()),
        };
        let body = if has_before {
            json!({"beforeId": anchor_id})
        } else {
            json!({"afterId": anchor_id})
        };
        let move_history_id = match write::move_rank_with(&tx, &current, &body, now, &actor) {
            Ok(hid) => hid,
            Err(err) if err.0 == StatusCode::BAD_REQUEST => return Ok(refuse_res(&err.1)),
            Err(err) => return Err(err),
        };
        let task = list::one(&tx, &chats, &id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        tx.commit()?;
        let _ = events.send(
            json!({"type":"tasks:changed","project":proj.name,"taskIds":[id]}).to_string(),
        );
        if unattended {
            unattended_cards.note(
                &canonical,
                super::unattended_card::UnattendedChange {
                    history_id: Some(move_history_id),
                    project_key: proj.key.clone(),
                    summary: mcp_format::change_summary("moved", &task, &lookup.name),
                    task_id: Some(id.clone()),
                    task_ref: Some(ref_str.clone()),
                },
            );
        }
        Ok(text_result(
            &after_write(
                "Moved",
                &task,
                &lookup,
                caller.kind,
                unattended,
                caller.has_manager,
                None,
            ),
            false,
        ))
    })
    .await
}

async fn call_undo(
    s: Server,
    project: String,
    session: String,
    a: Map<String, Value>,
) -> Result<Value, api::Failure> {
    let (is_assistant, canonical, unattended, via) = turn_provenance(&s, &project, &session);
    let chats = s.chats.clone();
    let events = s.events.clone();
    let unattended_cards = s.task_unattended.clone();
    let now = jiff::Timestamp::now().as_millisecond();

    api::db(s, move |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ai = mcp_create::read_ai_settings_strict(&tx)?;
        if let Some(reason) = off_reason(
            &tx,
            &ai,
            PPM_TASK_UNDO_TOOL,
            &project,
            &session,
            &canonical,
            is_assistant,
        )? {
            return Ok(text_result(&reason, true));
        }
        let scope = match resolve_scope(&tx, is_assistant, &project, a.get("project"), is_assistant)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
        };
        let Some(history_id) = positive_int(a.get("history_id")) else {
            return Ok(refuse_res(
                "history_id must be the #id of a history row (ppm_task_get).",
            ));
        };
        let entry = history::row_by_id(&tx, history_id)?;
        let proj = entry
            .as_ref()
            .and_then(|e| e["projectKey"].as_str())
            .and_then(|k| scope.iter().find(|s| s.key == k))
            .cloned();
        let (Some(entry), Some(proj)) = (entry, proj) else {
            let where_text = if scope.len() == 1 {
                scope[0].name.as_str()
            } else {
                "the projects you can reach"
            };
            return Ok(refuse_res(&format!(
                "No history row #{history_id} in {where_text}."
            )));
        };

        let caller = resolve_caller_in_tx(&tx, is_assistant, &proj.name, &proj.key, &session, &canonical)?;
        let lookup = mcp_format::ProjectLookup::load(&tx, &proj.key)?;

        if caller.kind == "chat" {
            if let Some(tid) = entry["taskId"].as_str() {
                if let Some(target) = list::one(&tx, &chats, tid)? {
                    let ref_str = lookup.ref_of(target["number"].as_i64().unwrap_or(0));
                    if let Some(msg) = check_working_chat(&tx, &caller, &target, &ref_str)? {
                        return Ok(refuse_res(&msg));
                    }
                }
            }
            let by_live = match entry["actor"]["sessionId"].as_str() {
                Some(sid) => Some(mcp_create::resolve_live_id(&tx, sid)?),
                None => None,
            };
            if let Some(msg) = mcp_scope::chat_undo_refusal(
                &entry,
                by_live.as_deref(),
                &caller.aliases,
                caller.has_manager,
            ) {
                return Ok(refuse_res(&msg));
            }
        }

        let reason = match optional_reason(&a) {
            Ok(r) => r,
            Err(msg) => return Ok(refuse_res(&msg)),
        };
        let actor = write::WriteActor {
            kind: caller.kind,
            session_id: Some(canonical.as_str()),
            label: &caller.label,
            via,
            unattended,
            reason: reason.as_deref(),
        };

        let (task, undo_id) = match history::undo_in_tx_with(&tx, &chats, history_id, now, &actor)? {
            Ok((task, undo_id, _)) => (task, undo_id),
            Err((_, _, msg)) => return Ok(refuse_res(&msg)),
        };
        let tid = task["id"].as_str().unwrap_or("").to_owned();
        tx.commit()?;
        let _ = events.send(
            json!({"type":"tasks:changed","project":proj.name,"taskIds":[tid]}).to_string(),
        );
        let kind_label = format!("Undid #{history_id} on");
        if unattended {
            let ref_str = lookup.ref_of(task["number"].as_i64().unwrap_or(0));
            unattended_cards.note(
                &canonical,
                super::unattended_card::UnattendedChange {
                    history_id: Some(undo_id),
                    project_key: proj.key.clone(),
                    summary: mcp_format::change_summary(
                        &kind_label.to_lowercase(),
                        &task,
                        &lookup.name,
                    ),
                    task_id: Some(tid),
                    task_ref: Some(ref_str),
                },
            );
        }
        Ok(text_result(
            &after_write(
                &kind_label,
                &task,
                &lookup,
                caller.kind,
                unattended,
                caller.has_manager,
                None,
            ),
            false,
        ))
    })
    .await
}

fn run_step<F>(tx: &Connection, step: F) -> Result<(), api::Failure>
where
    F: FnOnce(&Connection) -> Result<(), api::Failure>,
{
    tx.execute_batch("SAVEPOINT task_proj_step")?;
    match step(tx) {
        Ok(()) => {
            tx.execute_batch("RELEASE SAVEPOINT task_proj_step")?;
            Ok(())
        }
        Err(e) => {
            let _ = tx.execute_batch("ROLLBACK TO SAVEPOINT task_proj_step; RELEASE SAVEPOINT task_proj_step");
            Err(e)
        }
    }
}

async fn call_project_update(
    s: Server,
    project: String,
    session: String,
    a: Map<String, Value>,
) -> Result<Value, api::Failure> {
    let (is_assistant, canonical, unattended, via) = turn_provenance(&s, &project, &session);
    let events = s.events.clone();
    let unattended_cards = s.task_unattended.clone();

    api::db(s, move |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ai = mcp_create::read_ai_settings_strict(&tx)?;
        if let Some(reason) = off_reason(
            &tx,
            &ai,
            PPM_TASK_PROJECT_UPDATE_TOOL,
            &project,
            &session,
            &canonical,
            is_assistant,
        )? {
            return Ok(text_result(&reason, true));
        }
        let scope = match resolve_scope(&tx, is_assistant, &project, a.get("project"), false)? {
            Resolve::Ok(v) => v,
            Resolve::Refuse(msg) => return Ok(refuse_res(&msg)),
        };
        let proj = &scope[0];
        let caller = resolve_caller_in_tx(&tx, is_assistant, &proj.name, &proj.key, &session, &canonical)?;
        if caller.kind == "chat" {
            return Ok(refuse_res(&mcp_scope::chat_project_update_refusal(
                caller.has_manager,
            )));
        }
        let reason = match optional_reason(&a) {
            Ok(r) => r,
            Err(msg) => return Ok(refuse_res(&msg)),
        };
        let actor = write::WriteActor {
            kind: caller.kind,
            session_id: Some(canonical.as_str()),
            label: &caller.label,
            via,
            unattended,
            reason: reason.as_deref(),
        };

        let mut done: Vec<String> = Vec::new();
        let list_arr = |k: &str| -> &[Value] {
            a.get(k)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
        };

        let fail_partial = |tx: rusqlite::Transaction<'_>, done: &[String], msg: &str| -> Result<Value, api::Failure> {
            if !done.is_empty() {
                tx.commit()?;
                let _ = events.send(
                    json!({"type":"tasks:project_changed","project":proj.name}).to_string(),
                );
            }
            let applied = if done.is_empty() {
                " Nothing was applied.".to_owned()
            } else {
                format!(" Already applied: {}.", done.join("; "))
            };
            Ok(refuse_res(&format!("{msg}.{applied}")))
        };

        for m in list_arr("add_members") {
            let mut input = Map::new();
            if let Some(v) = m.get("name") {
                input.insert("name".into(), v.clone());
            }
            if let Some(v) = m.get("jira_account_id") {
                input.insert("jiraAccountId".into(), v.clone());
            }
            if let Some(v) = m.get("github_login") {
                input.insert("githubLogin".into(), v.clone());
            }
            if let Some(v) = m.get("slack_user_id") {
                input.insert("slackUserId".into(), v.clone());
            }
            match run_step(&tx, |c| {
                config::member_with(c, &proj.key, "add", &Value::Object(input), &actor)
            }) {
                Ok(()) => done.push(format!(
                    "added member {}",
                    mcp_format::clean(&js_val_str(&m["name"]), 100)
                )),
                Err(e) if e.0.is_client_error() => return fail_partial(tx, &done, &e.1),
                Err(e) => return Err(e),
            }
        }

        for m in list_arr("update_members") {
            let raw_member = m.get("member").unwrap_or(&Value::Null);
            let mid = match member_id_for(&tx, &proj.key, raw_member)? {
                Resolve::Ok(Some(id)) if id != "me" => id,
                Resolve::Ok(_) => {
                    return fail_partial(
                        tx,
                        &done,
                        &format!(
                            "No member \"{}\" in this project.",
                            mcp_format::clean(&js_val_str(raw_member), 100)
                        ),
                    );
                }
                Resolve::Refuse(msg) => return fail_partial(tx, &done, &msg),
            };
            let mut input = Map::new();
            input.insert("id".into(), json!(mid));
            for (src, dst) in [
                ("name", "name"),
                ("jira_account_id", "jiraAccountId"),
                ("github_login", "githubLogin"),
                ("slack_user_id", "slackUserId"),
                ("archived", "archived"),
            ] {
                if let Some(v) = m.get(src) {
                    input.insert(dst.into(), v.clone());
                }
            }
            match run_step(&tx, |c| {
                config::member_with(c, &proj.key, "update", &Value::Object(input), &actor)
            }) {
                Ok(()) => done.push(format!(
                    "updated member {}",
                    mcp_format::clean(&js_val_str(raw_member), 100)
                )),
                Err(e) if e.0.is_client_error() => return fail_partial(tx, &done, &e.1),
                Err(e) => return Err(e),
            }
        }

        for st in list_arr("add_statuses") {
            let mut input = Map::new();
            if let Some(v) = st.get("name") {
                input.insert("name".into(), v.clone());
            }
            if let Some(v) = st.get("group") {
                input.insert("baseGroup".into(), v.clone());
            }
            if let Some(v) = st.get("closed_as") {
                input.insert("closedAs".into(), v.clone());
            }
            match run_step(&tx, |c| {
                config::status_with(c, &proj.key, "add", &Value::Object(input), &actor)
            }) {
                Ok(()) => done.push(format!(
                    "added status {}",
                    mcp_format::clean(&js_val_str(&st["name"]), 60)
                )),
                Err(e) if e.0.is_client_error() => return fail_partial(tx, &done, &e.1),
                Err(e) => return Err(e),
            }
        }

        for st in list_arr("update_statuses") {
            let raw_status = st.get("status").unwrap_or(&Value::Null);
            let sid = match status_id_for(&tx, &proj.key, raw_status)? {
                Resolve::Ok(id) => id,
                Resolve::Refuse(msg) => return fail_partial(tx, &done, &msg),
            };
            let mut input = Map::new();
            input.insert("id".into(), json!(sid));
            for (src, dst) in [
                ("name", "name"),
                ("group", "baseGroup"),
                ("closed_as", "closedAs"),
                ("position", "position"),
            ] {
                if let Some(v) = st.get(src) {
                    input.insert(dst.into(), v.clone());
                }
            }
            match run_step(&tx, |c| {
                config::status_with(c, &proj.key, "update", &Value::Object(input), &actor)
            }) {
                Ok(()) => done.push(format!(
                    "updated status {}",
                    mcp_format::clean(&js_val_str(raw_status), 60)
                )),
                Err(e) if e.0.is_client_error() => return fail_partial(tx, &done, &e.1),
                Err(e) => return Err(e),
            }
        }

        for f in list_arr("upsert_fields") {
            let mut input = Map::new();
            for k in ["key", "label", "type", "options"] {
                if let Some(v) = f.get(k) {
                    input.insert(k.into(), v.clone());
                }
            }
            match run_step(&tx, |c| {
                config::field_with(c, &proj.key, "upsert", &Value::Object(input), &actor)
            }) {
                Ok(()) => done.push(format!(
                    "saved field {}",
                    mcp_format::clean(&js_val_str(&f["key"]), 64)
                )),
                Err(e) if e.0.is_client_error() => return fail_partial(tx, &done, &e.1),
                Err(e) => return Err(e),
            }
        }

        for key in list_arr("delete_fields") {
            let key_str = js_val_str(key);
            match run_step(&tx, |c| {
                config::field_with(c, &proj.key, "delete", &json!(key_str), &actor)
            }) {
                Ok(()) => done.push(format!(
                    "removed field {}",
                    mcp_format::clean(&key_str, 64)
                )),
                Err(e) if e.0.is_client_error() => return fail_partial(tx, &done, &e.1),
                Err(e) => return Err(e),
            }
        }

        if let Some(interval) = a.get("check_interval_min") {
            match run_step(&tx, |c| {
                config::set_check_interval_with(c, &proj.key, interval, &actor)
            }) {
                Ok(()) => done.push(format!("check interval {} min", js_val_str(interval))),
                Err(e) if e.0.is_client_error() => return fail_partial(tx, &done, &e.1),
                Err(e) => return Err(e),
            }
        }

        if done.is_empty() {
            return Ok(refuse_res("Nothing to change: name at least one change."));
        }
        tx.commit()?;
        let _ = events.send(json!({"type":"tasks:project_changed","project":proj.name}).to_string());
        if unattended {
            let proj_clean = mcp_format::clean(&proj.name, 100);
            for what in &done {
                unattended_cards.note(
                    &canonical,
                    super::unattended_card::UnattendedChange {
                        history_id: None,
                        project_key: proj.key.clone(),
                        summary: format!("{proj_clean} settings: {what}"),
                        task_id: None,
                        task_ref: None,
                    },
                );
            }
        }
        let away = if unattended {
            " This turn was started by PPM, not by the user: these changes are listed on a card the user gets when this turn ends."
        } else {
            ""
        };
        Ok(text_result(
            &format!("{}: {}.{away}", proj.name, done.join("; ")),
            false,
        ))
    })
    .await
}

async fn call_notify_manager(
    s: Server,
    project: String,
    session: String,
    a: Map<String, Value>,
) -> Result<Value, api::Failure> {
    let (is_assistant, canonical, unattended, _) = turn_provenance(&s, &project, &session);
    let s_for_wake = s.clone();
    let target = api::db(s, move |db| {
        let tx = db.transaction()?;
        let ai = mcp_create::read_ai_settings_strict(&tx)?;
        if let Some(reason) = off_reason(
            &tx,
            &ai,
            PPM_TASK_NOTIFY_MANAGER_TOOL,
            &project,
            &session,
            &canonical,
            is_assistant,
        )? {
            return Ok(Err(text_result(&reason, true)));
        }
        if !is_assistant {
            return Ok(Err(refuse_res(&format!(
                "{PPM_TASK_NOTIFY_MANAGER_TOOL} is for the PPM Assistant only; PPM tells the manager about task changes by itself."
            ))));
        }
        if unattended {
            return Ok(Err(refuse_res(
                "This turn was started by PPM, not by the user: it cannot ask the user, so it never wakes the manager. The manager reads the changes at its next turn.",
            )));
        }
        match resolve_scope(&tx, true, &project, a.get("project"), false)? {
            Resolve::Ok(v) => Ok(Ok(v.into_iter().next().unwrap())),
            Resolve::Refuse(msg) => Ok(Err(refuse_res(&msg))),
        }
    })
    .await?;

    let proj = match target {
        Ok(p) => p,
        Err(v) => return Ok(v),
    };

    match wake::wake_manager_with(s_for_wake, proj.key, "Assistant".into(), false, false).await? {
        wake::DeliveryOutcome::Sent { delivered, .. } => Ok(text_result(
            &format!("Told the {} manager chat now ({delivered}).", proj.name),
            false,
        )),
        wake::DeliveryOutcome::NoSession => {
            Ok(refuse_res(&format!("{} has no manager chat.", proj.name)))
        }
        wake::DeliveryOutcome::Nothing => Ok(refuse_res(&format!(
            "Nothing to tell: the {} manager has heard of every task change.",
            proj.name
        ))),
        wake::DeliveryOutcome::Budget(err) => Ok(refuse_res(&format!(
            "Not sent: {err}. The manager reads the changes at its next turn."
        ))),
        wake::DeliveryOutcome::Busy => Ok(refuse_res(
            "Not sent: busy. The manager reads the changes at its next turn.",
        )),
        wake::DeliveryOutcome::Error(err) => Ok(refuse_res(&format!(
            "Not sent: {err}. The manager reads the changes at its next turn."
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{specs::mcp, tasks};
    use axum::{
        body::{to_bytes, Body},
        http::Request,
        routing::post,
        Router,
    };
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
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn seed_project(server: &Server, name: &str, path: &str, mgr_sid: Option<&str>) {
        let db = super::super::store::open_db(server).unwrap();
        db.execute(
            "INSERT INTO projects(name,path,sort_order) VALUES(?,?,0)",
            params![name, path],
        )
        .unwrap();
        db.execute(
            "INSERT INTO task_projects(project_key,project_path,enabled) VALUES(?,?,1)",
            params![path, path],
        )
        .unwrap();
        config::seed(&db, path).unwrap();
        if let Some(mgr) = mgr_sid {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?,?,'Mgr','2026-12-01T00:00:00Z')",
                params![mgr, name],
            )
            .unwrap();
            db.execute(
                "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,telegram_detail) VALUES(?,?,?,'claude','user',1,'full')",
                params![path, path, mgr],
            )
            .unwrap();
        }
    }

    #[test]
    fn write_limiter_enforces_60_per_minute_window_and_recovers() {
        let limiter = WriteLimiter::default();
        for i in 0..60 {
            assert_eq!(limiter.take("s1", 10_000 + i), None);
        }
        let retry = limiter.take("s1", 10_100).expect("61st write must be refused");
        assert_eq!(retry, 59_900);
        // Independent session is unaffected.
        assert_eq!(limiter.take("s2", 10_100), None);
        // After window expires, writes succeed again.
        assert_eq!(limiter.take("s1", 70_001), None);
    }

    #[tokio::test]
    async fn propose_close_on_already_closed_task_leaves_sibling_fields_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let alpha_path = server.home.join("alpha").to_string_lossy().into_owned();
        seed_project(&server, "alpha", &alpha_path, Some("mgr-1"));
        {
            let db = super::super::store::open_db(&server).unwrap();
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES('w-1','alpha','Worker','2026-12-01T00:00:00Z')",
                [],
            )
            .unwrap();
        }
        server.sessions_tokens.insert_test("tok-mgr", "alpha", "mgr-1");
        server.sessions_tokens.insert_test("tok-w", "alpha", "w-1");
        let app = tasks::routes()
            .route("/api/sessions-mcp", post(mcp::sessions))
            .with_state(server.clone());

        let (_, created) = post_mcp(
            &app,
            "tok-mgr",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ppm_task_create","arguments":{"title":"Closed task","status":"Done","working_session":"w-1"}}}),
        )
        .await;
        assert_ne!(created["result"]["isError"], true, "{created}");

        let (_, refused) = post_mcp(
            &app,
            "tok-w",
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ppm_task_update","arguments":{"task":"alpha/1","revision":1,"reason":"late","notes":"must not apply","propose_close":"done"}}}),
        )
        .await;
        assert_eq!(refused["result"]["isError"], true, "{refused}");
        assert!(refused["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("already closed"));

        let db = super::super::store::open_db(&server).unwrap();
        let (notes, rev): (Option<String>, i64) = db
            .query_row("SELECT notes, revision FROM tasks WHERE number=1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(notes, None, "refused propose_close must not apply sibling notes");
        assert_eq!(rev, 1);
    }

    #[tokio::test]
    async fn project_update_partial_apply_commits_earlier_steps_and_rolls_back_failing_step() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let alpha_path = server.home.join("alpha").to_string_lossy().into_owned();
        seed_project(&server, "alpha", &alpha_path, Some("mgr-1"));
        server.sessions_tokens.insert_test("tok-mgr", "alpha", "mgr-1");
        let app = tasks::routes()
            .route("/api/sessions-mcp", post(mcp::sessions))
            .with_state(server.clone());

        let (_, res) = post_mcp(
            &app,
            "tok-mgr",
            json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{
                    "name":"ppm_task_project_update",
                    "arguments":{
                        "add_members":[{"name":"Alice","github_login":"alice"}],
                        "check_interval_min":999
                    }
                }
            }),
        )
        .await;
        assert_eq!(res["result"]["isError"], true, "{res}");
        let txt = res["result"]["content"][0]["text"].as_str().unwrap();
        assert!(txt.contains("Already applied: added member Alice."), "{txt}");

        let db = super::super::store::open_db(&server).unwrap();
        let count: i64 = db
            .query_row("SELECT count(*) FROM task_members WHERE name='Alice'", [], |r| r.get(0))
            .unwrap();
        let interval: i64 = db
            .query_row("SELECT check_interval_min FROM task_projects WHERE project_key=?", [&alpha_path], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(interval, 30);
    }

    #[tokio::test]
    async fn closing_task_lists_open_waiting_cards_when_withdrawal_is_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let alpha_path = server.home.join("alpha").to_string_lossy().into_owned();
        seed_project(&server, "alpha", &alpha_path, Some("mgr-1"));
        server.sessions_tokens.insert_test("tok-mgr", "alpha", "mgr-1");
        let app = tasks::routes()
            .route("/api/sessions-mcp", post(mcp::sessions))
            .with_state(server.clone());

        let (_, created) = post_mcp(
            &app,
            "tok-mgr",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ppm_task_create","arguments":{"title":"Release v1"}}}),
        )
        .await;
        assert_ne!(created["result"]["isError"], true, "{created}");
        let task_id: String = {
            let db = super::super::store::open_db(&server).unwrap();
            let tid: String = db.query_row("SELECT id FROM tasks WHERE number=1", [], |r| r.get(0)).unwrap();
            db.execute(
                "INSERT INTO assistant_cards(id,kind,status,project_key,session_id,title,body,payload_json,created_at,updated_at)
                 VALUES('card-wait-1','needs_decision','open',?,?,'Approve release?','',?,100,100)",
                params![&alpha_path, "mgr-1", json!({"aboutTask":{"taskId":tid,"ref":"alpha/1"}}).to_string()],
            )
            .unwrap();
            tid
        };
        assert!(!task_id.is_empty());

        let (_, closed) = post_mcp(
            &app,
            "tok-mgr",
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ppm_task_close","arguments":{"task":"alpha/1","revision":1,"reason":"Done"}}}),
        )
        .await;
        assert_ne!(closed["result"]["isError"], true, "{closed}");
        let txt = closed["result"]["content"][0]["text"].as_str().unwrap();
        assert!(txt.contains("Cards about this task still wait on the user:"), "{txt}");
        assert!(txt.contains("card-wait-1 [needs_decision] \"Approve release?\""), "{txt}");
        assert!(txt.contains("report_withdraw"), "{txt}");
    }

    /// A Windows database imported from TS: the project's Tasks switch is on under TS's lower-cased key, and this server
    /// wrote an empty row (switched off) under the project's path. The manager chat sees no `ppm_task_*` tool until the
    /// re-keying merges the two, and then sees every one of them but the Assistant's own.
    #[tokio::test]
    async fn manager_lists_every_task_tool_once_a_ts_imported_tasks_row_is_merged() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let alpha_path = server.home.join("Alpha").to_string_lossy().into_owned();
        let ts_key = alpha_path.to_lowercase();
        assert_ne!(ts_key, alpha_path);
        seed_project(&server, "alpha", &alpha_path, Some("mgr-1"));
        {
            let db = super::super::store::open_db(&server).unwrap();
            db.execute("UPDATE task_projects SET enabled=0 WHERE project_key=?", [&alpha_path]).unwrap();
            db.execute(
                "INSERT INTO task_projects(project_key,project_path,enabled,enabled_by,next_number) VALUES(?,?,1,'manager_assign',42)",
                params![ts_key, alpha_path],
            )
            .unwrap();
        }
        server.sessions_tokens.insert_test("tok-mgr", "alpha", "mgr-1");
        let app = tasks::routes()
            .route("/api/sessions-mcp", post(mcp::sessions))
            .with_state(server.clone());
        let listed = |res: &Value| -> Vec<String> {
            res["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|t| t["name"].as_str().map(str::to_owned))
                .collect()
        };

        let (_, before) = post_mcp(&app, "tok-mgr", json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})).await;
        let before = listed(&before);
        assert!(!before.iter().any(|n| n == PPM_TASK_LIST_TOOL), "unmerged rows must reproduce the bug: {before:?}");

        {
            let db = super::super::store::open_db(&server).unwrap();
            // What a start does on Windows (`project_key::repair_at_start`): the imported key joins the project's own.
            let tx = rusqlite::Transaction::new_unchecked(&db, rusqlite::TransactionBehavior::Immediate).unwrap();
            assert_eq!(crate::project_key::rekey(&tx, true, true).unwrap().moved, 1);
            tx.commit().unwrap();
        }
        let (_, after) = post_mcp(&app, "tok-mgr", json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})).await;
        let after = listed(&after);
        for tool in ALL_PPM_TASK_TOOLS {
            if *tool == PPM_TASK_NOTIFY_MANAGER_TOOL {
                assert!(!after.iter().any(|n| n == tool), "manager must not see {tool}");
            } else {
                assert!(after.iter().any(|n| n == tool), "manager missing {tool}: {after:?}");
            }
        }
    }

    #[tokio::test]
    async fn tools_list_hides_notify_manager_from_non_assistant_and_shows_all_10_for_assistant() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let alpha_path = server.home.join("alpha").to_string_lossy().into_owned();
        seed_project(&server, "alpha", &alpha_path, Some("mgr-1"));
        server.sessions_tokens.insert_test("tok-mgr", "alpha", "mgr-1");
        server.sessions_tokens.insert_test("tok-asst", ASSISTANT_PROJECT, "asst-1");
        let app = tasks::routes()
            .route("/api/sessions-mcp", post(mcp::sessions))
            .with_state(server.clone());

        let (_, mgr_list) = post_mcp(&app, "tok-mgr", json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})).await;
        let mgr_names: Vec<&str> = mgr_list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for tool in ALL_PPM_TASK_TOOLS {
            if *tool == PPM_TASK_NOTIFY_MANAGER_TOOL {
                assert!(!mgr_names.contains(tool), "manager must not see {tool}");
            } else {
                assert!(mgr_names.contains(tool), "manager missing {tool}: {mgr_names:?}");
            }
        }

        let (_, asst_list) = post_mcp(&app, "tok-asst", json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})).await;
        let asst_names: Vec<&str> = asst_list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for tool in ALL_PPM_TASK_TOOLS {
            assert!(asst_names.contains(tool), "assistant missing {tool}: {asst_names:?}");
        }
    }

    #[tokio::test]
    async fn disabled_task_tool_is_omitted_from_list_and_refused_on_direct_call() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let alpha_path = server.home.join("alpha").to_string_lossy().into_owned();
        seed_project(&server, "alpha", &alpha_path, Some("mgr-1"));
        {
            let db = super::super::store::open_db(&server).unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({"ppm_tools":{"ppm_task_close":false}}).to_string()],
            )
            .unwrap();
        }
        server.sessions_tokens.insert_test("tok-mgr", "alpha", "mgr-1");
        let app = tasks::routes()
            .route("/api/sessions-mcp", post(mcp::sessions))
            .with_state(server.clone());

        let (_, list_res) = post_mcp(
            &app,
            "tok-mgr",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
        )
        .await;
        let names: Vec<&str> = list_res["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(!names.contains(&PPM_TASK_CLOSE_TOOL), "ppm_task_close must be hidden: {names:?}");
        assert!(names.contains(&PPM_TASK_LIST_TOOL), "ppm_task_list must remain listed: {names:?}");

        let (_, call_res) = post_mcp(
            &app,
            "tok-mgr",
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ppm_task_close","arguments":{"task":"alpha/1","revision":1,"reason":"blocked"}}}),
        )
        .await;
        assert_eq!(call_res["result"]["isError"], true);
        assert_eq!(
            call_res["result"]["content"][0]["text"].as_str().unwrap(),
            "The user turned off ppm_task_close in PPM's settings (Settings → Tools), so it did nothing."
        );
    }

    #[test]
    fn a_task_set_to_wait_on_the_user_with_no_card_gets_the_hint_to_tie_one() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
        let hint = super::waiting_on_user_hint(&db, "t1", "ppm/7").unwrap().unwrap();
        assert!(hint.starts_with("ppm/7 now waits on the user, but no card asks them anything about it."));
        assert!(hint.contains("report_to_assistant and task=ppm/7"));
        db.execute(
            "INSERT INTO assistant_cards(id,kind,title,payload_json,status,created_at,updated_at) VALUES('c','needs_decision','t',?1,'open',1,1)",
            [json!({"aboutTask": {"taskId": "t1", "ref": "ppm/7"}}).to_string()],
        )
        .unwrap();
        assert_eq!(super::waiting_on_user_hint(&db, "t1", "ppm/7").unwrap(), None);
    }

    /// Nothing has written `task_child_checks` since `child_alerts` took over, and an install moved from TS still holds
    /// its rows, some with fractional times: they once said "stalled N min" for good, or failed the whole list.
    #[tokio::test]
    async fn an_old_check_row_is_not_read_and_a_task_shows_its_chats_live_state() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let path = server.home.join("alpha").to_string_lossy().into_owned();
        seed_project(&server, "alpha", &path, Some("mgr-1"));
        let db = super::super::store::open_db(&server).unwrap();
        let status: String = db.query_row("SELECT id FROM task_statuses WHERE project_key=? AND base_group='active' LIMIT 1", [&path], |r| r.get(0)).unwrap();
        for (number, chat, parent) in [(1, "quiet-chat", None), (2, "busy-chat", Some("t1")), (3, "card-chat", None)] {
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'alpha',?1,'2026-12-01T00:00:00Z')", [chat]).unwrap();
            db.execute(
                "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,parent_id,working_session_id,handed_off_at,created_at,updated_at)
                 VALUES('t'||?1,?2,?1,'T',?3,'later','should',?4,?5,1000,0,0)",
                params![number, path, status, parent, chat],
            )
            .unwrap();
            db.execute("INSERT INTO task_child_checks(task_id,session_id,state,checked_at,last_progress_at) VALUES('t'||?1,?2,'stalled',2000.75,1500.5)", params![number, chat]).unwrap();
        }
        drop(db);
        server.chats.set_test_origin("alpha", "busy-chat", None);
        server.chats.set_test_origin("alpha", "card-chat", None);
        let card = json!({"type":"approval_request","requestId":"r1","tool":"Bash","input":{"command":"ls"}});
        assert!(matches!(server.chats.try_offer_card("alpha", "card-chat", card), crate::chat::socket::Offer::Shown));
        server.sessions_tokens.insert_test("tok-mgr", "alpha", "mgr-1");
        let app = tasks::routes().route("/api/sessions-mcp", post(mcp::sessions)).with_state(server.clone());

        let resp = app.clone().oneshot(Request::builder().uri("/api/tasks?project=alpha").body(Body::empty()).unwrap()).await.unwrap();
        let status = resp.status();
        let list: Value = serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
        assert_eq!(status, StatusCode::OK, "{list}");
        let mut shown: Vec<_> = list["data"]["tasks"].as_array().unwrap().iter().map(|t| (t["number"].clone(), t["workingSession"]["session"]["state"].clone(), t["check"].clone())).collect();
        shown.sort_by_key(|(n, ..)| n.as_i64());
        assert_eq!(shown, [(json!(1), json!("idle"), Value::Null), (json!(2), json!("running"), Value::Null), (json!(3), json!("waiting_card"), Value::Null)]);

        let call = |name: &str, arguments: Value| json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let text = |v: &Value| v["result"]["content"][0]["text"].as_str().unwrap_or_default().to_owned();
        let (_, list) = post_mcp(&app, "tok-mgr", call(PPM_TASK_LIST_TOOL, json!({}))).await;
        let list = text(&list);
        assert!(list.contains("working chat busy-chat (running)"), "{list}");
        assert!(list.contains("working chat card-chat (waiting on a card)"), "{list}");
        assert!(list.contains("working chat quiet-chat") && !list.contains("working chat quiet-chat ("), "{list}");
        // Its child task is one line, and says what the chat doing it does.
        let (_, one) = post_mcp(&app, "tok-mgr", call(PPM_TASK_GET_TOOL, json!({"task": "1"}))).await;
        let one = text(&one);
        let children = one.split_once("children:").unwrap_or_else(|| panic!("{one}")).1;
        assert!(children.contains("working chat busy-chat (running)"), "{one}");
        assert!(!one.contains("stalled") && !one.contains("last check"), "{one}");
    }
}
