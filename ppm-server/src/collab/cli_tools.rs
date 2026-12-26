//! The `ppm-sessions` tools that stand in for the `ppm` commands an AI chat's shell can no longer run: its chat token
//! reaches only a few routes (`chat_cli_token_routes`) and opens no socket. Each tool calls the route the command called,
//! in-process (`settings_route::dispatch`), so it is checked exactly as the command was.
//!
//! Protection, for a project chat and for the PPM Assistant alike:
//! - direct: `ext_list`, `design_create`, and `git_worktree` `list` / `add`;
//! - a card the user answers (`kind: "tool_action"`, never Full mode, never remembered): `ext_run`, `ext_install`,
//!   and `git_worktree` `remove` / `prune` / `continue` / `abort` / `tag`;
//! - `session_stop` and `session_delete`: direct, and only for a chat the caller opened or one opened below it. The
//!   Assistant is not offered them: it has `chat_stop` and `chat_delete`, which ask.
//!
//! They are on for every chat that has the session tools server (the commands they replace were never switchable), and
//! that server is attached to every project chat for them (`collab::any_enabled`).
use crate::{
    api::{self, Failure},
    assistant::{project_tools::encode_component, settings_route::RouteResult},
    collab::approvals,
    mcp_http::text_result,
    Server,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

pub(crate) const EXT_LIST: &str = "ext_list";
pub(crate) const EXT_RUN: &str = "ext_run";
pub(crate) const EXT_INSTALL: &str = "ext_install";
pub(crate) const GIT_WORKTREE: &str = "git_worktree";
pub(crate) const DESIGN_CREATE: &str = "design_create";
pub(crate) const SESSION_STOP: &str = "session_stop";
pub(crate) const SESSION_DELETE: &str = "session_delete";

/// Every tool of this family, in `tools.json` order.
pub(crate) const TOOLS: [&str; 7] = [EXT_LIST, EXT_RUN, EXT_INSTALL, GIT_WORKTREE, DESIGN_CREATE, SESSION_STOP, SESSION_DELETE];

/// What the Assistant reads if it calls a tool it is not offered.
pub(crate) const ASSISTANT_STOPS_WITH_ITS_OWN: &str =
    "The Assistant stops and deletes chats with chat_stop and chat_delete, which show the user a card.";

pub(crate) fn is_tool(name: &str) -> bool {
    TOOLS.contains(&name)
}

/// Whether `name` is listed for this caller: all of them for a project chat, all but the stop and delete for the
/// Assistant.
pub(crate) fn tool_on(name: &str, is_assistant: bool) -> bool {
    is_tool(name) && !(is_assistant && matches!(name, SESSION_STOP | SESSION_DELETE))
}

pub(crate) async fn call(s: Server, project: String, caller: String, tool: &str, args: Value) -> Result<Value, Failure> {
    let args = if args.is_object() { args } else { json!({}) };
    match tool {
        EXT_LIST | EXT_RUN | EXT_INSTALL => super::ext_tools::call(&s, &project, &caller, tool, &args).await,
        GIT_WORKTREE => super::git_worktree_tools::call(&s, &project, &caller, &args).await,
        DESIGN_CREATE => design_create(&s, &project, &args).await,
        _ => super::session_control_tools::call(&s, &project, &caller, tool, &args).await,
    }
}

/// A tool's JSON answer, as text the AI reads.
pub(super) fn answer(v: &Value) -> Value {
    text_result(&serde_json::to_string_pretty(v).unwrap_or_default(), false)
}

pub(super) fn refuse(message: &str) -> Value {
    text_result(message, true)
}

/// The route's own error, for the AI.
pub(super) fn route_refusal(what: &str, res: &RouteResult) -> Value {
    refuse(&format!("{what}: {}", res.error_text()))
}

/// The project a call acts in, with its folder. A project chat acts in its own project only; the Assistant names one of
/// the user's projects.
pub(super) fn target_project(db: &Connection, caller_project: &str, raw: Option<&Value>) -> Result<(String, String), Failure> {
    if caller_project == crate::assistant::sessions::PROJECT {
        let Some(name) = raw.and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty() && *n != caller_project) else {
            return Err(api::bad("`project` is required: the name of one of the user's projects (see projects_list)."));
        };
        return match db.query_row("SELECT path FROM projects WHERE name=?1", [name], |r| r.get::<_, String>(0)).optional()? {
            Some(path) => Ok((name.to_owned(), path)),
            None => Err(api::bad(format!(
                "No registered project is named \"{}\". Call projects_list for the names.",
                name.chars().take(100).collect::<String>()
            ))),
        };
    }
    match raw {
        None | Some(Value::Null) => {}
        Some(Value::String(named)) if named == caller_project => {}
        Some(_) => {
            return Err(api::bad(format!(
                "A chat works in its own project only (\"{caller_project}\"). Leave `project` out."
            )))
        }
    }
    Ok((caller_project.to_owned(), api::project_path(db, caller_project)?))
}

