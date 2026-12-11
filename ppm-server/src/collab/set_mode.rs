//! `session_set_mode` (`collab-set-mode.ts`, TS `76b70b9d1`): the PPM Assistant (any registered project) or a project's
//! manager chat (its own project, itself included) switches one chat to another permission mode. Every other chat is
//! refused. Lowering is applied at once; raising waits on a card in the caller's chat that only the user can answer
//! (`chat::mode_change`).

use super::*;
use crate::chat::mode_change::{self, AskedBy, Change, Target};
use crate::mcp_http::text_result;
use serde_json::Value;

pub(crate) const SESSION_SET_MODE_TOOL: &str = "session_set_mode";
const MAX_MODE_REASON_CHARS: usize = 500;
const NOT_ALLOWED: &str = "Only PPM Assistant and a project's manager chat can change a chat's permission mode. Ask the user to switch it in that chat's mode picker instead.";

/// `jsonResult`: `JSON.stringify(value, null, 2)`.
fn json_result(value: &Value, is_error: bool) -> Value {
    text_result(&serde_json::to_string_pretty(value).unwrap_or_default(), is_error)
}

/// `sessionToolOnFor`: on while the user has it on, for the PPM Assistant and manager chats only.
pub(crate) fn tool_on(ai: &Value, is_assistant: bool, is_manager: bool) -> bool {
    super::enabled(ai, SESSION_SET_MODE_TOOL) && (is_assistant || is_manager)
}

/// `setModeOffMessage`: why the tool did nothing for the chat — the switch is off, or the chat may not use it.
pub(crate) fn off_message(ai: &Value, is_assistant: bool, is_manager: bool) -> String {
    if !super::enabled(ai, SESSION_SET_MODE_TOOL) || is_assistant || is_manager {
        format!("The user turned off {SESSION_SET_MODE_TOOL} in PPM's settings (Settings → Tools), so it did nothing.")
    } else {
        NOT_ALLOWED.into()
    }
}

/// What the call works on, read in one step: who calls, whether it is a manager chat, and the chat to change.
struct Resolved {
    caller: String,
    target: Result<Target, String>,
    is_manager: bool,
}

pub(crate) async fn call(s: Server, project: String, caller: String, args: Value) -> Result<Value, Failure> {
    let is_assistant = project == crate::assistant::sessions::PROJECT;
    let args = if args.is_object() { args } else { json!({}) };
    let (scope, me, raw) = (project.clone(), caller.clone(), args["session_id"].clone());
    let resolved = api::db(s.clone(), move |db| {
        let ai = crate::chat::prepare::config(db)?;
        let from = send::resolve_caller(db, &scope, &me, &ai)?;
        let is_manager = !is_assistant && crate::assistant::report_tools::is_reporting_manager(db, &from.original)?;
        // The chat to change: the caller itself (a manager), else a chat the caller's session tools reach.
        let target = match raw.as_str() {
            Some(id) if id == from.original || id == from.id => Ok(Target {
                session_id: from.id.clone(),
                provider_id: from.provider.into(),
                title: from.title.clone(),
                project_name: from.project.clone(),
                assistant: false,
                bound_by_extension: false,
            }),
            Some(id) if valid(id) => match send::session(db, &scope, id, &ai) {
                Ok(to) => Ok(Target {
                    session_id: to.id.clone(),
                    provider_id: to.provider.into(),
                    title: if to.title.is_empty() { to.id.clone() } else { to.title.clone() },
                    project_name: to.project.clone(),
                    assistant: false,
                    bound_by_extension: false,
                }),
                Err(Failure(status, message)) if status.is_client_error() => Err(message),
                Err(other) => return Err(other),
            },
            _ => Err("`session_id` is not a session id.".to_owned()),
        };
        let target = match target {
            Ok(mut t) => {
                t.bound_by_extension = mode_change::bound_with_tool_policy(db, &t.session_id)?;
                Ok(t)
            }
            Err(message) => Err(message),
        };
        Ok(Resolved { caller: from.original, target, is_manager })
    })
    .await?;
    if !s.collab_calls.take(&caller) {
        return Ok(text_result("At most 30 session tool calls a minute; wait a little before the next.", true));
    }
    let Some(_slot) = s.collab_slots.acquire(&caller) else {
        return Ok(text_result("At most 3 session tool calls may run at once; wait for one to finish.", true));
    };
    if !is_assistant && !resolved.is_manager {
        return Ok(text_result(NOT_ALLOWED, true));
    }
    let Some(mode) = crate::chat::permission_mode::parse(&args["mode"]) else {
        return Ok(text_result("`mode` must be one of: plan, default, acceptEdits, bypassPermissions.", true));
    };
    if args.get("reason").is_some_and(|r| !r.is_string()) {
        return Ok(text_result("`reason` must be text.", true));
    }
    let reason = args["reason"].as_str().map(|r| mode_change::utf16_prefix(r, MAX_MODE_REASON_CHARS));
    let target = match resolved.target {
        Ok(target) => target,
        Err(message) => return Ok(text_result(&message, true)),
    };
    let asked_by = if is_assistant { AskedBy::Assistant } else { AskedBy::Manager };
    let result = mode_change::change(&s, &target, mode, asked_by, (&project, &resolved.caller), reason).await?;
    let message = mode_change::describe(&result, &target.title);
    Ok(match result {
        Change::Refused { refusal, from, to, .. } => {
            let mut out = json!({
                "ok": false, "session_id": target.session_id, "provider": target.provider_id, "title": target.title,
                "project": target.project_name,
            });
            if let Some(from) = from {
                out["from"] = json!(from);
            }
            out["to"] = json!(to.unwrap_or_else(|| mode.into()));
            out["refused"] = json!(refusal);
            out["message"] = json!(message);
            json_result(&out, true)
        }
        Change::Unchanged { session_id, mode } => json_result(
            &json!({
                "ok": true, "session_id": session_id, "provider": target.provider_id, "title": target.title,
                "project": target.project_name, "from": mode, "to": mode, "changed": false, "message": message,
            }),
            false,
        ),
        Change::Changed { session_id, from, to, allowed_by, restart, live, waiting_for_agent, .. } => {
            let mut out = json!({
                "ok": true, "session_id": session_id, "provider": target.provider_id, "title": target.title,
                "project": target.project_name, "from": from, "to": to, "changed": true,
                "approved_by_user": allowed_by == "card",
            });
            if allowed_by == "project" {
                out["bypass_allowed_for_project"] = json!(true);
            }
            // `now`, `after_pause`, `after_agent`, `next_message` (nothing was running, or an idle session was restarted) or
            // `next_turn` (it could not switch live, so the running turn finishes in the old mode).
            out["takes_effect"] = json!(crate::chat::live_mode::takes_effect_label(restart, live, waiting_for_agent));
            out["message"] = json!(message);
            json_result(&out, false)
        }
    })
}