/// [`target_project`] off the async threads; a refusal comes back as the answer the AI reads.
pub(super) async fn project_for(s: &Server, caller_project: &str, args: &Value) -> Result<Result<(String, String), Value>, Failure> {
    let (scope, raw) = (caller_project.to_owned(), args.get("project").cloned());
    match api::db(s.clone(), move |db| target_project(db, &scope, raw.as_ref())).await {
        Ok(pair) => Ok(Ok(pair)),
        Err(Failure(status, message)) if status.is_client_error() => Ok(Err(refuse(&message))),
        Err(e) => Err(e),
    }
}

/// `/api/project/<name>/<rest>`, the name encoded as the UI encodes it.
pub(super) fn project_route(project: &str, rest: &str) -> String {
    format!("/api/project/{}/{rest}", encode_component(project))
}

/// Puts a `tool_action` card in front of the user and waits. `Err` is the answer the AI reads: nothing was done.
pub(super) async fn ask_first(s: &Server, caller_project: &str, caller: &str, tool: &str, project: Option<&str>, summary: Value) -> Result<Result<(), Value>, Failure> {
    let (scope, me) = (caller_project.to_owned(), caller.to_owned());
    let original = match api::db(s.clone(), move |db| crate::collab::send::caller_original(db, &scope, &me)).await {
        Ok(v) => v,
        Err(Failure(status, msg)) if status.is_client_error() => return Ok(Err(refuse(&msg))),
        Err(e) => return Err(e),
    };
    let card = json!({"kind": "tool_action", "tool": tool, "projectName": project, "summary": summary});
    Ok(approvals::ask(s, caller_project, &original, card, false).await.map(|_| ()).map_err(|message| refuse(&message)))
}

/// A card's summary: one headline and the facts the user decides on.
pub(super) fn summary(headline: String, facts: &[(&str, String)], warning: Option<&str>) -> Value {
    let mut v = json!({
        "headline": headline,
        "facts": facts.iter().filter(|(_, v)| !v.is_empty()).map(|(l, v)| json!({"label": l, "value": v})).collect::<Vec<_>>(),
    });
    if let Some(w) = warning {
        v["warning"] = json!(w);
    }
    v
}

/// An optional text argument: `Ok(None)` when absent or null, `Err` for any other type or for text over `max` characters.
pub(super) fn opt_text<'a>(args: &'a Value, key: &str, max: usize) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(v)) if v.trim().is_empty() => Ok(None),
        Some(Value::String(v)) if v.chars().count() <= max && !v.chars().any(char::is_control) => Ok(Some(v.trim())),
        Some(_) => Err(format!("`{key}` must be text of at most {max} characters on one line.")),
    }
}

/// `design_create`: a new design in the project's `designs/` folder, as `ppm design create` makes it.
async fn design_create(s: &Server, caller_project: &str, args: &Value) -> Result<Value, Failure> {
    let title = match opt_text(args, "title", 120) {
        Ok(Some(t)) => t.to_owned(),
        Ok(None) => return Ok(refuse("`title` is required: what the design is, in a few words.")),
        Err(e) => return Ok(refuse(&e)),
    };
    let kind = match opt_text(args, "kind", 10) {
        Ok(None) => "page",
        Ok(Some(k @ ("page" | "slides"))) => k,
        _ => return Ok(refuse("`kind` must be \"page\" or \"slides\".")),
    };
    let system = match opt_text(args, "system", 64) {
        Ok(v) => v.map(str::to_owned),
        Err(e) => return Ok(refuse(&e)),
    };
    let (project, _) = match project_for(s, caller_project, args).await? {
        Ok(pair) => pair,
        Err(refusal) => return Ok(refusal),
    };
    let mut body = json!({"title": title, "kind": kind});
    if let Some(system) = system {
        body["system"] = json!(system);
    }
    let res = crate::assistant::settings_route::dispatch(s, "POST", &project_route(&project, "designs"), Some(body.to_string())).await;
    let Some(made) = res.data.clone().filter(|_| res.ok) else {
        return Ok(route_refusal("No design was created", &res));
    };
    let slug = made["slug"].as_str().unwrap_or_default();
    let entry = made["entry"].as_str().unwrap_or("index.html");
    Ok(answer(&json!({
        "ok": true,
        "project": project,
        "design": made,
        "message": format!("Created designs/{slug}/{entry}. It shows in the project's Designs list."),
    })))
}

#[cfg(test)]
#[path = "cli_tools_tests.rs"]
mod tests;
